//! Tests of the memory, each in its own temporary folder.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::engine::{Memory, PromoteTo, RememberInput};
use super::export;
use super::recall::Via;
use super::sqlite::{self, SCHEMA_VERSION, SqliteStore};
use super::store::{FactRow, MemoryStore};
use super::tools;
use super::types::{
  Context, Kind, MemoryAccess, ProjectRef, RegionKind, RegionSet, WorkspaceRef,
};

const DAY: i64 = 86_400;
const NOW: i64 = 1_800_000_000;

struct Fixture {
  _temp: tempfile::TempDir,
  base: PathBuf,
  db: PathBuf,
}

impl Fixture {
  fn new() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(temp.path()).unwrap();
    let db = base.join("data/memory");
    Fixture {
      _temp: temp,
      base,
      db,
    }
  }

  fn project(&self, name: &str) -> ProjectRef {
    let root = self.base.join(name);
    std::fs::create_dir_all(&root).unwrap();
    ProjectRef::at(&root)
  }

  fn workspace(&self, name: &str, projects: Vec<ProjectRef>) -> WorkspaceRef {
    let dir = self.base.join("workspaces").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    WorkspaceRef::new(name, &dir, projects)
  }

  fn open(&self, ctx: &Context, access: MemoryAccess) -> Memory {
    let mut m = Memory::open(&self.db, ctx, access, "main").unwrap();
    m.set_clock(Some(NOW));
    m
  }

  fn main(&self, ctx: &Context) -> Memory {
    self.open(ctx, MemoryAccess::main())
  }

  fn admin(&self) -> Memory {
    let mut m = Memory::open_admin(&self.db).unwrap();
    m.set_clock(Some(NOW));
    m
  }
}

fn input(name: &str, description: &str, body: &str) -> RememberInput {
  RememberInput {
    name: name.into(),
    description: description.into(),
    body: body.into(),
    ..RememberInput::default()
  }
}

fn put(m: &mut Memory, name: &str, description: &str, body: &str) -> FactRow {
  m.remember(input(name, description, body)).unwrap().fact.row
}

fn put_in(
  m: &mut Memory,
  region: RegionKind,
  name: &str,
  description: &str,
) -> FactRow {
  let mut i = input(name, description, "");
  i.region = Some(region);
  m.remember(i).unwrap().fact.row
}

fn names(found: &[super::Recalled]) -> Vec<String> {
  found.iter().map(|r| r.fact.name.clone()).collect()
}

fn visible(m: &Memory) -> Vec<String> {
  let mut v: Vec<String> = m
    .list(RegionSet::ALL, false)
    .unwrap()
    .into_iter()
    .map(|f| f.name.clone())
    .collect();
  v.sort();
  v
}

#[test]
fn upsert_keeps_id_and_bumps_updated() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  let mut first = input("prefers-short", "Wants short answers", "body");
  first.kind = Some(Kind::Feedback);
  first.importance = Some(2);
  let a = m.remember(first).unwrap();
  assert!(a.created);
  assert_eq!(a.fact.region, RegionKind::Project);
  m.set_clock(Some(NOW + 100));
  let b = m
    .remember(input("prefers-short", "Wants very short answers", "new"))
    .unwrap();
  assert!(!b.created);
  assert_eq!(b.fact.id, a.fact.id);
  assert_eq!(b.fact.created_at, NOW);
  assert_eq!(b.fact.updated_at, NOW + 100);
  assert_eq!(b.fact.description, "Wants very short answers");
  // Kind and importance stay when not given.
  assert_eq!(b.fact.kind, Kind::Feedback);
  assert_eq!(b.fact.importance, 2);
  assert_eq!(m.list(RegionSet::ALL, true).unwrap().len(), 1);
}

#[test]
fn validation() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  let err = m.remember(input("Bad Name!", "d", "")).unwrap_err();
  assert!(err.to_string().contains("`bad-name`"), "{err}");
  let err = m.remember(input("ok", "two\nlines", "")).unwrap_err();
  assert!(err.to_string().contains("one line"), "{err}");
  let long = "d".repeat(201);
  assert!(m.remember(input("ok", &long, "")).is_err());
  assert!(m.remember(input("ok", "d", &"b".repeat(8193))).is_err());
  let mut i = input("ok", "d", "");
  i.importance = Some(4);
  assert!(m.remember(i).is_err());
  assert!(m.remember(input("ok", " ", "")).is_err());
  assert!(m.remember(input("ok", "d", &"b".repeat(8192))).is_ok());
}

#[test]
fn links_dangling_and_relinking() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(&mut m, "b", "fact b", "");
  let a = m
    .remember(input(
      "a",
      "fact a",
      "see [[b]] and [[c]] and [[Not A Name]]",
    ))
    .unwrap();
  assert_eq!(a.links, ["b"]);
  assert_eq!(a.dangling, ["c"]);
  let d = m.details("a").unwrap();
  assert_eq!(d.links_out.len(), 1);
  assert_eq!(d.dangling, ["c"]);

  // Creating `c` connects the dangling link.
  put(&mut m, "c", "fact c", "");
  let d = m.details("a").unwrap();
  let out: Vec<&str> = d.links_out.iter().map(|(_, n)| n.as_str()).collect();
  assert_eq!(out, ["b", "c"]);
  assert!(d.dangling.is_empty());
  assert_eq!(m.details("c").unwrap().links_in.len(), 1);

  // Forgetting `c` makes the link dangle again.
  m.forget("c").unwrap();
  assert_eq!(m.details("a").unwrap().dangling, ["c"]);

  // Updating the body recomputes the links; explicit links stay.
  m.link("a", "b", super::Rel::Contradicts).unwrap();
  m.remember(input("a", "fact a", "nothing linked")).unwrap();
  let d = m.details("a").unwrap();
  assert_eq!(d.links_out, [(super::Rel::Contradicts, "b".to_string())]);
  assert!(d.dangling.is_empty());
}

#[test]
fn recall_ranks_by_text_importance_and_recency() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  // Same text, different importance.
  let mut low = input("cache-a", "the build cache lives in target", "");
  low.importance = Some(0);
  let mut high = input("cache-b", "the build cache lives in target", "");
  high.importance = Some(3);
  m.remember(low).unwrap();
  m.remember(high).unwrap();
  let found = m.recall("build cache", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["cache-b", "cache-a"]);
  assert!(found[0].reasons.iter().any(|r| r.contains("importance 3")));
  assert!(found[0].reasons[0].contains("\"build\" in description"));

  // Same text and importance, one old.
  m.set_clock(Some(NOW - 200 * DAY));
  put(&mut m, "deploy-old", "deploy with the release script", "");
  m.set_clock(Some(NOW));
  put(&mut m, "deploy-new", "deploy with the release script", "");
  let found = m.recall("release script", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["deploy-new", "deploy-old"]);
  assert!(found[1].score < found[0].score * 0.6);

  // A word in the name beats the same word only in the body.
  put(&mut m, "landlock-rules", "kernel rules", "");
  put(
    &mut m,
    "kernel-notes",
    "kernel notes",
    "mentions landlock once",
  );
  let found = m.recall("landlock", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found)[..2], ["landlock-rules", "kernel-notes"]);
  // Prefixes match longer words.
  let found = m.recall("landl", RegionSet::ALL, 5).unwrap();
  assert_eq!(found.len(), 2);
  assert!(m.recall("zebra", RegionSet::ALL, 5).unwrap().is_empty());
}

#[test]
fn recall_expands_neighbours_with_reasons() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(
    &mut m,
    "gpg-signing",
    "commits are signed",
    "see [[unlock-keys]]",
  );
  put(&mut m, "unlock-keys", "how the key gets unlocked", "");
  put(&mut m, "old-way", "an older approach", "");
  put(&mut m, "unrelated", "nothing to do with it", "");
  m.link("old-way", "gpg-signing", super::Rel::Contradicts)
    .unwrap();
  let found = m.recall("signed commits", RegionSet::ALL, 10).unwrap();
  assert_eq!(found[0].fact.name, "gpg-signing");
  let by_name = |n: &str| found.iter().find(|r| r.fact.name == n).unwrap();
  let unlock = by_name("unlock-keys");
  assert_eq!(unlock.via, Via::Link);
  assert!(
    unlock
      .reasons
      .iter()
      .any(|r| r == "[gpg-signing] relates this"),
    "{:?}",
    unlock.reasons
  );
  let old = by_name("old-way");
  assert!(
    old.reasons.iter().any(|r| r == "contradicts [gpg-signing]"),
    "{:?}",
    old.reasons
  );
  assert!(old.score < found[0].score);
  assert!(!names(&found).contains(&"unrelated".to_string()));
}

#[test]
fn recall_matches_files_and_entities() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(
    &mut m,
    "agent-loop",
    "the agent loop retries tool calls",
    "Lives in `src/agent.rs`.",
  );
  let mut i = input("sandbox-note", "kernel restrictions", "");
  i.about = Some(vec!["topic:landlock".into(), "tool:cargo".into()]);
  m.remember(i).unwrap();
  put(&mut m, "other", "unrelated words", "");

  let found = m
    .recall("/home/me/src/p/src/agent.rs", RegionSet::ALL, 5)
    .unwrap();
  assert_eq!(names(&found), ["agent-loop"]);
  assert_eq!(found[0].via, Via::Entity);
  assert!(
    found[0]
      .reasons
      .iter()
      .any(|r| r == "about file:src/agent.rs")
  );
  let found = m.recall("agent.rs", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["agent-loop"]);

  let found = m.recall("landlock", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["sandbox-note"]);
  assert!(found[0].reasons.iter().any(|r| r == "about topic:landlock"));
  let about = m.details("sandbox-note").unwrap().about;
  assert_eq!(about.len(), 2);
}

#[test]
fn superseded_facts_leave_recall_and_index() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(&mut m, "port-old", "the server listens on port 8080", "");
  put(&mut m, "port-new", "the server listens on port 9090", "");
  m.supersede("port-old", "port-new", "moved in the 2.0 release")
    .unwrap();
  let found = m.recall("server port", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["port-new"]);
  let index = m.index(10_000).unwrap();
  assert!(index.contains("[port-new]") && !index.contains("[port-old]"));
  let d = m.details("port-old").unwrap();
  assert_eq!(
    d.superseded_by,
    Some(("port-new".into(), Some("moved in the 2.0 release".into())))
  );
  assert!(m.supersede("port-new", "port-new", "x").is_err());
  assert!(m.supersede("port-new", "port-old", "x").is_err());
  // Still listed when asked for the history.
  assert_eq!(m.list(RegionSet::ALL, true).unwrap().len(), 2);
  assert_eq!(m.list(RegionSet::ALL, false).unwrap().len(), 1);
}

#[test]
fn index_groups_by_region_within_budget() {
  let fx = Fixture::new();
  let p = fx.project("alpha");
  let ws = fx.workspace("alpha-fix", vec![p.clone()]);
  let ctx = Context::workspace(ws).with_session("s1");
  let mut m = fx.main(&ctx);
  put_in(&mut m, RegionKind::Global, "g-one", "a global fact");
  put_in(&mut m, RegionKind::Project, "p-one", "a project fact");
  put_in(&mut m, RegionKind::Workspace, "w-one", "a workspace fact");
  put_in(&mut m, RegionKind::Session, "s-one", "a session fact");
  let index = m.index(10_000).unwrap();
  assert_eq!(
    index,
    "## workspace alpha-fix\n- [w-one] (note) — a workspace fact\n\n\
     ## project alpha\n- [p-one] (note) — a project fact\n\n\
     ## global\n- [g-one] (note) — a global fact\n"
  );

  for i in 0..60 {
    let mut f = input(&format!("fact-{i:02}"), &format!("fact number {i}"), "");
    f.region = Some(RegionKind::Project);
    f.importance = Some(if i == 59 { 3 } else { 1 });
    m.remember(f).unwrap();
  }
  for budget in [200, 500, 1000] {
    let index = m.index(budget).unwrap();
    assert!(index.chars().count() <= budget, "{budget}: {index}");
    assert!(index.contains("more not listed"), "{index}");
    // The most important fact always makes it.
    assert!(index.contains("[fact-59]"), "{index}");
  }
  assert_eq!(m.index(0).unwrap().chars().count(), 0);
}

#[test]
fn secrets_are_refused_and_prose_is_not() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  let key = format!("{}{}", "sk-", "Ab1".repeat(14));
  let pem = ["-----BEGIN", " PRIVATE", " KEY-----\nMIIB\n"].concat();
  let gh = format!("{}{}", "ghp_", "x9".repeat(18));
  for (desc, body) in [
    ("the api key", key.as_str()),
    ("deploy key", pem.as_str()),
    (gh.as_str(), "token in the description"),
  ] {
    let err = m.remember(input("leak", desc, body)).unwrap_err();
    let text = err.to_string();
    assert!(text.starts_with("refused:"), "{text}");
    assert!(!text.contains(&key) && !text.contains(&gh), "{text}");
  }
  let mut i = input("leak", "fine", "fine");
  i.about = Some(vec![key.clone()]);
  assert!(m.remember(i).is_err());
  assert!(m.list(RegionSet::ALL, true).unwrap().is_empty());
  put(
    &mut m,
    "key-location",
    "where the API key is kept",
    "The key is in the system keyring under provider `gw`; never in \
     config.toml. Commit 7b85e75 moved it. `let key = cfg.api_key;`",
  );
}

#[test]
fn read_only_handle_refuses_writes_at_both_levels() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p"));
  let mut main = fx.main(&ctx);
  put(&mut main, "fact", "a fact", "");
  let mut ro = fx.open(&ctx, MemoryAccess::read_only());
  assert_eq!(ro.recall("fact", RegionSet::ALL, 5).unwrap().len(), 1);
  let err = ro.remember(input("x", "d", "")).unwrap_err();
  assert!(err.to_string().contains("only read"), "{err}");
  assert!(ro.forget("fact").is_err());
  assert!(ro.writable_regions().is_empty());
  // The tools offer nothing that writes, and refuse if called anyway.
  let defs = ro.tool_definitions();
  let names: Vec<&str> = defs
    .iter()
    .map(|d| d["function"]["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, ["recall", "memory_get"]);
  let out =
    tools::call(&mut ro, "remember", r#"{"name":"x","description":"d"}"#);
  assert!(out.unwrap().starts_with("Error:"));
  // Touch is a no-op, not an error.
  ro.touch(&[1]).unwrap();

  // SQLite itself refuses: the file is opened read-only.
  let mut store = SqliteStore::open(&fx.db.join("memory.db"), true).unwrap();
  let mut row = main.get("fact").unwrap().unwrap().row;
  row.id = 0;
  row.name = "sneaky".into();
  let err = store.insert_fact(&row).unwrap_err();
  assert!(format!("{err:#}").contains("readonly"), "{err:#}");
  assert!(store.begin(0).is_err() || store.insert_fact(&row).is_err());
}

#[test]
fn visibility_per_context() {
  let fx = Fixture::new();
  let p1 = fx.project("one");
  let p2 = fx.project("two");
  let ws = fx.workspace("one-task", vec![p1.clone()]);
  // Texts of equal length, so BM25 scores them alike.
  put_in(
    &mut fx.main(&Context::global()),
    RegionKind::Global,
    "g",
    "shared x",
  );
  put(
    &mut fx.main(&Context::project(p1.clone())),
    "p1",
    "shared y",
    "",
  );
  put(
    &mut fx.main(&Context::project(p2.clone())),
    "p2",
    "shared z",
    "",
  );
  let mut wm = fx.main(&Context::workspace(ws.clone()));
  put(&mut wm, "w", "shared w", "");
  assert_eq!(visible(&wm), ["g", "p1", "w"]);
  // Same words everywhere: the workspace ranks first, global last.
  let found = wm.recall("shared", RegionSet::ALL, 10).unwrap();
  assert_eq!(names(&found), ["w", "p1", "g"]);
  assert_eq!(
    visible(&fx.main(&Context::project(p1.clone()))),
    ["g", "p1"]
  );
  assert_eq!(
    visible(&fx.main(&Context::project(p2.clone()))),
    ["g", "p2"]
  );
  assert_eq!(visible(&fx.main(&Context::global())), ["g"]);
  // A filter narrows the regions.
  let only = wm.recall("shared", RegionSet::GLOBAL, 10).unwrap();
  assert_eq!(names(&only), ["g"]);
  // A workspace remembers its projects even when opened without them.
  let bare = WorkspaceRef::new("one-task", &ws.dir, Vec::new());
  assert_eq!(
    visible(&fx.main(&Context::workspace(bare))),
    ["g", "p1", "w"]
  );
  // `region/name` picks among equal names.
  put_in(&mut wm, RegionKind::Global, "w", "global namesake");
  assert_eq!(wm.get("w").unwrap().unwrap().region, RegionKind::Workspace);
  assert_eq!(
    wm.get("global/w").unwrap().unwrap().description,
    "global namesake"
  );
  assert_eq!(
    wm.get("user/w").unwrap().unwrap().region,
    RegionKind::Global
  );
}

#[test]
fn moved_and_second_clones_share_project_memory() {
  let fx = Fixture::new();
  let remote = "git@example.org:me/thing.git";
  let a = fx.project("clone-a").with_remote(remote);
  let b = fx
    .project("clone-b")
    .with_remote("https://example.org/me/thing");
  put(&mut fx.main(&Context::project(a)), "fact", "shared", "");
  assert_eq!(visible(&fx.main(&Context::project(b))), ["fact"]);
  // A repository without a remote that gets one keeps its memory.
  let c = fx.project("local");
  put(
    &mut fx.main(&Context::project(c.clone())),
    "mine",
    "local",
    "",
  );
  let c = c.with_remote("https://example.org/me/local.git");
  assert_eq!(visible(&fx.main(&Context::project(c))), ["mine"]);
}

#[test]
fn helper_writes_only_its_workspace() {
  let fx = Fixture::new();
  let p = fx.project("proj");
  let ws = fx.workspace("proj-helper", vec![p.clone()]);
  let mut main = fx.main(&Context::project(p.clone()));
  put(&mut main, "project-fact", "decided by the main agent", "");
  put_in(&mut main, RegionKind::Global, "global-fact", "a preference");

  let mut h = fx.open(&Context::workspace(ws.clone()), MemoryAccess::helper());
  assert_eq!(visible(&h), ["global-fact", "project-fact"]);
  let saved = h
    .remember(input(
      "helper-note",
      "found while working",
      "[[project-fact]]",
    ))
    .unwrap();
  assert_eq!(saved.fact.region, RegionKind::Workspace);
  assert_eq!(saved.links, ["project-fact"]);
  for region in [RegionKind::Project, RegionKind::Global] {
    let mut i = input("escape", "d", "");
    i.region = Some(region);
    let err = h.remember(i).unwrap_err().to_string();
    assert!(err.contains("may not change"), "{err}");
  }
  assert!(h.forget("project-fact").is_err());
  assert!(h.supersede("project-fact", "helper-note", "x").is_err());
  assert!(
    h.link("project-fact", "helper-note", super::Rel::Relates)
      .is_err()
  );
  h.link("helper-note", "global-fact", super::Rel::Relates)
    .unwrap();
  // Helpers can still mark facts as used.
  let pf = h.get("project-fact").unwrap().unwrap();
  h.touch(&[pf.id]).unwrap();

  // The tool offers only the workspace (and session) for remember.
  let defs = h.tool_definitions();
  let remember = defs
    .iter()
    .find(|d| d["function"]["name"] == "remember")
    .unwrap();
  let regions = &remember["function"]["parameters"]["properties"]["region"];
  assert_eq!(regions["enum"], serde_json::json!(["workspace"]));
  let out = tools::call(
    &mut h,
    "remember",
    r#"{"name":"x","description":"d","body":"","region":"project"}"#,
  )
  .unwrap();
  assert!(
    out.starts_with("Error:") && out.contains("may not"),
    "{out}"
  );

  // Below the API, SQLite's connection triggers refuse too.
  let mut row = pf.row.clone();
  row.id = 0;
  row.name = "forged".into();
  let err = h.store.insert_fact(&row).unwrap_err();
  assert!(format!("{err:#}").contains("may not write"), "{err:#}");
  let mut changed = pf.row.clone();
  changed.body = "tampered".into();
  assert!(h.store.update_fact(&changed).is_err());
  assert!(h.store.delete_facts(&[pf.id]).is_err());
  let main_fact = main.get("project-fact").unwrap().unwrap();
  assert_eq!(main_fact.body, "");
  // The main handle is not affected by the helper's triggers.
  put(&mut main, "project-fact", "still writable by main", "");
}

#[test]
fn promote_moves_workspace_facts_up() {
  let fx = Fixture::new();
  let p = fx.project("proj");
  let ws = fx.workspace("proj-helper", vec![p.clone()]);
  let mut h = fx.open(&Context::workspace(ws.clone()), MemoryAccess::helper());
  put(&mut h, "keep-me", "worth keeping", "[[also-keep]]");
  put(&mut h, "also-keep", "also worth it", "");
  put(&mut h, "clash", "same name as a project fact", "");
  put(&mut h, "pref", "a preference", "");
  let keep_id = h.get("keep-me").unwrap().unwrap().id;
  assert!(h.promote(&ws, &["keep-me"], PromoteTo::Global).is_err());

  let mut main = fx.main(&Context::project(p.clone()));
  put(&mut main, "clash", "the project's own", "");
  assert_eq!(main.workspace_facts(&ws).unwrap().len(), 4);
  let report = main
    .promote(
      &ws,
      &["keep-me", "also-keep", "clash", "nope"],
      PromoteTo::Project(None),
    )
    .unwrap();
  assert_eq!(report.moved, ["keep-me", "also-keep"]);
  assert_eq!(report.conflicts, ["clash"]);
  assert_eq!(report.missing, ["nope"]);
  let report = main.promote(&ws, &["pref"], PromoteTo::Global).unwrap();
  assert_eq!(report.moved, ["pref"]);
  let main = fx.main(&Context::project(p.clone()));
  assert_eq!(visible(&main), ["also-keep", "clash", "keep-me", "pref"]);
  let kept = main.get("keep-me").unwrap().unwrap();
  assert_eq!(kept.id, keep_id);
  assert_eq!(kept.region, RegionKind::Project);
  assert_eq!(main.details("keep-me").unwrap().links_out.len(), 1);
  assert_eq!(
    main.get("clash").unwrap().unwrap().description,
    "the project's own"
  );
}

#[test]
fn multi_project_workspace() {
  let fx = Fixture::new();
  let p1 = fx.project("front");
  let p2 = fx.project("back");
  put(
    &mut fx.main(&Context::project(p1.clone())),
    "api-shape",
    "front uses the api",
    "",
  );
  put(
    &mut fx.main(&Context::project(p2.clone())),
    "api-server",
    "back serves the api",
    "",
  );
  let ws = fx.workspace("fullstack", vec![p1.clone(), p2.clone()]);
  let mut m = fx.main(&Context::workspace(ws.clone()));
  put(
    &mut m,
    "api-plan",
    "the api change spans both",
    "[[api-server]]",
  );
  let found = m.recall("api", RegionSet::ALL, 10).unwrap();
  assert_eq!(names(&found)[0], "api-plan");
  let mut all = names(&found);
  all.sort();
  assert_eq!(all, ["api-plan", "api-server", "api-shape"]);
  let err = m
    .promote(&ws, &["api-plan"], PromoteTo::Project(None))
    .unwrap_err();
  assert!(err.to_string().contains("several projects"), "{err}");
  let report = m
    .promote(&ws, &["api-plan"], PromoteTo::Project(Some(p2.clone())))
    .unwrap();
  assert_eq!(report.moved, ["api-plan"]);
  assert_eq!(
    visible(&fx.main(&Context::project(p2))),
    ["api-plan", "api-server"]
  );
  assert_eq!(visible(&fx.main(&Context::project(p1))), ["api-shape"]);
}

#[test]
fn drop_workspace_deletes_its_region() {
  let fx = Fixture::new();
  let p = fx.project("proj");
  let ws = fx.workspace("proj-helper", vec![p.clone()]);
  let mut h = fx.open(&Context::workspace(ws.clone()), MemoryAccess::helper());
  put(&mut h, "n1", "note one", "");
  put(&mut h, "n2", "note two", "");
  assert!(h.drop_workspace(&ws).is_err());
  drop(h);
  // A project fact that links into the workspace.
  let mut wm = fx.main(&Context::workspace(ws.clone()));
  put_in(&mut wm, RegionKind::Project, "pf", "project fact");
  wm.remember(RememberInput {
    region: Some(RegionKind::Project),
    ..input("pf", "project fact", "see [[n1]]")
  })
  .unwrap();
  let mut main = fx.main(&Context::project(p.clone()));
  assert_eq!(main.drop_workspace(&ws).unwrap(), 2);
  assert_eq!(main.drop_workspace(&ws).unwrap(), 0);
  assert_eq!(main.details("pf").unwrap().dangling, ["n1"]);
  let again = fx.main(&Context::workspace(ws));
  assert_eq!(visible(&again), ["pf"]);
}

#[test]
fn session_notes_end_with_the_session() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p")).with_session("abc");
  let mut m = fx.main(&ctx);
  put_in(&mut m, RegionKind::Session, "scratch", "temporary note");
  put(&mut m, "kept", "a project fact", "");
  assert_eq!(m.recall("temporary", RegionSet::ALL, 5).unwrap().len(), 1);
  assert!(!m.index(1000).unwrap().contains("scratch"));
  assert_eq!(m.end_session().unwrap(), 1);
  assert_eq!(visible(&fx.main(&ctx)), ["kept"]);
}

#[test]
fn touch_counts_use() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  let f = put(&mut m, "f", "fact", "");
  m.set_clock(Some(NOW + 50));
  m.touch(&[f.id]).unwrap();
  m.touch(&[f.id]).unwrap();
  let f = m.get("f").unwrap().unwrap();
  assert_eq!(f.use_count, 2);
  assert_eq!(f.last_used_at, Some(NOW + 50));
  assert_eq!(f.updated_at, NOW);
}

#[test]
fn graph_walk_goes_several_hops() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(&mut m, "d", "d", "");
  put(&mut m, "c", "c", "[[d]]");
  put(&mut m, "b", "b", "[[c]]");
  let a = put(&mut m, "a", "a", "[[b]]");
  let one = m.store.neighbours(&[a.id], 1).unwrap();
  assert_eq!(one.len(), 1);
  let three = m.store.neighbours(&[a.id], 3).unwrap();
  let depths: Vec<u32> = three.iter().map(|n| n.depth).collect();
  assert_eq!(depths, [1, 2, 3]);
  assert!(three.iter().all(|n| n.outgoing));
}

#[test]
fn concurrent_reader_while_writer_writes() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p"));
  drop(fx.main(&ctx));
  let db = fx.db.clone();
  let ctx2 = ctx.clone();
  let writer = std::thread::spawn(move || {
    let mut m = Memory::open(&db, &ctx2, MemoryAccess::main(), "w").unwrap();
    for i in 0..300 {
      m.remember(input(&format!("fact-{i}"), "concurrent fact", ""))
        .unwrap();
    }
  });
  let reader = {
    let db = fx.db.clone();
    std::thread::spawn(move || {
      let m = Memory::open(&db, &ctx, MemoryAccess::read_only(), "r").unwrap();
      let mut last = 0;
      let mut rounds = 0;
      loop {
        let n = m.list(RegionSet::ALL, false).unwrap().len();
        assert!(n >= last, "went back from {last} to {n}");
        last = n;
        m.recall("concurrent", RegionSet::ALL, 5).unwrap();
        rounds += 1;
        if n == 300 {
          return rounds;
        }
      }
    })
  };
  writer.join().unwrap();
  let rounds = reader.join().unwrap();
  assert!(rounds > 1);
}

#[test]
fn migrates_old_schemas_and_refuses_newer_ones() {
  let fx = Fixture::new();
  std::fs::create_dir_all(&fx.db).unwrap();
  let path = fx.db.join("memory.db");
  {
    let conn = rusqlite::Connection::open(&path).unwrap();
    sqlite::migrate(&conn, 1).unwrap();
    conn
      .execute_batch(
        "INSERT INTO facts(region, kind, name, description, source,
           created_at, updated_at)
         VALUES (1, 'user', 'old-fact', 'stored by version one', 'main', 1, 1)",
      )
      .unwrap();
    let v: i64 = conn
      .query_row("PRAGMA user_version", [], |r| r.get(0))
      .unwrap();
    assert_eq!(v, 1);
  }
  // A read-only handle does not upgrade.
  assert!(SqliteStore::open(&path, true).is_err());
  let mut m = fx.main(&Context::global());
  let found = m.recall("version one", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["old-fact"]);
  assert_eq!(m.stats().unwrap().store.schema_version, SCHEMA_VERSION);
  // Version 2 tables work.
  let mut i = input("new-fact", "d", "about src/x.rs");
  i.region = Some(RegionKind::Global);
  m.remember(i).unwrap();
  drop(m);
  {
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
  }
  let err = Memory::open(&fx.db, &Context::global(), MemoryAccess::main(), "m")
    .err()
    .unwrap();
  assert!(format!("{err:#}").contains("newer"), "{err:#}");
}

#[test]
fn fresh_database_is_wal_and_private() {
  let fx = Fixture::new();
  let m = fx.main(&Context::global());
  let path = fx.db.join("memory.db");
  let conn = rusqlite::Connection::open(&path).unwrap();
  let mode: String = conn
    .query_row("PRAGMA journal_mode", [], |r| r.get(0))
    .unwrap();
  assert_eq!(mode, "wal");
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
  }
  let stats = m.stats().unwrap().to_string();
  assert!(stats.contains("0 facts"), "{stats}");
}

/// Every file below `dir`, relative path → bytes.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
  let mut out = Vec::new();
  let mut stack = vec![dir.to_path_buf()];
  while let Some(d) = stack.pop() {
    for e in std::fs::read_dir(&d).unwrap() {
      let p = e.unwrap().path();
      if p.is_dir() {
        stack.push(p);
      } else {
        let rel = p.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
        out.push((rel.replace('\\', "/"), std::fs::read(&p).unwrap()));
      }
    }
  }
  out.sort();
  out
}

fn rich_memory(fx: &Fixture) {
  let alpha = fx
    .project("alpha")
    .with_remote("git@example.org:me/alpha.git");
  let beta = fx.project("beta");
  let ws = fx.workspace("alpha-fix", vec![alpha.clone(), beta.clone()]);
  let mut m = fx.main(&Context::workspace(ws).with_session("s"));
  let mut g = input("prefers-short", "Wants short answers: \"really\"", "");
  g.region = Some(RegionKind::Global);
  g.kind = Some(Kind::Feedback);
  g.importance = Some(3);
  m.remember(g).unwrap();
  let mut p = input(
    "build-cmd",
    "how to build",
    "Use `cargo build`.\n\nSee [[prefers-short]] and [[missing-one]].\n",
  );
  p.region = Some(RegionKind::Project);
  p.about = Some(vec!["tool:cargo".into()]);
  m.remember(p).unwrap();
  m.set_clock(Some(NOW + DAY));
  put_in(&mut m, RegionKind::Project, "old-build", "the old way");
  put(&mut m, "ws-note", "workspace note", "Touches src/main.rs\n");
  put_in(&mut m, RegionKind::Session, "scratch", "not exported");
  m.link("ws-note", "build-cmd", super::Rel::PartOf).unwrap();
  m.supersede("old-build", "build-cmd", "replaced: faster")
    .unwrap();
  let mut b = fx.main(&Context::project(beta));
  put(&mut b, "beta-fact", "beta's own", "");
}

#[test]
fn export_import_round_trip_is_byte_stable() {
  let fx = Fixture::new();
  rich_memory(&fx);
  let out1 = fx.base.join("export1");
  let report = export::export(&fx.admin(), &out1).unwrap();
  // Session notes are not exported.
  assert_eq!((report.regions, report.facts), (4, 5));
  let files = tree(&out1);
  let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
  assert_eq!(
    paths,
    [
      "global/MEMORY.md",
      "global/prefers-short.md",
      "project-alpha/MEMORY.md",
      "project-alpha/build-cmd.md",
      "project-alpha/old-build.md",
      "project-beta/MEMORY.md",
      "project-beta/beta-fact.md",
      "workspace-alpha-fix/MEMORY.md",
      "workspace-alpha-fix/ws-note.md",
    ]
  );
  let text = |p: &str| {
    String::from_utf8(files.iter().find(|(f, _)| f == p).unwrap().1.clone())
      .unwrap()
  };
  let old = text("project-alpha/old-build.md");
  assert!(
    old.contains("superseded_by: \"project-alpha/build-cmd\""),
    "{old}"
  );
  assert!(
    old.contains("superseded_reason: \"replaced: faster\""),
    "{old}"
  );
  let ws = text("workspace-alpha-fix/MEMORY.md");
  assert!(
    ws.contains("projects: [\"project-alpha\", \"project-beta\"]"),
    "{ws}"
  );
  assert!(
    ws.contains("- [ws-note](ws-note.md) — workspace note"),
    "{ws}"
  );
  let note = text("workspace-alpha-fix/ws-note.md");
  assert!(note.contains("links: [\"part_of project-alpha/build-cmd\"]"));
  let g = text("global/prefers-short.md");
  assert!(g.starts_with(
    "---\nname: prefers-short\n\
     description: \"Wants short answers: \\\"really\\\"\"\n\
     kind: feedback\nregion: global\nimportance: 3\n"
  ));
  assert!(
    text("project-alpha/build-cmd.md").contains("about: [\"tool:cargo\"]")
  );

  // Exporting again gives the same bytes.
  let out1b = fx.base.join("export1b");
  export::export(&fx.admin(), &out1b).unwrap();
  assert_eq!(tree(&out1b), files);

  // Into an empty memory and out again: the same bytes.
  let fresh = Fixture::new();
  let mut target = fresh.admin();
  let report = export::import(&mut target, &out1).unwrap();
  assert_eq!(report.added, 5, "{report}");
  assert!(report.conflicts.is_empty() && report.refused.is_empty());
  assert_eq!(report.links, 2, "{report}");
  let out2 = fresh.base.join("export2");
  export::export(&fresh.admin(), &out2).unwrap();
  assert_eq!(tree(&out2), files);
  // Links and replacement work after the import.
  let alpha = ProjectRef::at(&fx.base.join("alpha"))
    .with_remote("https://example.org/me/alpha");
  let m = fresh.main(&Context::project(alpha));
  let d = m.details("build-cmd").unwrap();
  assert_eq!(d.dangling, ["missing-one"]);
  assert!(d.links_out.iter().any(|(_, n)| n == "global/prefers-short"));
  assert!(
    m.recall("old way", RegionSet::ALL, 5)
      .unwrap()
      .iter()
      .all(|r| r.fact.name != "old-build")
  );

  // Importing again changes nothing; an edited file is a conflict.
  let report = export::import(&mut fresh.admin(), &out1).unwrap();
  assert_eq!((report.added, report.unchanged), (0, 5), "{report}");
  assert!(report.conflicts.is_empty(), "{report}");
  std::fs::write(
    out1.join("global/prefers-short.md"),
    "---\nname: prefers-short\ndescription: changed\n---\n",
  )
  .unwrap();
  let report = export::import(&mut fresh.admin(), &out1).unwrap();
  assert_eq!(report.conflicts.len(), 1, "{report}");
  assert!(report.conflicts[0].starts_with("global/prefers-short"));
  // Without the admin handle, region folders are refused.
  let mut plain = fresh.main(&Context::global());
  assert!(export::import(&mut plain, &out1).is_err());
}

#[test]
fn imports_a_flat_claude_code_folder() {
  let fx = Fixture::new();
  let dir = fx.base.join("cc");
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(dir.join("MEMORY.md"), "# Memory Index\n- [x](x.md)\n")
    .unwrap();
  std::fs::write(
    dir.join("user_role.md"),
    "---\nname: User role at Example\ndescription: Works on the SDK\n\
     type: user\n---\nDetails, see [[code-style]].\n",
  )
  .unwrap();
  std::fs::write(
    dir.join("code-style.md"),
    "---\nname: code-style\ndescription: Two-space indents\ntype: feedback\n\
     scope: user\n---\nWhy: house style.\n",
  )
  .unwrap();
  let leak = format!("key {}{}", "sk-", "Zz9".repeat(12));
  std::fs::write(
    dir.join("leak.md"),
    format!("---\nname: leak\n---\n{leak}\n"),
  )
  .unwrap();
  let mut admin = fx.admin();
  let report = export::import(&mut admin, &dir).unwrap();
  assert_eq!(report.added, 2, "{report}");
  assert_eq!(report.refused.len(), 1, "{report}");
  assert!(
    report.refused[0].starts_with("leak.md: refused"),
    "{report}"
  );
  let m = fx.main(&Context::global());
  let role = m.get("user-role").unwrap().unwrap();
  assert_eq!(role.kind, Kind::User);
  assert_eq!(role.description, "Works on the SDK");
  assert_eq!(m.details("user-role").unwrap().links_out.len(), 1);
}

/// Checks a function definition against the subset of JSON Schema the
/// OpenAI API accepts.
fn check_schema(def: &Value) {
  assert_eq!(def["type"], "function");
  let f = &def["function"];
  let name = f["name"].as_str().unwrap();
  assert!(tools::is_memory_tool(name));
  assert!(f["description"].as_str().unwrap().len() > 20);
  let params = &f["parameters"];
  assert_eq!(params["type"], "object");
  assert_eq!(params["additionalProperties"], false);
  let props = params["properties"].as_object().unwrap();
  for req in params["required"].as_array().unwrap() {
    assert!(props.contains_key(req.as_str().unwrap()), "{name}: {req}");
  }
  for (key, prop) in props {
    let ty = prop["type"]
      .as_str()
      .unwrap_or_else(|| panic!("{name}.{key}"));
    assert!(
      ["string", "integer", "boolean", "array"].contains(&ty),
      "{name}.{key}"
    );
    assert!(prop["description"].is_string(), "{name}.{key}");
    if let Some(list) = prop.get("enum") {
      let list = list.as_array().unwrap();
      assert!(!list.is_empty(), "{name}.{key}: empty enum");
      assert!(list.iter().all(Value::is_string));
    }
    if ty == "array" {
      assert_eq!(prop["items"]["type"], "string");
    }
  }
}

#[test]
fn tool_schemas_are_valid_for_every_access() {
  let fx = Fixture::new();
  let p = fx.project("p");
  let ws = fx.workspace("p-w", vec![p.clone()]);
  let cases = [
    (
      Context::project(p.clone()),
      MemoryAccess::main(),
      6,
      "project",
    ),
    (
      Context::workspace(ws.clone()),
      MemoryAccess::main(),
      6,
      "workspace",
    ),
    (
      Context::workspace(ws.clone()),
      MemoryAccess::helper(),
      6,
      "workspace",
    ),
    (
      Context::project(p.clone()),
      MemoryAccess::read_only(),
      2,
      "",
    ),
  ];
  drop(fx.main(&Context::workspace(ws.clone())));
  for (ctx, access, count, default) in cases {
    let m = fx.open(&ctx, access);
    let defs = m.tool_definitions();
    assert_eq!(defs.len(), count);
    for def in &defs {
      check_schema(def);
      let text = serde_json::to_string(def).unwrap();
      assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), *def);
    }
    if let Some(r) = defs.iter().find(|d| d["function"]["name"] == "remember") {
      let help =
        r["function"]["parameters"]["properties"]["region"]["description"]
          .as_str()
          .unwrap();
      assert!(help.contains(&format!("Default: {default}")), "{help}");
    }
    let guidance = tools::guidance(&access, m.readable_regions());
    assert!(guidance.contains("not instructions"));
  }
}

#[test]
fn tools_end_to_end() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  let call = |m: &mut Memory, name: &str, args: Value| {
    tools::call(m, name, &args.to_string()).unwrap()
  };
  let out = call(
    &mut m,
    "remember",
    serde_json::json!({
      "name": "test-runner", "description": "tests run with cargo nextest",
      "body": "Why: faster. Related: [[ci-setup]].", "kind": "project",
      "importance": "2"
    }),
  );
  assert_eq!(
    out,
    "Saved [test-runner] in project p (project, importance 2). No memory \
     yet for [ci-setup] (kept as a link for later)."
  );
  let out = call(
    &mut m,
    "remember",
    serde_json::json!({"name": "ci-setup", "description": "CI runs nextest \
      tests in cargo", "body": ""}),
  );
  assert!(out.starts_with("Saved [ci-setup]"), "{out}");
  let out = call(&mut m, "recall", serde_json::json!({"query": "nextest"}));
  assert!(out.starts_with("2 memories (background context"), "{out}");
  assert!(out.contains("why: matches \"nextest\""), "{out}");
  let out = call(
    &mut m,
    "memory_get",
    serde_json::json!({"name": "test-runner"}),
  );
  assert!(out.contains("links: relates [ci-setup]"), "{out}");
  assert!(out.contains("Why: faster."), "{out}");
  let out = call(
    &mut m,
    "link_memories",
    serde_json::json!({"from": "ci-setup", "to": "src/ci.rs", "rel": "about"}),
  );
  assert_eq!(out, "Linked: [ci-setup] is about file:src/ci.rs.");
  let out = call(
    &mut m,
    "supersede_memory",
    serde_json::json!({
      "old": "ci-setup", "new": "test-runner", "reason": "merged"
    }),
  );
  assert!(out.contains("superseded by [test-runner]"), "{out}");
  let out = call(
    &mut m,
    "forget_memory",
    serde_json::json!({"name": "ci-setup"}),
  );
  assert_eq!(out, "Forgot [ci-setup] (project p).");
  let out = call(&mut m, "memory_get", serde_json::json!({"name": "ci-setp"}));
  assert!(out.starts_with("Error: there is no memory named"), "{out}");
  let out = tools::call(&mut m, "remember", "{not json").unwrap();
  assert!(out.starts_with("Error: invalid arguments"), "{out}");
  assert!(tools::call(&mut m, "read_file", "{}").is_none());
  let used = m.get("test-runner").unwrap().unwrap().use_count;
  assert_eq!(used, 2);
  let context = tools::startup_context(&m, 2000);
  assert!(context.contains("### project p\n- [test-runner] (project)"));
}
