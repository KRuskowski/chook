//! The SQLite implementation of [`MemoryStore`].
//!
//! One file, `memory.db`, in WAL mode: one writer and any number of
//! readers (other chook processes, helpers) at the same time, each waiting
//! up to [`BUSY_TIMEOUT`] for a lock. WAL keeps two files next to the
//! database, `memory.db-wal` and `memory.db-shm`; temporary tables stay in
//! memory (`temp_store = MEMORY`), so SQLite needs no other paths, which
//! is what lets it work under Landlock with only the memory folder
//! writable.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

use super::store::{
  EdgeRow, FactId, FactRow, MemoryStore, Neighbour, Origin, RegionId,
  RegionRow, SearchHit, StoreStats, Term,
};
use super::types::{Entity, EntityKind, Kind, RegionKind, Rel};

/// How long a connection waits for another one's lock.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The schema, one migration per version; `PRAGMA user_version` is the
/// number of migrations applied. Never change an applied migration: add a
/// new one.
const MIGRATIONS: &[&str] = &[
  // 1: regions, facts, fact edges, full-text search.
  "
  CREATE TABLE regions(
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL
      CHECK (kind IN ('global', 'project', 'workspace', 'session')),
    key TEXT NOT NULL,
    name TEXT NOT NULL,
    path TEXT,
    remote TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE (kind, key)
  );
  INSERT INTO regions(kind, key, name, created_at)
    VALUES ('global', '', 'global', 0);
  CREATE TABLE region_projects(
    workspace INTEGER NOT NULL REFERENCES regions(id) ON DELETE CASCADE,
    project INTEGER NOT NULL REFERENCES regions(id) ON DELETE CASCADE,
    PRIMARY KEY (workspace, project)
  ) WITHOUT ROWID;
  CREATE TABLE facts(
    id INTEGER PRIMARY KEY,
    region INTEGER NOT NULL REFERENCES regions(id) ON DELETE CASCADE,
    kind TEXT NOT NULL
      CHECK (kind IN ('user', 'feedback', 'project', 'reference', 'note')),
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL,
    importance INTEGER NOT NULL DEFAULT 1 CHECK (importance BETWEEN 0 AND 3),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_used_at INTEGER,
    use_count INTEGER NOT NULL DEFAULT 0,
    superseded_by INTEGER REFERENCES facts(id) ON DELETE SET NULL,
    UNIQUE (region, name)
  );
  CREATE INDEX facts_superseded ON facts(superseded_by);
  CREATE TABLE edges(
    src INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    dst INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    rel TEXT NOT NULL
      CHECK (rel IN ('relates', 'supersedes', 'contradicts', 'part_of')),
    origin TEXT NOT NULL CHECK (origin IN ('body', 'explicit')),
    note TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (src, dst, rel)
  ) WITHOUT ROWID;
  CREATE INDEX edges_dst ON edges(dst);
  CREATE VIRTUAL TABLE facts_fts USING fts5(
    name, description, body,
    content = 'facts', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2', prefix = '2 3'
  );
  CREATE TRIGGER facts_fts_insert AFTER INSERT ON facts BEGIN
    INSERT INTO facts_fts(rowid, name, description, body)
      VALUES (new.id, new.name, new.description, new.body);
  END;
  CREATE TRIGGER facts_fts_delete AFTER DELETE ON facts BEGIN
    INSERT INTO facts_fts(facts_fts, rowid, name, description, body)
      VALUES ('delete', old.id, old.name, old.description, old.body);
  END;
  CREATE TRIGGER facts_fts_update
  AFTER UPDATE OF name, description, body ON facts BEGIN
    INSERT INTO facts_fts(facts_fts, rowid, name, description, body)
      VALUES ('delete', old.id, old.name, old.description, old.body);
    INSERT INTO facts_fts(rowid, name, description, body)
      VALUES (new.id, new.name, new.description, new.body);
  END;
  ",
  // 2: entities with `about` links, and dangling `[[links]]`.
  "
  CREATE TABLE entities(
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL
      CHECK (kind IN ('file', 'module', 'person', 'tool', 'topic')),
    key TEXT NOT NULL,
    UNIQUE (kind, key)
  );
  CREATE TABLE about(
    fact INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    entity INTEGER NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
    origin TEXT NOT NULL CHECK (origin IN ('body', 'explicit')),
    PRIMARY KEY (fact, entity)
  ) WITHOUT ROWID;
  CREATE INDEX about_entity ON about(entity);
  CREATE TABLE dangling(
    src INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (src, target)
  ) WITHOUT ROWID;
  CREATE INDEX dangling_target ON dangling(target);
  ",
];

/// The schema version this build writes.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

const FACT_COLUMNS: &str = "id, region, kind, name, description, body, \
  source, importance, created_at, updated_at, last_used_at, use_count, \
  superseded_by";

pub struct SqliteStore {
  conn: Connection,
  path: PathBuf,
  read_only: bool,
}

impl SqliteStore {
  /// Opens (and creates, unless `read_only`) the database at `path`, and
  /// brings its schema up to date. A read-only handle refuses a database
  /// that is missing or needs migrating: the main session opens it
  /// read-write first.
  pub fn open(path: &Path, read_only: bool) -> Result<SqliteStore> {
    let flags = OpenFlags::SQLITE_OPEN_NO_MUTEX
      | if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
      } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
      };
    if read_only && !path.exists() {
      bail!("there is no memory yet at {}", path.display());
    }
    if !read_only && let Some(dir) = path.parent() {
      create_private_dir(dir)?;
    }
    let conn = Connection::open_with_flags(path, flags)
      .with_context(|| format!("cannot open {}", path.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    if read_only {
      let version = user_version(&conn)?;
      if version != SCHEMA_VERSION {
        bail!(
          "the memory at {} has schema version {version}, this chook needs \
           {SCHEMA_VERSION}; open it read-write once to upgrade",
          path.display()
        );
      }
    } else {
      let mode: String =
        conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
      if !mode.eq_ignore_ascii_case("wal") {
        bail!("{} cannot use WAL mode (got {mode})", path.display());
      }
      conn.pragma_update(None, "synchronous", "NORMAL")?;
      make_private(path);
      migrate(&conn, SCHEMA_VERSION)
        .with_context(|| format!("cannot upgrade {}", path.display()))?;
    }
    Ok(SqliteStore {
      conn,
      path: path.to_path_buf(),
      read_only,
    })
  }

  pub fn path(&self) -> &Path {
    &self.path
  }

  fn ids(ids: &[i64]) -> String {
    let list: Vec<String> = ids.iter().map(i64::to_string).collect();
    list.join(",")
  }
}

/// Creates the memory folder, private to the user.
fn create_private_dir(dir: &Path) -> Result<()> {
  if dir.is_dir() {
    return Ok(());
  }
  std::fs::create_dir_all(dir)
    .with_context(|| format!("cannot create {}", dir.display()))?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ =
      std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
  }
  Ok(())
}

/// The database holds personal notes: only the user may read it. SQLite
/// gives the `-wal` and `-shm` files the database's permissions.
fn make_private(path: &Path) {
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ =
      std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
  }
  #[cfg(not(unix))]
  let _ = path;
}

fn user_version(conn: &Connection) -> Result<i64> {
  Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// Applies the migrations up to `target`, each in its own transaction.
/// Safe when several processes open a new database at once: the version
/// is read again inside the write lock.
pub fn migrate(conn: &Connection, target: i64) -> Result<()> {
  loop {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let version = match user_version(conn) {
      Ok(v) => v,
      Err(e) => {
        let _ = conn.execute_batch("ROLLBACK");
        return Err(e);
      }
    };
    if version > SCHEMA_VERSION {
      let _ = conn.execute_batch("ROLLBACK");
      bail!(
        "the memory has schema version {version}, newer than this chook \
         knows ({SCHEMA_VERSION}); update chook"
      );
    }
    if version >= target {
      conn.execute_batch("COMMIT")?;
      return Ok(());
    }
    let sql = MIGRATIONS[version as usize];
    let step = conn
      .execute_batch(sql)
      .and_then(|()| {
        conn.pragma_update(None, "user_version", version + 1)?;
        conn.execute_batch("COMMIT")
      })
      .with_context(|| format!("migration to version {}", version + 1));
    if let Err(e) = step {
      let _ = conn.execute_batch("ROLLBACK");
      return Err(e);
    }
  }
}

fn region_from_row(r: &Row) -> rusqlite::Result<RegionRow> {
  let kind: String = r.get(1)?;
  Ok(RegionRow {
    id: r.get(0)?,
    kind: RegionKind::parse(&kind).map_err(|e| conversion(1, e))?,
    key: r.get(2)?,
    name: r.get(3)?,
    path: r.get(4)?,
    remote: r.get(5)?,
    created_at: r.get(6)?,
  })
}

fn fact_from_row(r: &Row) -> rusqlite::Result<FactRow> {
  let kind: String = r.get(2)?;
  let importance: i64 = r.get(7)?;
  Ok(FactRow {
    id: r.get(0)?,
    region: r.get(1)?,
    kind: Kind::parse(&kind).map_err(|e| conversion(2, e))?,
    name: r.get(3)?,
    description: r.get(4)?,
    body: r.get(5)?,
    source: r.get(6)?,
    importance: importance.clamp(0, 3) as u8,
    created_at: r.get(8)?,
    updated_at: r.get(9)?,
    last_used_at: r.get(10)?,
    use_count: r.get(11)?,
    superseded_by: r.get(12)?,
  })
}

fn edge_from_row(r: &Row) -> rusqlite::Result<EdgeRow> {
  let rel: String = r.get(2)?;
  let origin: String = r.get(3)?;
  Ok(EdgeRow {
    src: r.get(0)?,
    dst: r.get(1)?,
    rel: Rel::parse(&rel).map_err(|e| conversion(2, e))?,
    origin: Origin::parse(&origin),
    note: r.get(4)?,
    created_at: r.get(5)?,
  })
}

fn entity_from(kind: &str, key: String) -> Entity {
  Entity {
    kind: EntityKind::parse(kind).unwrap_or(EntityKind::Topic),
    key,
  }
}

fn conversion(column: usize, e: anyhow::Error) -> rusqlite::Error {
  rusqlite::Error::FromSqlConversionFailure(
    column,
    rusqlite::types::Type::Text,
    e.into(),
  )
}

/// An FTS5 query that matches any of the terms.
fn match_expression(terms: &[Term]) -> String {
  let parts: Vec<String> = terms
    .iter()
    .map(|t| {
      let quoted = format!("\"{}\"", t.text.replace('"', "\"\""));
      if t.prefix {
        format!("{quoted}*")
      } else {
        quoted
      }
    })
    .collect();
  parts.join(" OR ")
}

impl MemoryStore for SqliteStore {
  fn is_read_only(&self) -> bool {
    self.read_only
  }

  fn begin(&mut self, depth: usize) -> Result<()> {
    if depth == 0 {
      // IMMEDIATE takes the write lock up front, so two writers never
      // deadlock upgrading a read lock.
      self.conn.execute_batch("BEGIN IMMEDIATE")?;
    } else {
      self.conn.execute_batch(&format!("SAVEPOINT m{depth}"))?;
    }
    Ok(())
  }

  fn commit(&mut self, depth: usize) -> Result<()> {
    if depth == 0 {
      self.conn.execute_batch("COMMIT")?;
    } else {
      self.conn.execute_batch(&format!("RELEASE m{depth}"))?;
    }
    Ok(())
  }

  fn rollback(&mut self, depth: usize) {
    let sql = if depth == 0 {
      "ROLLBACK".to_string()
    } else {
      format!("ROLLBACK TO m{depth}; RELEASE m{depth}")
    };
    let _ = self.conn.execute_batch(&sql);
  }

  fn restrict_writes(&mut self, writable: Option<&[RegionId]>) -> Result<()> {
    // Connection-local (TEMP) triggers on the shared tables: other
    // connections are unaffected, and nothing reaches the file.
    self.conn.execute_batch(
      "DROP TRIGGER IF EXISTS temp.guard_fact_insert;
       DROP TRIGGER IF EXISTS temp.guard_fact_update;
       DROP TRIGGER IF EXISTS temp.guard_fact_delete;
       DROP TRIGGER IF EXISTS temp.guard_edge_insert;",
    )?;
    let Some(writable) = writable else {
      return Ok(());
    };
    if self.read_only {
      return Ok(());
    }
    let ids = if writable.is_empty() {
      "-1".to_string()
    } else {
      Self::ids(writable)
    };
    let refuse = "SELECT RAISE(ABORT, \
                  'memory: this handle may not write that region')";
    self.conn.execute_batch(&format!(
      "CREATE TEMP TRIGGER guard_fact_insert BEFORE INSERT ON main.facts
       WHEN NEW.region NOT IN ({ids}) BEGIN {refuse}; END;
       CREATE TEMP TRIGGER guard_fact_update
       BEFORE UPDATE OF region, kind, name, description, body, source,
         importance, created_at, updated_at, superseded_by ON main.facts
       WHEN OLD.region NOT IN ({ids}) OR NEW.region NOT IN ({ids})
       BEGIN {refuse}; END;
       CREATE TEMP TRIGGER guard_fact_delete BEFORE DELETE ON main.facts
       WHEN OLD.region NOT IN ({ids}) BEGIN {refuse}; END;
       CREATE TEMP TRIGGER guard_edge_insert BEFORE INSERT ON main.edges
       WHEN (SELECT region FROM main.facts WHERE id = NEW.src) NOT IN ({ids})
        AND (SELECT region FROM main.facts WHERE id = NEW.dst) NOT IN ({ids})
       BEGIN {refuse}; END;"
    ))?;
    Ok(())
  }

  fn region(&self, id: RegionId) -> Result<Option<RegionRow>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT id, kind, key, name, path, remote, created_at FROM regions
       WHERE id = ?1",
    )?;
    Ok(stmt.query_row([id], region_from_row).optional()?)
  }

  fn find_region(
    &self,
    kind: RegionKind,
    key: &str,
  ) -> Result<Option<RegionRow>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT id, kind, key, name, path, remote, created_at FROM regions
       WHERE kind = ?1 AND key = ?2",
    )?;
    Ok(
      stmt
        .query_row(params![kind.as_str(), key], region_from_row)
        .optional()?,
    )
  }

  fn find_project_by_path(&self, path: &str) -> Result<Option<RegionRow>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT id, kind, key, name, path, remote, created_at FROM regions
       WHERE kind = 'project' AND path = ?1 ORDER BY id LIMIT 1",
    )?;
    Ok(stmt.query_row([path], region_from_row).optional()?)
  }

  fn put_region(&mut self, row: &RegionRow) -> Result<RegionId> {
    if row.id == 0 {
      self.conn.execute(
        "INSERT INTO regions(kind, key, name, path, remote, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
          row.kind.as_str(),
          row.key,
          row.name,
          row.path,
          row.remote,
          row.created_at
        ],
      )?;
      Ok(self.conn.last_insert_rowid())
    } else {
      self.conn.execute(
        "UPDATE regions SET key = ?2, name = ?3, path = ?4, remote = ?5
         WHERE id = ?1",
        params![row.id, row.key, row.name, row.path, row.remote],
      )?;
      Ok(row.id)
    }
  }

  fn regions(&self) -> Result<Vec<RegionRow>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT id, kind, key, name, path, remote, created_at FROM regions
       ORDER BY id",
    )?;
    let rows = stmt.query_map([], region_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn add_workspace_projects(
    &mut self,
    workspace: RegionId,
    projects: &[RegionId],
  ) -> Result<()> {
    let mut stmt = self.conn.prepare_cached(
      "INSERT OR IGNORE INTO region_projects(workspace, project)
       VALUES (?1, ?2)",
    )?;
    for project in projects {
      stmt.execute([workspace, *project])?;
    }
    Ok(())
  }

  fn workspace_projects(&self, workspace: RegionId) -> Result<Vec<RegionId>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT project FROM region_projects WHERE workspace = ?1
       ORDER BY project",
    )?;
    let rows = stmt.query_map([workspace], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn delete_region(&mut self, id: RegionId) -> Result<usize> {
    let facts = self
      .conn
      .execute("DELETE FROM facts WHERE region = ?1", [id])?;
    self
      .conn
      .execute("DELETE FROM regions WHERE id = ?1", [id])?;
    Ok(facts)
  }

  fn fact(&self, id: FactId) -> Result<Option<FactRow>> {
    let mut stmt = self.conn.prepare_cached(&format!(
      "SELECT {FACT_COLUMNS} FROM facts WHERE id = ?1"
    ))?;
    Ok(stmt.query_row([id], fact_from_row).optional()?)
  }

  fn find_fact(&self, region: RegionId, name: &str) -> Result<Option<FactRow>> {
    let mut stmt = self.conn.prepare_cached(&format!(
      "SELECT {FACT_COLUMNS} FROM facts WHERE region = ?1 AND name = ?2"
    ))?;
    Ok(
      stmt
        .query_row(params![region, name], fact_from_row)
        .optional()?,
    )
  }

  fn insert_fact(&mut self, f: &FactRow) -> Result<FactId> {
    self.conn.execute(
      "INSERT INTO facts(region, kind, name, description, body, source,
         importance, created_at, updated_at, last_used_at, use_count,
         superseded_by)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
      params![
        f.region,
        f.kind.as_str(),
        f.name,
        f.description,
        f.body,
        f.source,
        f.importance,
        f.created_at,
        f.updated_at,
        f.last_used_at,
        f.use_count,
        f.superseded_by
      ],
    )?;
    Ok(self.conn.last_insert_rowid())
  }

  fn update_fact(&mut self, f: &FactRow) -> Result<()> {
    self.conn.execute(
      "UPDATE facts SET region = ?2, kind = ?3, name = ?4, description = ?5,
         body = ?6, source = ?7, importance = ?8, created_at = ?9,
         updated_at = ?10, superseded_by = ?11
       WHERE id = ?1",
      params![
        f.id,
        f.region,
        f.kind.as_str(),
        f.name,
        f.description,
        f.body,
        f.source,
        f.importance,
        f.created_at,
        f.updated_at,
        f.superseded_by
      ],
    )?;
    Ok(())
  }

  fn delete_facts(&mut self, ids: &[FactId]) -> Result<usize> {
    let mut stmt = self
      .conn
      .prepare_cached("DELETE FROM facts WHERE id = ?1")?;
    let mut n = 0;
    for id in ids {
      n += stmt.execute([id])?;
    }
    Ok(n)
  }

  fn facts_in(
    &self,
    regions: &[RegionId],
    include_superseded: bool,
  ) -> Result<Vec<FactRow>> {
    if regions.is_empty() {
      return Ok(Vec::new());
    }
    let superseded = if include_superseded {
      ""
    } else {
      "AND superseded_by IS NULL"
    };
    let mut stmt = self.conn.prepare(&format!(
      "SELECT {FACT_COLUMNS} FROM facts WHERE region IN ({}) {superseded}
       ORDER BY region, name",
      Self::ids(regions)
    ))?;
    let rows = stmt.query_map([], fact_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn touch(&mut self, ids: &[FactId], now: i64) -> Result<()> {
    let mut stmt = self.conn.prepare_cached(
      "UPDATE facts SET last_used_at = ?2, use_count = use_count + 1
       WHERE id = ?1",
    )?;
    for id in ids {
      stmt.execute([*id, now])?;
    }
    Ok(())
  }

  fn put_edge(&mut self, e: &EdgeRow) -> Result<()> {
    self.conn.execute(
      "INSERT OR REPLACE INTO edges(src, dst, rel, origin, note, created_at)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
      params![
        e.src,
        e.dst,
        e.rel.as_str(),
        e.origin.as_str(),
        e.note,
        e.created_at
      ],
    )?;
    Ok(())
  }

  fn delete_edge(
    &mut self,
    src: FactId,
    dst: FactId,
    rel: Rel,
  ) -> Result<bool> {
    let n = self.conn.execute(
      "DELETE FROM edges WHERE src = ?1 AND dst = ?2 AND rel = ?3",
      params![src, dst, rel.as_str()],
    )?;
    Ok(n > 0)
  }

  fn delete_edges_from(&mut self, src: FactId, origin: Origin) -> Result<()> {
    self.conn.execute(
      "DELETE FROM edges WHERE src = ?1 AND origin = ?2",
      params![src, origin.as_str()],
    )?;
    Ok(())
  }

  fn edges_touching(&self, ids: &[FactId]) -> Result<Vec<EdgeRow>> {
    if ids.is_empty() {
      return Ok(Vec::new());
    }
    let list = Self::ids(ids);
    let mut stmt = self.conn.prepare(&format!(
      "SELECT src, dst, rel, origin, note, created_at FROM edges
       WHERE src IN ({list}) OR dst IN ({list})
       ORDER BY src, dst, rel"
    ))?;
    let rows = stmt.query_map([], edge_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn neighbours(&self, ids: &[FactId], depth: u32) -> Result<Vec<Neighbour>> {
    if ids.is_empty() || depth == 0 {
      return Ok(Vec::new());
    }
    let list = Self::ids(ids);
    // A recursive walk over the edges in both directions; UNION drops
    // repeated rows, the depth limit ends cycles.
    let mut stmt = self.conn.prepare(&format!(
      "WITH RECURSIVE walk(id, via, rel, outgoing, depth) AS (
         SELECT dst, src, rel, 1, 1 FROM edges WHERE src IN ({list})
         UNION
         SELECT src, dst, rel, 0, 1 FROM edges WHERE dst IN ({list})
         UNION
         SELECT e.dst, e.src, e.rel, 1, w.depth + 1
           FROM walk w JOIN edges e ON e.src = w.id WHERE w.depth < ?1
         UNION
         SELECT e.src, e.dst, e.rel, 0, w.depth + 1
           FROM walk w JOIN edges e ON e.dst = w.id WHERE w.depth < ?1
       )
       SELECT id, via, rel, outgoing, depth FROM walk
       WHERE id NOT IN ({list})
       ORDER BY depth, id, via, rel"
    ))?;
    let rows = stmt.query_map([depth], |r| {
      let rel: String = r.get(2)?;
      let outgoing: i64 = r.get(3)?;
      Ok(Neighbour {
        id: r.get(0)?,
        via: r.get(1)?,
        rel: Rel::parse(&rel).map_err(|e| conversion(2, e))?,
        outgoing: outgoing != 0,
        depth: r.get(4)?,
      })
    })?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for row in rows {
      let n = row?;
      if seen.insert(n.id) {
        out.push(n);
      }
    }
    Ok(out)
  }

  fn set_dangling(&mut self, src: FactId, targets: &[String]) -> Result<()> {
    self
      .conn
      .execute("DELETE FROM dangling WHERE src = ?1", [src])?;
    for target in targets {
      self.add_dangling(src, target)?;
    }
    Ok(())
  }

  fn add_dangling(&mut self, src: FactId, target: &str) -> Result<()> {
    self.conn.execute(
      "INSERT OR IGNORE INTO dangling(src, target) VALUES (?1, ?2)",
      params![src, target],
    )?;
    Ok(())
  }

  fn dangling_from(&self, src: FactId) -> Result<Vec<String>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT target FROM dangling WHERE src = ?1 ORDER BY target",
    )?;
    let rows = stmt.query_map([src], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn dangling_to(&self, target: &str) -> Result<Vec<FactId>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT src FROM dangling WHERE target = ?1 ORDER BY src",
    )?;
    let rows = stmt.query_map([target], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn remove_dangling(&mut self, src: FactId, target: &str) -> Result<()> {
    self.conn.execute(
      "DELETE FROM dangling WHERE src = ?1 AND target = ?2",
      params![src, target],
    )?;
    Ok(())
  }

  fn set_about(
    &mut self,
    fact: FactId,
    entities: &[Entity],
    origin: Origin,
  ) -> Result<()> {
    self.conn.execute(
      "DELETE FROM about WHERE fact = ?1 AND origin = ?2",
      params![fact, origin.as_str()],
    )?;
    for entity in entities {
      self.add_about(fact, entity, origin)?;
    }
    Ok(())
  }

  fn add_about(
    &mut self,
    fact: FactId,
    entity: &Entity,
    origin: Origin,
  ) -> Result<()> {
    self.conn.execute(
      "INSERT OR IGNORE INTO entities(kind, key) VALUES (?1, ?2)",
      params![entity.kind.as_str(), entity.key],
    )?;
    // An explicit link wins over the same one found in the body.
    self.conn.execute(
      "INSERT INTO about(fact, entity, origin)
       SELECT ?1, id, ?4 FROM entities WHERE kind = ?2 AND key = ?3
       ON CONFLICT (fact, entity) DO UPDATE SET origin = 'explicit'
       WHERE excluded.origin = 'explicit'",
      params![fact, entity.kind.as_str(), entity.key, origin.as_str()],
    )?;
    Ok(())
  }

  fn about(&self, fact: FactId) -> Result<Vec<(Entity, Origin)>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT e.kind, e.key, a.origin FROM about a
       JOIN entities e ON e.id = a.entity
       WHERE a.fact = ?1 ORDER BY e.kind, e.key",
    )?;
    let rows = stmt.query_map([fact], |r| {
      let kind: String = r.get(0)?;
      let origin: String = r.get(2)?;
      Ok((entity_from(&kind, r.get(1)?), Origin::parse(&origin)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn facts_about_file(&self, path: &str) -> Result<Vec<(FactId, Entity)>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT a.fact, e.kind, e.key FROM about a
       JOIN entities e ON e.id = a.entity
       WHERE e.kind = 'file' AND (
         e.key = ?1
         OR substr(e.key, -length(?1) - 1) = '/' || ?1
         OR substr(?1, -length(e.key) - 1) = '/' || e.key)
       ORDER BY a.fact",
    )?;
    let rows = stmt.query_map([path], |r| {
      let kind: String = r.get(1)?;
      Ok((r.get(0)?, entity_from(&kind, r.get(2)?)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn facts_about_keys(&self, keys: &[String]) -> Result<Vec<(FactId, Entity)>> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT a.fact, e.kind, e.key FROM about a
       JOIN entities e ON e.id = a.entity
       WHERE e.kind != 'file' AND e.key = ?1 ORDER BY a.fact",
    )?;
    let mut out = Vec::new();
    for key in keys {
      let rows = stmt.query_map([key], |r| {
        let kind: String = r.get(1)?;
        Ok((r.get(0)?, entity_from(&kind, r.get(2)?)))
      })?;
      for row in rows {
        out.push(row?);
      }
    }
    Ok(out)
  }

  fn search(
    &self,
    terms: &[Term],
    regions: &[RegionId],
    include_superseded: bool,
    limit: usize,
  ) -> Result<Vec<SearchHit>> {
    if terms.is_empty() || regions.is_empty() {
      return Ok(Vec::new());
    }
    let superseded = if include_superseded {
      ""
    } else {
      "AND f.superseded_by IS NULL"
    };
    // bm25 weights: a word in the name counts most, then the
    // description, then the body. bm25 is negative; lower is better.
    let mut stmt = self.conn.prepare_cached(&format!(
      "SELECT f.id, bm25(facts_fts, 4.0, 2.0, 1.0) AS rank
       FROM facts_fts JOIN facts f ON f.id = facts_fts.rowid
       WHERE facts_fts MATCH ?1 AND f.region IN ({}) {superseded}
       ORDER BY rank LIMIT ?2",
      Self::ids(regions)
    ))?;
    let rows =
      stmt.query_map(params![match_expression(terms), limit as i64], |r| {
        let rank: f64 = r.get(1)?;
        Ok(SearchHit {
          id: r.get(0)?,
          score: -rank,
        })
      })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  fn stats(&self) -> Result<StoreStats> {
    let count = |sql: &str| -> Result<i64> {
      Ok(self.conn.query_row(sql, [], |r| r.get(0))?)
    };
    let mut regions = Vec::new();
    for kind in RegionKind::ALL {
      let n: i64 = self.conn.query_row(
        "SELECT count(*) FROM regions WHERE kind = ?1",
        [kind.as_str()],
        |r| r.get(0),
      )?;
      regions.push((kind, n));
    }
    let mut by_kind = Vec::new();
    for kind in Kind::ALL {
      let n: i64 = self.conn.query_row(
        "SELECT count(*) FROM facts WHERE kind = ?1",
        [kind.as_str()],
        |r| r.get(0),
      )?;
      by_kind.push((kind, n));
    }
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let mut wal = self.path.clone().into_os_string();
    wal.push("-wal");
    Ok(StoreStats {
      regions,
      facts: count("SELECT count(*) FROM facts")?,
      superseded: count(
        "SELECT count(*) FROM facts WHERE superseded_by IS NOT NULL",
      )?,
      by_kind,
      edges: count("SELECT count(*) FROM edges")?
        + count("SELECT count(*) FROM about")?,
      dangling: count("SELECT count(*) FROM dangling")?,
      entities: count("SELECT count(*) FROM entities")?,
      schema_version: user_version(&self.conn)?,
      bytes: size(&self.path) + size(Path::new(&wal)),
    })
  }
}
