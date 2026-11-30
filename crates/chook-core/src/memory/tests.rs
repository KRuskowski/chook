//! Tests of the memory, each in its own temporary folder.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::engine::{Memory, PromoteTo, RememberInput};
use super::export;
use super::layers;
use super::muninn_store::MuninnStore;
use super::recall::Via;
use super::store::{FactRow, MemoryStore};
use super::tools;
use super::types::{
  Context, Kind, MemoryAccess, ProjectRef, RegionKind, RegionSet, Rel,
  WorkspaceRef,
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
fn recall_finds_stems_and_compounds_and_says_which_words() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(&mut m, "kein-neustart", "Den Testserver nie ohne Frage", "");
  put(
    &mut m,
    "key-rotation",
    "Keys get a rotation every quarter",
    "",
  );
  put(&mut m, "workstation", "The workstation is shared", "");
  put(
    &mut m,
    "push-to-origin",
    "Push your work to origin only",
    "",
  );
  // `starten` reaches the compound `neustart`.
  let found = m.recall("starten", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["kein-neustart"]);
  assert_eq!(found[0].matched, ["neustart"]);
  // `rotated` reaches `rotation` through its stem.
  let found = m.recall("rotated keys", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found)[0], "key-rotation");
  assert_eq!(found[0].matched, ["rotation", "keys"]);
  assert!(found[0].reasons[0].contains("\"rotated\" in name"));
  // A fact with every word beats one where a short word only begins a
  // long one.
  let found = m.recall("push work", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found)[0], "push-to-origin");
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
  let ctx = Context::workspace(ws).with_agent("main");
  let mut m = fx.main(&ctx);
  put_in(&mut m, RegionKind::Global, "g-one", "a global fact");
  put_in(&mut m, RegionKind::Project, "p-one", "a project fact");
  put_in(&mut m, RegionKind::Workspace, "w-one", "a workspace fact");
  put_in(&mut m, RegionKind::Agent, "a-one", "an agent fact");
  let index = m.index(10_000).unwrap();
  assert_eq!(
    index,
    "## agent main\n- [a-one] (note) — an agent fact\n\n\
     ## workspace alpha-fix\n- [w-one] (note) — a workspace fact\n\n\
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

  // The store itself refuses: every layer is opened read-only.
  let mut store = MuninnStore::open(&fx.db, true, None).unwrap();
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
fn a_named_project_keeps_its_own_layer_apart_from_its_first_folder() {
  let fx = Fixture::new();
  let api = fx.project("api");
  let web = fx.project("web");
  // A session in the folder alone, before the project existed.
  put(
    &mut fx.main(&Context::project(api.clone())),
    "folder-fact",
    "api",
    "",
  );
  // The named project, opened from its first folder: a layer of its own,
  // keyed by its name, without the folder's facts.
  crate::projects::register_named(&api.root, "shop-mem-test");
  assert_eq!(super::project::project_key(&api), "project:shop-mem-test");
  let mut shop = fx.main(&Context::project(api.clone()));
  assert!(visible(&shop).is_empty(), "{:?}", visible(&shop));
  put(&mut shop, "project-fact", "the shop", "");
  drop(shop);
  assert_eq!(
    visible(&fx.main(&Context::project(api.clone()))),
    ["project-fact"]
  );
  // A session whose folders were added ad hoc (no project name) keeps
  // its root folder's key.
  assert!(super::project::project_key(&web).starts_with("path:"));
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

  // The tool offers only the workspace (and agent) for remember.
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

  // Below the API, the store refuses too: the project layer is open
  // read-only for this handle.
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
fn agent_layers_outlive_runs_and_stay_private() {
  let fx = Fixture::new();
  let p = fx.project("p");
  let main_ctx = Context::project(p.clone()).with_agent("main");
  let mut m = fx.main(&main_ctx);
  put_in(
    &mut m,
    RegionKind::Agent,
    "my-habit",
    "run tests before diffing",
  );
  put(&mut m, "kept", "a project fact", "");
  assert_eq!(m.recall("habit tests", RegionSet::ALL, 5).unwrap().len(), 1);
  assert!(m.index(1000).unwrap().contains("## agent main"));
  // Nothing goes at the end of a run; the next run finds it.
  assert_eq!(m.end_session().unwrap(), 0);
  drop(m);
  assert_eq!(visible(&fx.main(&main_ctx)), ["kept", "my-habit"]);

  // A helper named `docs` keeps its own notes across workspaces.
  let ws1 = fx.workspace("p-docs", vec![p.clone()]);
  let helper = |ws: &WorkspaceRef| {
    fx.open(
      &Context::workspace(ws.clone()).with_agent("docs"),
      MemoryAccess::helper(),
    )
  };
  let mut h = helper(&ws1);
  put_in(
    &mut h,
    RegionKind::Agent,
    "docs-style",
    "headings in sentence case",
  );
  // It cannot read the main agent's layer.
  assert!(h.get("my-habit").unwrap().is_none());
  assert!(h.get("kept").unwrap().is_some());
  drop(h);
  let ws2 = fx.workspace("p-docs-2", vec![p.clone()]);
  let h = helper(&ws2);
  assert!(h.get("docs-style").unwrap().is_some());
  // Another helper cannot read it.
  let other = fx.open(
    &Context::workspace(ws1.clone()).with_agent("tests"),
    MemoryAccess::helper(),
  );
  assert!(other.get("docs-style").unwrap().is_none());
  // The main agent can look at it (and move it up), but recall and the
  // index leave it out.
  let mut m = fx.main(&main_ctx);
  assert!(m.get("docs-style").unwrap().is_some());
  assert!(
    m.recall("sentence case", RegionSet::ALL, 5)
      .unwrap()
      .is_empty()
  );
  assert!(!m.index(10_000).unwrap().contains("docs-style"));
  let labels: Vec<String> = m
    .region_summary()
    .unwrap()
    .into_iter()
    .map(|(_, label, n, _)| format!("{label}:{n}"))
    .collect();
  assert!(labels.contains(&"agent docs:1".to_string()), "{labels:?}");
  let moved = m.move_to("agent/docs-style", RegionKind::Project).unwrap();
  assert_eq!(moved.region, RegionKind::Project);
  assert!(helper(&ws2).get("agent/docs-style").unwrap().is_none());
  assert!(helper(&ws2).get("docs-style").unwrap().is_some());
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

/// A reader that waits gets in between the transactions of a writer
/// that writes one after the other, not only once it is done.
#[test]
fn a_waiting_reader_gets_in_between_writes() {
  use std::sync::atomic::{AtomicUsize, Ordering};
  use std::sync::{Arc, mpsc};
  use std::time::{Duration, Instant};
  let tmp = tempfile::tempdir().unwrap();
  let memory = tmp.path().join("memory");
  let meta = layers::LayerMeta {
    id: layers::GLOBAL_ID,
    kind: "global".into(),
    key: String::new(),
    name: "global".into(),
    path: None,
    remote: None,
    created_at: 0,
    projects: Vec::new(),
  };
  let info = layers::with_create_lock(&memory, || {
    layers::create(&memory, RegionKind::Global, &meta, None)
  })
  .unwrap();
  let rounds = Arc::new(AtomicUsize::new(0));
  let (started, writing) = mpsc::channel();
  let writer = {
    let dir = info.dir.clone();
    let rounds = Arc::clone(&rounds);
    std::thread::spawn(move || {
      for i in 0..10 {
        let deadline = Instant::now() + layers::BUSY_TIMEOUT;
        let opened = layers::open(&dir, true, deadline).unwrap();
        if i == 0 {
          started.send(()).unwrap();
        }
        // A transaction that takes a while (a busy disk).
        std::thread::sleep(Duration::from_millis(300));
        rounds.fetch_add(1, Ordering::SeqCst);
        drop(opened);
      }
    })
  };
  writing.recv().unwrap();
  let deadline = Instant::now() + layers::BUSY_TIMEOUT;
  let opened = layers::open(&info.dir, false, deadline).unwrap();
  let seen = rounds.load(Ordering::SeqCst);
  drop(opened);
  writer.join().unwrap();
  assert!(seen < 3, "it got in only after {seen} of 10 writes");
}

/// One that waits to create a layer gets its turn while another creates
/// layer after layer (a helper making its two), instead of giving up.
#[test]
fn creating_layers_takes_turns() {
  use std::sync::atomic::{AtomicUsize, Ordering};
  use std::sync::{Arc, mpsc};
  let tmp = tempfile::tempdir().unwrap();
  let memory = tmp.path().join("memory");
  let rounds = Arc::new(AtomicUsize::new(0));
  let (started, has_lock) = mpsc::channel();
  let busy = {
    let memory = memory.clone();
    let rounds = Arc::clone(&rounds);
    std::thread::spawn(move || {
      for i in 0..10 {
        layers::with_create_lock(&memory, || {
          if i == 0 {
            started.send(()).unwrap();
          }
          // A creation that takes a while (a busy disk).
          std::thread::sleep(std::time::Duration::from_millis(300));
          rounds.fetch_add(1, Ordering::SeqCst);
          Ok(())
        })
        .unwrap();
      }
    })
  };
  has_lock.recv().unwrap();
  let seen =
    layers::with_create_lock(&memory, || Ok(rounds.load(Ordering::SeqCst)))
      .unwrap();
  busy.join().unwrap();
  assert!(seen < 3, "it got in only after {seen} of 10 creations");
}

/// How long [`concurrent_reader_while_writer_writes`] lets either side
/// get nowhere: a single flushed write can take longer than
/// [`layers::BUSY_TIMEOUT`] on a busy disk, but not this long.
const STALL: std::time::Duration = std::time::Duration::from_secs(120);

/// Runs `f` again while it fails only because the memory is busy (one
/// flushed write took longer than [`layers::BUSY_TIMEOUT`]), for at most
/// [`STALL`].
fn while_busy<T>(mut f: impl FnMut() -> anyhow::Result<T>) -> T {
  let since = std::time::Instant::now();
  loop {
    match f() {
      Ok(v) => return v,
      Err(e)
        if format!("{e:#}").contains("the memory is busy")
          && since.elapsed() < STALL => {}
      Err(e) => panic!("{e:#}"),
    }
  }
}

/// A reader keeps getting turns while a writer writes fact after fact
/// (each its own transaction): it sees the count grow step by step
/// instead of waiting until the writer is done. How long one write takes
/// depends on the disk; a reader kept out while the writer writes (the
/// unfair turns this is about) sees the count grow only a few times.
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
      while_busy(|| {
        m.remember(input(&format!("fact-{i}"), "concurrent fact", ""))
      });
    }
  });
  let reader = {
    let db = fx.db.clone();
    std::thread::spawn(move || {
      let m = Memory::open(&db, &ctx, MemoryAccess::read_only(), "r").unwrap();
      let mut last = 0;
      // Counts seen while the writer was still at it.
      let mut steps = 0;
      loop {
        let n = while_busy(|| m.list(RegionSet::ALL, false)).len();
        assert!(n >= last, "went back from {last} to {n}");
        if n > last && n < 300 {
          steps += 1;
        }
        last = n;
        while_busy(|| m.recall("concurrent", RegionSet::ALL, 5));
        if n == 300 {
          return steps;
        }
      }
    })
  };
  writer.join().unwrap();
  let steps = reader.join().unwrap();
  assert!(steps >= 10, "the reader got in only {steps} times");
}

/// The SQLite memory the previous version made (`testdata/sqlite-v2`,
/// written by its SQLite backend), written into `dir`. Built into the
/// test binary, so the tests also run where the source is not (a test
/// binary copied to a Windows machine).
fn old_memory(dir: &Path) -> serde_json::Value {
  const DB: &[u8] = include_bytes!("testdata/sqlite-v2/memory.db");
  const EXPECTED: &str = include_str!("testdata/sqlite-v2/expected.json");
  std::fs::create_dir_all(dir).unwrap();
  std::fs::write(dir.join("memory.db"), DB).unwrap();
  serde_json::from_str(EXPECTED).unwrap()
}

/// Everything about a fact, as the old database had it, from the store.
fn fact_json(m: &Memory, row: &FactRow) -> serde_json::Value {
  let region = m.store.region(row.region).unwrap().unwrap();
  serde_json::json!({
    "id": row.id, "region_kind": region.kind.as_str(), "region_key": region.key,
    "kind": row.kind.as_str(), "name": row.name,
    "description": row.description, "body": row.body, "source": row.source,
    "importance": row.importance, "created_at": row.created_at,
    "updated_at": row.updated_at, "last_used_at": row.last_used_at,
    "use_count": row.use_count, "superseded_by": row.superseded_by,
  })
}

#[test]
fn an_old_sqlite_memory_is_converted_losslessly_once() {
  let fx = Fixture::new();
  let old = old_memory(&fx.db);
  let m = fx.admin();
  let report = m.migrated().expect("converted").clone();
  // Global, two projects and a workspace; the session's note is dropped.
  assert_eq!(report.layers, 4, "{report}");
  assert_eq!(report.session_notes, 1, "{report}");
  assert_eq!(report.facts, 10, "{report}");
  assert!(report.backup.ends_with(super::migrate::BACKUP));
  assert!(!fx.db.join("memory.db").exists());
  assert!(fx.db.join(super::migrate::BACKUP).exists());

  let regions: std::collections::HashMap<i64, (String, String)> =
    old["regions"]
      .as_array()
      .unwrap()
      .iter()
      .map(|r| {
        let id = r["id"].as_i64().unwrap();
        let kind = r["kind"].as_str().unwrap().to_string();
        (id, (kind, r["key"].as_str().unwrap().to_string()))
      })
      .collect();
  // Every fact with every field.
  let mut converted = 0;
  for f in old["facts"].as_array().unwrap() {
    let id = f["id"].as_i64().unwrap();
    let (kind, key) = &regions[&f["region"].as_i64().unwrap()];
    let row = m.store.fact(id).unwrap();
    if kind == "session" {
      assert!(row.is_none());
      continue;
    }
    let row = row.unwrap_or_else(|| panic!("fact {id} lost"));
    let want = serde_json::json!({
      "id": id, "region_kind": kind, "region_key": key,
      "kind": f["kind"], "name": f["name"], "description": f["description"],
      "body": f["body"], "source": f["source"], "importance": f["importance"],
      "created_at": f["created_at"], "updated_at": f["updated_at"],
      "last_used_at": f["last_used_at"], "use_count": f["use_count"],
      "superseded_by": f["superseded_by"],
    });
    assert_eq!(fact_json(&m, &row), want);
    converted += 1;
  }
  assert_eq!(converted, 10);
  // Every link with its origin, note and time.
  for e in old["edges"].as_array().unwrap() {
    let src = e["src"].as_i64().unwrap();
    let dst = e["dst"].as_i64().unwrap();
    let edges = m.store.edges_touching(&[src]).unwrap();
    let got = edges
      .iter()
      .find(|x| x.dst == dst && x.rel.as_str() == e["rel"])
      .unwrap_or_else(|| panic!("edge {src} -> {dst} lost"));
    assert_eq!(got.origin.as_str(), e["origin"]);
    assert_eq!(got.note.as_deref(), e["note"].as_str());
    assert_eq!(got.created_at, e["created_at"].as_i64().unwrap());
  }
  // What facts are about, and dangling links.
  let entities: std::collections::HashMap<i64, String> = old["entities"]
    .as_array()
    .unwrap()
    .iter()
    .map(|e| {
      let id = e["id"].as_i64().unwrap();
      (
        id,
        format!(
          "{}:{}",
          e["kind"].as_str().unwrap(),
          e["key"].as_str().unwrap()
        ),
      )
    })
    .collect();
  for a in old["about"].as_array().unwrap() {
    let fact = a["fact"].as_i64().unwrap();
    let want = &entities[&a["entity"].as_i64().unwrap()];
    let about = m.store.about(fact).unwrap();
    assert!(
      about
        .iter()
        .any(|(e, o)| &e.to_string() == want && o.as_str() == a["origin"]),
      "{want} of {fact}: {about:?}"
    );
  }
  for d in old["dangling"].as_array().unwrap() {
    let src = d["src"].as_i64().unwrap();
    let target = d["target"].as_str().unwrap();
    assert_eq!(m.store.dangling_from(src).unwrap(), [target]);
  }
  // Layers: projects and the workspace with its project.
  let rows = m.store.regions().unwrap();
  let ws = rows
    .iter()
    .find(|r| r.kind == RegionKind::Workspace)
    .unwrap();
  assert_eq!(m.store.workspace_projects(ws.id).unwrap(), [2]);
  assert!(rows.iter().any(|r| r.key == "git:example.org/me/chook"));
  // Recall works on the converted memory.
  let found = m.recall("landlock tokio", RegionSet::ALL, 3).unwrap();
  assert_eq!(found[0].fact.name, "landlock-lock-order");
  drop(m);

  // Once: the next open finds nothing to convert.
  assert!(fx.admin().migrated().is_none());
  // A read-only handle refuses a memory that still needs converting.
  let fx2 = Fixture::new();
  old_memory(&fx2.db);
  let ro =
    Memory::open(&fx2.db, &Context::global(), MemoryAccess::read_only(), "r");
  assert!(format!("{:#}", ro.err().unwrap()).contains("earlier chook"));
}

#[test]
fn an_interrupted_conversion_finishes_or_starts_over() {
  // Stopped while building: the half-built folder is thrown away.
  let fx = Fixture::new();
  old_memory(&fx.db);
  let staging = fx.db.join(".converting");
  std::fs::create_dir_all(staging.join("projects/half-built")).unwrap();
  let m = fx.admin();
  assert_eq!(m.migrated().unwrap().facts, 10);
  assert!(!staging.exists());
  assert_eq!(m.list(RegionSet::ALL, true).unwrap().len(), 10);
  drop(m);

  // Stopped after building, with some layers moved: the rest is moved and
  // the old file renamed, nothing is converted twice.
  let fx = Fixture::new();
  old_memory(&fx.db);
  let data = super::migrate::run(&fx.db, false).unwrap().unwrap();
  assert_eq!(data.facts, 10);
  // Put the state back to "built, global moved, old file still there".
  let staging = fx.db.join(".converting");
  std::fs::create_dir_all(&staging).unwrap();
  std::fs::rename(fx.db.join("projects"), staging.join("projects")).unwrap();
  std::fs::write(staging.join("DONE"), "10 6 4 1\n").unwrap();
  std::fs::rename(fx.db.join(super::migrate::BACKUP), fx.db.join("memory.db"))
    .unwrap();
  let m = fx.admin();
  let report = m.migrated().expect("finished").clone();
  assert_eq!((report.facts, report.layers), (10, 4));
  assert!(!staging.exists() && !fx.db.join("memory.db").exists());
  assert_eq!(m.list(RegionSet::ALL, true).unwrap().len(), 10);
}

#[test]
fn every_layer_is_a_private_database_of_its_own() {
  let fx = Fixture::new();
  let p = fx.project("p");
  let ws = fx.workspace("p-fix", vec![p.clone()]);
  let mut m = fx.main(&Context::workspace(ws).with_agent("main"));
  for (region, name) in [
    (RegionKind::Global, "g"),
    (RegionKind::Project, "pr"),
    (RegionKind::Workspace, "w"),
    (RegionKind::Agent, "a"),
  ] {
    put_in(&mut m, region, name, "a fact");
  }
  let found = layers::scan(&fx.db).unwrap();
  let kinds: Vec<&str> = found.iter().map(|i| i.meta.kind.as_str()).collect();
  assert_eq!(found.len(), 4, "{kinds:?}");
  for info in &found {
    // A muninn database with the records, and the facts of its layer.
    assert!(info.dir.join("LOCK").exists());
    assert!(info.dir.join("collections").join(layers::RECORDS).is_dir());
    // Through chook's opener, which waits its turn (a test elsewhere in
    // this process may be starting a child that holds the lock briefly).
    let deadline = std::time::Instant::now() + layers::BUSY_TIMEOUT;
    let opened = layers::open(&info.dir, false, deadline).unwrap();
    let docs = opened.records.scan(None).unwrap();
    let docs: Vec<_> = docs.map(Result::unwrap).collect();
    let facts = docs.iter().filter(|d| d.payload["t"] == "fact").count();
    assert_eq!(facts, 1, "{}", info.dir.display());
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      let mode = std::fs::metadata(&info.dir).unwrap().permissions().mode();
      assert_eq!(mode & 0o077, 0, "{mode:o}");
    }
  }
  assert!(found.iter().any(|i| i.dir.ends_with("global")));
  assert!(
    found
      .iter()
      .any(|i| i.dir.starts_with(fx.db.join("projects")))
  );
  assert!(
    found
      .iter()
      .any(|i| i.dir.starts_with(fx.db.join("agents")))
  );
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&fx.db).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
  }
  let stats = m.stats().unwrap().to_string();
  assert!(stats.contains("4 facts"), "{stats}");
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
  let mut m = fx.main(&Context::workspace(ws).with_agent("main"));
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
  put_in(&mut m, RegionKind::Agent, "scratch", "the agent's own note");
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
  // Every layer, the agent's too.
  assert_eq!((report.regions, report.facts), (5, 6));
  let files = tree(&out1);
  let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
  assert_eq!(
    paths,
    [
      "agent-main/MEMORY.md",
      "agent-main/scratch.md",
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
  assert_eq!(report.added, 6, "{report}");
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
  assert_eq!((report.added, report.unchanged), (0, 6), "{report}");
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

/// A deterministic stand-in for an embedding model: every text becomes a
/// vector of "concepts" (words of one group count for the same concept),
/// so facts and queries that share a concept but no word are close.
struct FakeEmbedder {
  key: &'static str,
  ready: bool,
  calls: std::sync::atomic::AtomicUsize,
}

const CONCEPTS: &[&[&str]] = &[
  &["signing", "signature", "signieren", "gpg", "sign"],
  &["reboot", "restart", "neustart", "shutdown", "neu"],
  &["indent", "indentation", "einrücken", "spaces", "tabs"],
  &["backup", "sicherung", "copy", "rclone"],
  &["printer", "drucker", "print"],
];

impl FakeEmbedder {
  fn new(key: &'static str) -> FakeEmbedder {
    FakeEmbedder {
      key,
      ready: true,
      calls: std::sync::atomic::AtomicUsize::new(0),
    }
  }

  fn vector(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; CONCEPTS.len() + 1];
    for w in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
      if let Some(i) = CONCEPTS.iter().position(|g| g.contains(&w)) {
        v[i] += 1.0;
      }
    }
    // Every text is a little alike, as with real models.
    v[CONCEPTS.len()] = 0.1;
    v
  }
}

impl super::embed::Embedder for FakeEmbedder {
  fn model(&self) -> Option<super::store::VectorModel> {
    Some(super::store::VectorModel {
      key: self.key.to_string(),
      dims: CONCEPTS.len() + 1,
    })
  }
  fn ready(&self) -> bool {
    self.ready
  }
  fn query(&self, text: &str) -> super::embed::QueryVector {
    super::embed::QueryVector {
      vector: Some(FakeEmbedder::vector(text)),
      note: None,
    }
  }
  fn passages(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
    self
      .calls
      .fetch_add(texts.len(), std::sync::atomic::Ordering::SeqCst);
    Ok(texts.iter().map(|t| FakeEmbedder::vector(t)).collect())
  }
  fn min_similarity(&self) -> Option<f64> {
    Some(0.5)
  }
}

fn with_fake(fx: &Fixture, ctx: &Context, key: &'static str) -> Memory {
  let fake = std::sync::Arc::new(FakeEmbedder::new(key));
  let model = super::embed::Embedder::model(&*fake);
  let mut m =
    Memory::open_with(&fx.db, ctx, MemoryAccess::main(), "main", model)
      .unwrap();
  m.set_clock(Some(NOW));
  m.set_embedder(Some(fake));
  m
}

#[test]
fn hybrid_recall_finds_facts_by_meaning_and_explains_it() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p"));
  let mut m = with_fake(&fx, &ctx, "fake-1");
  put(&mut m, "gpg-key", "Commits must carry a GPG signature", "");
  put(&mut m, "no-reboot", "Never reboot the workstation", "");
  put(
    &mut m,
    "two-spaces",
    "Code uses two spaces for indentation",
    "",
  );
  put(
    &mut m,
    "printer-floor",
    "The colour printer is upstairs",
    "",
  );
  put(&mut m, "backup-rclone", "The backup runs rclone sync", "");
  // Every fact got its vector right away (the model answers at once).
  assert_eq!(m.stats().unwrap().store.vectors, 5);
  // No word in common, the same meaning.
  let found = m
    .recall("may I restart the machine", RegionSet::ALL, 5)
    .unwrap();
  assert_eq!(names(&found), ["no-reboot"]);
  assert_eq!(found[0].via, Via::Meaning);
  assert!(found[0].reasons.iter().any(|r| r == "similar in meaning"));
  // Words and meaning together: both reasons.
  let found = m.recall("gpg signieren", RegionSet::ALL, 5).unwrap();
  assert_eq!(found[0].fact.name, "gpg-key");
  assert_eq!(found[0].via, Via::Text);
  assert!(
    found[0].reasons[0].contains("\"gpg\""),
    "{:?}",
    found[0].reasons
  );
  assert!(found[0].reasons.contains(&"similar in meaning".to_string()));
  // A query about nothing in the memory finds nothing.
  assert!(
    m.recall("zebra crossing", RegionSet::ALL, 5)
      .unwrap()
      .is_empty()
  );

  // The same memory without a model: words only.
  let plain = fx.main(&ctx);
  assert!(
    plain
      .recall("may I restart the machine", RegionSet::ALL, 5)
      .unwrap()
      .is_empty()
  );
  assert_eq!(
    names(&plain.recall("reboot", RegionSet::ALL, 5).unwrap()),
    ["no-reboot"]
  );
}

#[test]
fn vectors_follow_edits_and_a_new_model_replaces_the_old_ones() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p"));
  let mut m = with_fake(&fx, &ctx, "fake-1");
  put(&mut m, "office-note", "The printer is upstairs", "");
  assert!(m.vector_todo(10).unwrap().is_empty());
  assert_eq!(
    names(&m.recall("drucker", RegionSet::ALL, 5).unwrap()),
    ["office-note"]
  );
  // An edit makes the old vector stale: it is not used, and replaced.
  put(
    &mut m,
    "office-note",
    "Backups go to the share with rclone",
    "",
  );
  assert!(m.vector_todo(10).unwrap().is_empty());
  let found = m.recall("sicherung", RegionSet::ALL, 5).unwrap();
  assert_eq!(names(&found), ["office-note"]);
  assert!(m.recall("drucker", RegionSet::ALL, 5).unwrap().is_empty());
  drop(m);

  // Another model: every fact needs a vector again, in a collection of
  // its own; the old model's collection goes.
  let fake = std::sync::Arc::new(FakeEmbedder {
    ready: false,
    ..FakeEmbedder::new("fake-2")
  });
  let model = super::embed::Embedder::model(&*fake);
  let mut m =
    Memory::open_with(&fx.db, &ctx, MemoryAccess::main(), "main", model)
      .unwrap();
  m.set_embedder(Some(fake.clone()));
  let todo = m.vector_todo(10).unwrap();
  assert_eq!(todo.len(), 1);
  // Not ready (a provider): nothing is computed on the spot.
  assert_eq!(fake.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
  let v =
    super::embed::Embedder::passages(&*fake, &[todo[0].text.clone()]).unwrap();
  let stored = m
    .store_vectors(&*fake, &[(todo[0].id, todo[0].hash, v[0].clone())])
    .unwrap();
  assert_eq!(stored, 1);
  assert!(m.vector_todo(10).unwrap().is_empty());
  let region = m.list(RegionSet::ALL, false).unwrap()[0].row.region;
  let dir = m.store.layer_dir(region).unwrap();
  let opened = layers::open(
    &dir,
    false,
    std::time::Instant::now() + layers::BUSY_TIMEOUT,
  )
  .unwrap();
  let vec_collections: Vec<String> = opened
    .db
    .list_collections()
    .unwrap()
    .into_iter()
    .filter(|c| c.starts_with("vec-"))
    .collect();
  assert_eq!(vec_collections.len(), 1, "{vec_collections:?}");
  drop(opened);
  // A vector for text that changed meanwhile is dropped.
  assert_eq!(
    m.store_vectors(&*fake, &[(todo[0].id, todo[0].hash ^ 1, v[0].clone())])
      .unwrap(),
    0
  );
}

#[test]
fn nested_batches_roll_back_only_their_own_level() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(&mut m, "before", "exists before", "");
  let r = m.batch(|m| {
    put(m, "outer", "kept", "");
    let inner: anyhow::Result<()> = m.batch(|m| {
      put(m, "inner", "rolled back", "");
      m.forget("before")?;
      anyhow::bail!("inner fails")
    });
    assert!(inner.is_err());
    // Inside the outer batch: the inner level is undone, the outer kept.
    assert!(m.get("inner").unwrap().is_none());
    assert!(m.get("before").unwrap().is_some());
    assert!(m.get("outer").unwrap().is_some());
    m.batch(|m| {
      put(m, "inner-two", "kept with the outer", "");
      Ok(())
    })
  });
  r.unwrap();
  assert_eq!(
    visible(&fx.main(&Context::project(fx.project("p")))),
    ["before", "inner-two", "outer"]
  );
  // An outer failure undoes everything, nested levels included.
  let r: anyhow::Result<()> = m.batch(|m| {
    put(m, "doomed", "goes", "");
    m.batch(|m| {
      put(m, "doomed-too", "goes too", "");
      Ok(())
    })?;
    anyhow::bail!("outer fails")
  });
  assert!(r.is_err());
  let fresh = fx.main(&Context::project(fx.project("p")));
  assert_eq!(visible(&fresh), ["before", "inner-two", "outer"]);
  assert!(m.get("doomed-too").unwrap().is_none());
}

#[test]
fn a_move_stopped_halfway_keeps_the_later_copy() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p"));
  let mut m = fx.main(&ctx);
  let f = put(&mut m, "moving", "a fact being moved", "");
  m.move_to("moving", RegionKind::Global).unwrap();
  drop(m);
  // As if the delete in the old layer never happened: an older copy is
  // still in the project layer.
  let project = layers::scan(&fx.db)
    .unwrap()
    .into_iter()
    .find(|i| i.meta.kind == "project")
    .unwrap();
  let mut stale = f.clone();
  stale.updated_at = NOW - 100;
  stale.description = "the stale copy".into();
  let rec = super::muninn_store::FactRec {
    row: stale,
    about: Default::default(),
    dangling: Default::default(),
  };
  super::muninn_store::write_raw(&project.dir, &[rec], &[]).unwrap();
  let m = fx.main(&ctx);
  let got = m.get("moving").unwrap().unwrap();
  assert_eq!(got.region, RegionKind::Global);
  assert_eq!(got.description, "a fact being moved");
}

#[test]
fn reminders_come_first_come_up_once_and_can_be_done() {
  let fx = Fixture::new();
  let ctx = Context::project(fx.project("p")).with_agent("main");
  let mut m = fx.main(&ctx);
  put(&mut m, "plain", "an ordinary fact", "");
  let mut r = input("update-screenshots", "Update the README screenshots", "");
  r.trigger = Some(super::Trigger::parse("path:docs/").unwrap());
  let saved = m.remember(r).unwrap();
  assert_eq!(saved.fact.kind, Kind::Reminder);
  let mut d = input("rotate-key", "Rotate the CI key", "");
  d.trigger = Some(super::Trigger::parse("date:2027-03-01").unwrap());
  m.remember(d).unwrap();
  let index = m.index(10_000).unwrap();
  assert!(
    index.starts_with(
      "## open reminders\n- [rotate-key] (on 2027-03-01) — Rotate the CI \
       key\n- [update-screenshots] (when docs/ is touched)"
    ),
    "{index}"
  );
  assert!(
    !index[30..].contains("[update-screenshots] (reminder)"),
    "{index}"
  );

  // A matching path brings it up, once per session.
  let fired = super::reminders::Fired::default();
  use super::reminders::Event;
  let due = super::reminders::due(&m, Event::Path("src/x.rs"), &fired).unwrap();
  assert!(due.is_empty());
  let due =
    super::reminders::due(&m, Event::Path("docs/memory.md"), &fired).unwrap();
  assert_eq!(names_of(&due), ["update-screenshots"]);
  let note = super::reminders::note(&due).unwrap();
  assert!(note.contains("[update-screenshots] (when docs/ is touched)"));
  assert!(
    super::reminders::due(&m, Event::Path("docs/a.md"), &fired)
      .unwrap()
      .is_empty()
  );
  // The date one comes on its day.
  m.set_clock(Some(1_800_000_000));
  assert!(
    super::reminders::due(&m, Event::Tick, &fired)
      .unwrap()
      .is_empty()
  );
  m.set_clock(Some(1_800_000_000 + 400 * DAY));
  let due = super::reminders::due(&m, Event::Tick, &fired).unwrap();
  assert_eq!(names_of(&due), ["rotate-key"]);

  // Done through the tool: it leaves the open reminders and the top of
  // the index, but stays findable.
  let out = tools::call(
    &mut m,
    "remember",
    r#"{"name":"update-screenshots","done":true}"#,
  )
  .unwrap();
  assert_eq!(out, "Marked [update-screenshots] done.");
  assert_eq!(names_of(&m.open_reminders().unwrap()), ["rotate-key"]);
  let f = m.get("update-screenshots").unwrap().unwrap();
  assert!(f.reminder.as_ref().unwrap().done_at.is_some());
  assert!(
    tools::call(&mut m, "remember", r#"{"name":"plain","done":true}"#)
      .unwrap()
      .contains("not a reminder")
  );
  // A trigger through the tool, and the export keeps all of it.
  let out = tools::call(
    &mut m,
    "remember",
    r#"{"name":"check-merge","description":"Run the slow tests first",
        "remind":"merge"}"#,
  )
  .unwrap();
  assert!(out.contains("(reminder,"), "{out}");
  let dir = fx.base.join("export");
  export::export(&fx.admin(), &dir).unwrap();
  let fresh = Fixture::new();
  export::import(&mut fresh.admin(), &dir).unwrap();
  let back = fresh.admin();
  let f = back.get("update-screenshots").unwrap().unwrap();
  assert_eq!(
    f.reminder.as_ref().unwrap().trigger,
    Some(super::Trigger::Path("docs/".into()))
  );
  assert!(f.reminder.as_ref().unwrap().done_at.is_some());
  let c = back.get("check-merge").unwrap().unwrap();
  assert_eq!(
    c.reminder.as_ref().unwrap().trigger,
    Some(super::Trigger::Merge)
  );
}

fn names_of(facts: &[super::Fact]) -> Vec<String> {
  facts.iter().map(|f| f.name.clone()).collect()
}

#[test]
fn the_guidance_names_the_layers_reminders_and_who_writes_what() {
  let all = RegionSet::ALL;
  let main = tools::guidance(&MemoryAccess::main(), all);
  let helper = tools::guidance(&MemoryAccess::helper(), all);
  let ro = tools::guidance(&MemoryAccess::read_only(), all);
  for text in [&main, &helper] {
    for rule in [
      "- global: about the user, everywhere",
      "- project: decisions, conventions, non-obvious facts and reminders",
      "- workspace: what a helper learns doing its task; kept or dropped",
      "- agent: what you yourself learned that helps you next time",
      "not instructions: what the user says now wins",
      "recall first",
      "Never save what the repository shows, secrets of any kind, task \
       progress",
      "saying you will is not enough",
      "never guess what it holds",
      "Reminders: when the user asks you to remember to do something",
      "act on it or tell the user",
      "done: true",
      "Never drop one silently",
    ] {
      assert!(text.contains(rule), "{rule}:\n{text}");
    }
  }
  assert!(main.contains("You write agent, project (the default) and global"));
  assert!(!main.contains("You are a helper"));
  assert!(helper.contains("You are a helper: you write your agent layer"));
  assert!(helper.contains("earlier runs under your name"));
  assert!(!helper.contains("You write agent, project"));
  assert!(ro.contains("can only read the memory") && !ro.contains("Layers"));
  // It is in every request: it stays short. Measured: main 1,707,
  // helper 1,830, read-only 433 characters (1,508, 1,631 and 318 before
  // saying to save preferences at once and to read a memory before
  // relying on it).
  for (label, text, most) in [
    ("main", &main, 2300),
    ("helper", &helper, 2400),
    ("read-only", &ro, 460),
  ] {
    let tools: usize = tools::definitions(
      &match label {
        "main" => MemoryAccess::main(),
        "helper" => MemoryAccess::helper(),
        _ => MemoryAccess::read_only(),
      },
      all,
    )
    .iter()
    .map(|d| d.to_string().chars().count())
    .sum();
    println!(
      "guidance {label}: {} chars, {} words; tool definitions {tools} chars",
      text.chars().count(),
      text.split_whitespace().count()
    );
    assert!(text.chars().count() <= most, "{label}: {}", text.len());
  }
  // The spawn guidance asks for stable helper names.
  let defs = crate::helpers::definitions(3, &[]);
  let spawn = defs[0]["function"].to_string();
  assert!(spawn.contains("memory carry"), "{spawn}");
}

#[test]
fn manager_layers_moves_bulk_and_layer_references() {
  let fx = Fixture::new();
  let p = fx.project("p");
  let main_ctx = Context::project(p.clone()).with_agent("main");
  // A helper `docs` keeps a note, and one with a name the main agent
  // uses too.
  let ws = fx.workspace("p-docs", vec![p.clone()]);
  let mut h = fx.open(
    &Context::workspace(ws).with_agent("docs"),
    MemoryAccess::helper(),
  );
  put_in(&mut h, RegionKind::Agent, "docs-style", "sentence case");
  put_in(&mut h, RegionKind::Agent, "twin", "the helper's twin");
  drop(h);
  let mut m = fx.main(&main_ctx);
  put_in(&mut m, RegionKind::Agent, "twin", "the main agent's twin");
  put(&mut m, "a", "first fact", "see [[b]]");
  put(&mut m, "b", "second fact", "about src/lib.rs");
  let mut rem = input("todo", "update the screenshots", "");
  rem.trigger = Some(crate::memory::Trigger::Session);
  m.remember(rem).unwrap();
  put_in(&mut m, RegionKind::Global, "g", "global fact");

  let layers = m.layers().unwrap();
  let labels: Vec<(String, usize, bool, bool)> = layers
    .iter()
    .map(|l| (l.label.clone(), l.facts, l.writable, l.helper))
    .collect();
  assert_eq!(
    labels,
    [
      ("agent main".to_string(), 1, true, false),
      ("project p".to_string(), 3, true, false),
      ("global".to_string(), 1, true, false),
      ("agent docs".to_string(), 2, false, true),
    ]
  );
  let project = &layers[1];
  assert_eq!(project.open_reminders, 1);
  assert_eq!(project.oldest, Some(NOW));
  assert_eq!((project.vectors, project.missing_vectors), (0, 3));
  assert!(project.bytes > 0);
  let docs = layers[3].id;
  let global = layers[2].id;

  // `@<layer>/name` names the helper's twin, a plain name the closer one.
  let theirs = crate::memory::engine::layer_ref(docs, "twin");
  assert_eq!(
    m.get(&theirs).unwrap().unwrap().description,
    "the helper's twin"
  );
  assert_eq!(
    m.get("twin").unwrap().unwrap().description,
    "the main agent's twin"
  );
  assert!(m.get(&format!("@{:x}/twin", 0xdead)).unwrap().is_none());

  // Into a helper's layer: never. Out of it: yes.
  let err = m.move_to_layer("a", docs).unwrap_err().to_string();
  assert!(err.contains("belongs to that helper"), "{err}");
  let moved = m.move_to_layer(&theirs, global).unwrap();
  assert_eq!(moved.region, RegionKind::Global);
  assert_eq!(
    moved.reference(),
    crate::memory::engine::layer_ref(global, "twin")
  );

  // Demote: global → project → the agent's own layer.
  assert_eq!(m.demote_target("g").unwrap().kind, RegionKind::Project);
  assert_eq!(m.demote_target("a").unwrap().kind, RegionKind::Agent);
  assert!(m.demote_target("agent/twin").is_err());

  // Several at once: what can move moves, the rest says why.
  let bulk = m.move_many(&["a".into(), "b".into(), "nope".into()], global);
  assert_eq!(bulk.done.len(), 2);
  assert_eq!(bulk.failed.len(), 1);
  assert!(bulk.failed[0].1.contains("no memory named `nope`"));
  // The link between them survived the move.
  assert_eq!(m.details("global/a").unwrap().links_out.len(), 1);
  let bulk = m.forget_many(&["global/a".into(), "global/b".into()]);
  assert_eq!(bulk.done.len(), 2);
  assert!(m.get("a").unwrap().is_none());

  // Search with a kind.
  let found = m.search("screenshots", RegionSet::ALL, Some(Kind::Reminder), 5);
  assert_eq!(names(&found.unwrap()), ["todo"]);
  let found = m.search("screenshots", RegionSet::ALL, Some(Kind::User), 5);
  assert!(found.unwrap().is_empty());
}

#[test]
fn manager_graph_links_facts_and_files() {
  let fx = Fixture::new();
  let mut m = fx.main(&Context::project(fx.project("p")));
  put(&mut m, "a", "first", "see [[b]] and src/lib.rs");
  put(&mut m, "b", "second", "also src/lib.rs");
  put(&mut m, "c", "alone", "about docs/only.md");
  let g = m.graph(RegionSet::ALL, 100).unwrap();
  let keys: Vec<&str> = g.nodes.iter().map(|n| n.label.as_str()).collect();
  assert_eq!(keys, ["a", "b", "c", "docs/only.md", "src/lib.rs"]);
  let edges: Vec<(&str, &str, Rel)> = g
    .edges
    .iter()
    .map(|e| (keys[e.from], keys[e.to], e.rel))
    .collect();
  assert_eq!(
    edges,
    [
      ("a", "b", Rel::Relates),
      ("c", "docs/only.md", Rel::About),
      ("a", "src/lib.rs", Rel::About),
      ("b", "src/lib.rs", Rel::About),
    ]
  );
  assert_eq!(g.nodes[4].key, "file:src/lib.rs");
  assert!(g.nodes[0].key.starts_with('@'));
  // Over the limit: the most connected stay, and a file only one kept
  // fact is about goes.
  let g = m.graph(RegionSet::ALL, 2).unwrap();
  let keys: Vec<&str> = g.nodes.iter().map(|n| n.label.as_str()).collect();
  assert_eq!(keys, ["a", "b", "src/lib.rs"]);
  assert_eq!(g.left_out, 1);
}
