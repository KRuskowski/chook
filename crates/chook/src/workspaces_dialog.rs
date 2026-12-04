//! `/workspaces`: the workspace manager, in the footer's list like
//! `/model`, `/permissions` and `/memory`. Every helper workspace of the
//! project, also from earlier sessions: its state, repositories, branch,
//! commits ahead and behind, changed lines, the room it takes and its age.
//! Enter on one prints it in full and offers what can be done with it:
//! watch, merge, resume, rename, open (a shell there, or its path), drop.
//! The list ends with `prune` when there are merged, unchanged or
//! dropped leftovers, `prune stale` when finished helpers' unmerged work
//! went stale, and `prune all` (everything whose helper is not at work,
//! with a copy of unmerged work kept) when unmerged work is left.
//!
//! The dialog only chooses; what it chose comes back as an [`Action`],
//! which the chat carries out (a merge needs the chat's event loop for
//! its approval, a drop and a prune ask first). Everything goes through
//! the engine's workspace methods, the same ones `chook serve` offers as
//! `workspaces/*`.

use anstyle::{Effects, Style};
use anyhow::Result;
use chook_core::engine::Engine;
use chook_core::helpers::duration;
use chook_core::workspace::human_size;
use chook_protocol::{HelperState, WorkspaceInfo, WorkspaceList};

use crate::chat::stdout_colors;
use crate::memory_dialog::Pick;
use crate::tui::panel::Dot;
use crate::tui::{Item, Picker};
use crate::ui;
use crate::wrap;

const DIM: Style = Style::new().effects(Effects::DIMMED);
const BOLD: Style = Style::new().effects(Effects::BOLD);
const PRUNE: &str = "\u{1}prune";
const PRUNE_STALE: &str = "\u{1}prune-stale";
const PRUNE_ALL: &str = "\u{1}prune-all";

/// What the user chose to do with a workspace (by its workspace name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
  /// Open the helper's view (a live helper of this session).
  Watch(String),
  /// Review its changes and merge them (asks).
  Merge(String),
  /// Delete its folder and memory notes (asks first).
  Drop(String),
  /// A new short name.
  Rename(String, String),
  /// A new turn of the finished helper, with this message.
  Resume(String, String),
  /// The user's shell in its folder.
  Shell(String),
  /// Print its folder.
  Path(String),
  /// Drop the merged ones and forget the dropped ones (asks first).
  Prune,
  /// Drop the stale ones, unmerged work included (asks first).
  PruneStale,
  /// Drop every one whose helper is not at work, keeping a copy of
  /// unmerged work (asks first).
  PruneAll,
}

/// `/workspaces`: the dialog. `pick` is `None` without an input box: the
/// list is printed instead. `shell` says whether a shell may be offered.
pub fn run(
  engine: &Engine,
  pick: Option<&mut Pick>,
  shell: bool,
) -> Option<Action> {
  let list = match engine.list_workspaces() {
    Ok(list) => list,
    Err(e) => {
      warn(&format!("{e:#}"));
      return None;
    }
  };
  if let Some(why) = &list.unavailable {
    note(&format!("helpers are not available: {why}"));
    return None;
  }
  let Some(pick) = pick else {
    print_plain(&list);
    return None;
  };
  if list.workspaces.is_empty() {
    note("no helper workspaces yet");
    return None;
  }
  let mut list = list;
  loop {
    let chosen = match choose(&list, pick) {
      Ok(Some(id)) => id,
      Ok(None) => return None,
      Err(e) => {
        warn(&format!("{e:#}"));
        return None;
      }
    };
    if chosen == PRUNE {
      return Some(Action::Prune);
    }
    if chosen == PRUNE_STALE {
      return Some(Action::PruneStale);
    }
    if chosen == PRUNE_ALL {
      return Some(Action::PruneAll);
    }
    match workspace(engine, &chosen, pick, shell) {
      Ok(Some(action)) => return Some(action),
      Ok(None) => {}
      Err(e) => warn(&format!("{e:#}")),
    }
    match engine.list_workspaces() {
      Ok(fresh) => list = fresh,
      Err(e) => {
        warn(&format!("{e:#}"));
        return None;
      }
    }
  }
}

fn chosen(answer: Option<Result<Option<String>>>) -> Result<Option<String>> {
  match answer {
    None | Some(Ok(None)) => Ok(None),
    Some(Ok(Some(id))) => Ok(Some(id)),
    Some(Err(e)) => Err(e),
  }
}

/// The list; the workspace name chosen, or [`PRUNE`].
fn choose(list: &WorkspaceList, pick: &mut Pick) -> Result<Option<String>> {
  let now = chrono::Local::now();
  let mut items = rows(&list.workspaces, now);
  if let Some(about) = prune_about(&list.workspaces) {
    items.push(Item::new("prune", &about).with_id(PRUNE));
  }
  if let Some(about) = stale_about(list) {
    items.push(Item::new("prune stale", &about).with_id(PRUNE_STALE));
  }
  if let Some(about) = prune_all_about(list) {
    items.push(Item::new("prune all", &about).with_id(PRUNE_ALL));
  }
  let n = list.workspaces.len();
  let mut picker = Picker::new(
    &format!(
      "Workspaces · {n}{}{}",
      total_title(list),
      repos_title(&list.repos)
    ),
    "workspaces",
    None,
  );
  picker.label = Some("Enter: look at it, act on it · Esc closes".to_string());
  picker.set_items(items);
  picker.current = None;
  chosen(pick(picker))
}

/// ` · api, web` for a project with several repositories.
fn repos_title(repos: &[String]) -> String {
  if repos.len() > 1 {
    format!(" · {}", repos.join(", "))
  } else {
    String::new()
  }
}

/// ` · 710 MB` (` · 710 MB…` while sizes are still measured).
pub fn total_title(list: &WorkspaceList) -> String {
  match list.disk_bytes {
    Some(b) if b > 0 || list.disk_pending => format!(
      " · {}{}",
      human_size(b),
      if list.disk_pending { "…" } else { "" }
    ),
    _ => String::new(),
  }
}

/// `delete 3 stale (unmerged work, unchanged for 14 days or more)`, when
/// there are stale workspaces.
pub fn stale_about(list: &WorkspaceList) -> Option<String> {
  let n = list
    .workspaces
    .iter()
    .filter(|w| w.stale && !w.live)
    .count();
  (n > 0).then(|| {
    format!(
      "delete {n} stale (unmerged work, unchanged for {} days or more)",
      list
        .stale_days
        .unwrap_or(chook_core::settings::DEFAULT_STALE_DAYS)
    )
  })
}

/// A workspace whose helper finished (or never started, or was merged)
/// and is not at work: `prune all` deletes it.
pub fn idle(w: &WorkspaceInfo) -> bool {
  !w.live
    && !matches!(
      w.state,
      HelperState::Queued | HelperState::Running | HelperState::Dropped
    )
}

/// A finished workspace whose changes were never merged.
fn unmerged(w: &WorkspaceInfo) -> bool {
  idle(w)
    && w.state != HelperState::Merged
    && w.files_changed.is_some_and(|n| n > 0)
}

/// `delete 2 merged, 1 unchanged · forget 1 dropped`, when there is
/// anything to prune (workspaces whose work turns out to be in the
/// project already go too).
pub fn prune_about(list: &[WorkspaceInfo]) -> Option<String> {
  let merged = list
    .iter()
    .filter(|w| w.state == HelperState::Merged && !w.live)
    .count();
  let unchanged = list
    .iter()
    .filter(|w| {
      idle(w) && w.state != HelperState::Merged && w.files_changed == Some(0)
    })
    .count();
  let dropped = list
    .iter()
    .filter(|w| w.state == HelperState::Dropped)
    .count();
  let mut delete = Vec::new();
  if merged > 0 {
    delete.push(format!("{merged} merged"));
  }
  if unchanged > 0 {
    delete.push(format!("{unchanged} unchanged"));
  }
  let mut parts = Vec::new();
  if !delete.is_empty() {
    parts.push(format!("delete {}", delete.join(", ")));
  }
  if dropped > 0 {
    parts.push(format!("forget {dropped} dropped"));
  }
  (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `delete all 3 (unmerged work of 2 kept as a copy for 14 days)`,
/// when some workspace keeps unmerged work.
pub fn prune_all_about(list: &WorkspaceList) -> Option<String> {
  let all = list.workspaces.iter().filter(|w| idle(w)).count();
  let kept = list.workspaces.iter().filter(|w| unmerged(w)).count();
  (kept > 0).then(|| {
    format!(
      "delete all {all} (unmerged work of {kept} kept as a copy for {} \
       days)",
      chook_core::permissions::DISCARD_KEEP_DAYS
    )
  })
}

/// The dot of a workspace's state.
pub fn dot(w: &WorkspaceInfo) -> Dot {
  match w.state {
    HelperState::Created | HelperState::Queued => Dot::Queued,
    HelperState::Running => Dot::Running,
    HelperState::Done => Dot::Done,
    HelperState::Failed | HelperState::Timeout => Dot::Failed,
    HelperState::Merged => Dot::Merged,
    HelperState::Interrupted | HelperState::Dropped => Dot::Stopped,
  }
}

pub fn state_name(state: HelperState) -> &'static str {
  match state {
    HelperState::Created => "created",
    HelperState::Queued => "queued",
    HelperState::Running => "running",
    HelperState::Done => "done",
    HelperState::Failed => "failed",
    HelperState::Timeout => "timeout",
    HelperState::Interrupted => "stopped",
    HelperState::Merged => "merged",
    HelperState::Dropped => "dropped",
  }
}

/// `5m`, `3h`, `2d`: how long ago `rfc3339` was.
pub fn age(rfc3339: &str, now: chrono::DateTime<chrono::Local>) -> String {
  let Ok(then) = chrono::DateTime::parse_from_rfc3339(rfc3339) else {
    return String::new();
  };
  let secs = (now - then.with_timezone(&chrono::Local))
    .num_seconds()
    .max(0);
  match secs {
    s if s < 60 => format!("{s}s"),
    s if s < 3600 => format!("{}m", s / 60),
    s if s < 86_400 => format!("{}h", s / 3600),
    s => format!("{}d", s / 86_400),
  }
}

/// The columns of a row after the name, unpadded: state, repositories,
/// branch, commits ahead and behind, lines changed, size, age.
pub fn columns(
  w: &WorkspaceInfo,
  now: chrono::DateTime<chrono::Local>,
) -> [String; 7] {
  let repos: Vec<&str> = w.repos.iter().map(|r| r.name.as_str()).collect();
  let sum = |f: fn(&chook_protocol::WorkspaceRepo) -> Option<u64>| {
    w.repos.iter().map(f).sum::<Option<u64>>()
  };
  let commits = match (sum(|r| r.ahead), sum(|r| r.behind)) {
    (Some(a), Some(b)) => format!("↑{a} ↓{b}"),
    (Some(a), None) => format!("↑{a}"),
    _ => "–".to_string(),
  };
  let lines = match (w.added, w.removed, w.files_changed) {
    (Some(a), Some(r), Some(f)) => {
      format!("+{a} -{r} ({f} file{})", if f == 1 { "" } else { "s" })
    }
    (_, _, Some(f)) => format!("{f} file{}", if f == 1 { "" } else { "s" }),
    _ => "–".to_string(),
  };
  let size = match (w.disk_bytes, w.disk_pending) {
    (Some(b), false) => human_size(b),
    (Some(b), true) => format!("{}…", human_size(b)),
    (None, true) => "…".to_string(),
    (None, false) => "–".to_string(),
  };
  let when = age(w.updated.as_deref().unwrap_or(&w.created), now);
  let state = if w.live && w.state == HelperState::Running {
    "running".to_string()
  } else if w.stale {
    format!("{} · stale", state_name(w.state))
  } else {
    state_name(w.state).to_string()
  };
  [
    state,
    repos.join(", "),
    w.branch.clone(),
    commits,
    lines,
    size,
    when,
  ]
}

/// The rows of the list: the name (the short name, else the workspace),
/// then the columns, each padded to the widest of the list so that they
/// line up.
pub fn rows(
  list: &[WorkspaceInfo],
  now: chrono::DateTime<chrono::Local>,
) -> Vec<Item> {
  let cols: Vec<[String; 7]> = list.iter().map(|w| columns(w, now)).collect();
  let mut widths = [0usize; 7];
  for c in &cols {
    for (i, text) in c.iter().enumerate() {
      widths[i] = widths[i].max(wrap::width(text));
    }
  }
  list
    .iter()
    .zip(cols)
    .map(|(w, c)| {
      let mut about = String::new();
      for (i, text) in c.iter().enumerate() {
        about.push_str(text);
        if i + 1 < c.len() {
          let pad = widths[i].saturating_sub(wrap::width(text));
          about.push_str(&" ".repeat(pad + 2));
        }
      }
      Item::new(w.display_name(), about.trim_end())
        .with_id(&w.name)
        .with_search(&format!("{} {}", w.name, w.task))
        .with_dot(dot(w))
    })
    .collect()
}

/// The actions a workspace offers, as (id, label, about).
pub fn actions(
  w: &WorkspaceInfo,
  shell: bool,
) -> Vec<(&'static str, &'static str, String)> {
  let finished = matches!(
    w.state,
    HelperState::Done
      | HelperState::Failed
      | HelperState::Timeout
      | HelperState::Interrupted
  );
  let changes = w.files_changed.unwrap_or(0) > 0;
  let mut out = Vec::new();
  if w.live && w.this_session {
    out.push((
      "watch",
      "watch",
      "its view: output, live; talk to it".into(),
    ));
  }
  if finished && changes {
    let repos = if w.multi {
      let names: Vec<&str> = w
        .repos
        .iter()
        .filter(|r| r.merged_commit.is_none())
        .map(|r| r.name.as_str())
        .collect();
      format!(" ({})", names.join(", "))
    } else {
      String::new()
    };
    out.push((
      "merge",
      "merge",
      format!("review its changes and merge them{repos}"),
    ));
  }
  if finished && !w.live {
    out.push((
      "resume",
      "resume",
      "give it another task in this workspace".into(),
    ));
  }
  if w.state != HelperState::Dropped {
    out.push(("rename", "rename", "a new short name".into()));
    if shell {
      out.push(("shell", "open", "a shell in its folder".into()));
    }
    out.push(("path", "path", "print its folder".into()));
  }
  if !w.live
    && !matches!(w.state, HelperState::Queued | HelperState::Running)
    && w.state != HelperState::Dropped
  {
    out.push((
      "drop",
      "drop",
      "delete its folder and memory notes (asks first)".into(),
    ));
  }
  out.push(("back", "back", String::new()));
  out
}

/// One workspace: printed in full, then what to do with it.
fn workspace(
  engine: &Engine,
  name: &str,
  pick: &mut Pick,
  shell: bool,
) -> Result<Option<Action>> {
  let w = engine.workspace(name)?;
  print_details(&w);
  let items: Vec<Item> = actions(&w, shell)
    .into_iter()
    .map(|(id, label, about)| Item::new(label, &about).with_id(id))
    .collect();
  let mut picker = Picker::new(
    &format!("{} · {}", w.display_name(), w.name),
    "actions",
    None,
  );
  picker.label = Some("Enter: do it · Esc back".to_string());
  picker.set_items(items);
  picker.current = None;
  let Some(id) = chosen(pick(picker))? else {
    return Ok(None);
  };
  let ws = w.name.clone();
  Ok(match id.as_str() {
    "watch" => Some(Action::Watch(ws)),
    "merge" => Some(Action::Merge(ws)),
    "drop" => Some(Action::Drop(ws)),
    "shell" => Some(Action::Shell(ws)),
    "path" => Some(Action::Path(ws)),
    "rename" => ask(
      pick,
      &format!("New short name for {}", w.display_name()),
      "a short name: lower-case letters, digits, dashes · Enter · Esc back",
    )?
    .map(|new| Action::Rename(ws, new)),
    "resume" => ask(
      pick,
      &format!("Next task for {}", w.display_name()),
      "what it should do now, in its workspace · Enter · Esc back",
    )?
    .map(|text| Action::Resume(ws, text)),
    _ => None,
  })
}

/// A line typed into an empty list.
fn ask(pick: &mut Pick, title: &str, label: &str) -> Result<Option<String>> {
  let mut picker = Picker::new(title, "text", None);
  picker.custom = true;
  picker.label = Some(label.to_string());
  picker.set_items(Vec::new());
  Ok(chosen(pick(picker))?.filter(|t| !t.trim().is_empty()))
}

/// A workspace in full, into the chat's output.
fn print_details(w: &WorkspaceInfo) {
  let colors = stdout_colors();
  let now = chrono::Local::now();
  let mut head = w.name.clone();
  if let Some(s) = &w.short_name {
    head = format!("{s} · {head}");
  }
  let mut meta = vec![state_name(w.state).to_string()];
  if let Some(m) = &w.model {
    meta.push(m.clone());
  }
  meta.push(format!("created {} ago", age(&w.created, now)));
  if let Some(secs) = w.elapsed_secs {
    meta.push(format!("ran {}", duration(secs)));
  }
  if let Some(b) = w.disk_bytes {
    meta.push(human_size(b));
  }
  if w.adopted {
    meta.push("from an older chook".into());
  }
  let mut text = format!(
    "{} {}\n",
    ui::paint(BOLD, &head, colors),
    ui::paint(DIM, &meta.join(" · "), colors)
  );
  text.push_str(&format!("task: {}\n", first_line(&w.task)));
  if let Some(t) = &w.last_task {
    text.push_str(&format!("last: {}\n", first_line(t)));
  }
  for r in &w.repos {
    let into = r.into.as_deref().unwrap_or("detached");
    let mut line = format!(
      "  {}  {} → {into}",
      r.name,
      r.base_commit.get(..10).unwrap_or(&r.base_commit)
    );
    if let (Some(a), Some(b)) = (r.ahead, r.behind) {
      line.push_str(&format!("  ↑{a} ↓{b}"));
    }
    if let (Some(a), Some(d)) = (r.added, r.removed) {
      line.push_str(&format!("  +{a} -{d}"));
    }
    if let Some(m) = &r.merged_commit {
      line.push_str(&format!("  merged {}", m.get(..10).unwrap_or(m)));
    }
    text.push_str(&line);
    text.push('\n');
    for f in &r.files {
      let counts = match (f.added, f.removed) {
        (Some(a), Some(d)) => format!("+{a} -{d}"),
        _ => "binary".to_string(),
      };
      text.push_str(&ui::paint(
        DIM,
        &format!("      {counts:>10}  {}", f.path),
        colors,
      ));
      text.push('\n');
    }
  }
  if let Some(e) = &w.error {
    text.push_str(&ui::paint(DIM, &format!("error: {e}"), colors));
    text.push('\n');
  }
  if let Some(p) = &w.path {
    let shown = chook_core::config::tilde(std::path::Path::new(p));
    text.push_str(&ui::paint(DIM, &format!("folder: {shown}"), colors));
    text.push('\n');
  }
  ui::print_text(text.trim_end(), "  ");
}

fn first_line(text: &str) -> String {
  chook_core::workspace::task_summary(text)
}

/// Without an input box: one line per workspace.
fn print_plain(list: &WorkspaceList) {
  if list.workspaces.is_empty() {
    note("no helper workspaces yet");
    return;
  }
  let now = chrono::Local::now();
  for item in rows(&list.workspaces, now) {
    ui::print_text(&format!("{}  {}", item.name, item.about), "    ");
  }
  if let Some(b) = list.disk_bytes {
    note(&format!(
      "together {}{}",
      human_size(b),
      if list.disk_pending {
        " so far (still measuring)"
      } else {
        ""
      }
    ));
  }
  if let Some(about) = stale_about(list) {
    note(&format!("/prune stale: {about}"));
  }
  if let Some(dir) = &list.workspaces_dir {
    let dir = chook_core::config::tilde(std::path::Path::new(dir));
    note(&format!("workspaces in {dir}"));
  }
}

fn note(text: &str) {
  ui::eline(DIM, text);
}

fn warn(text: &str) {
  ui::eline(crate::theme::current().diff_removed, text);
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_protocol::WorkspaceRepo;

  fn repo(name: &str, ahead: u64, added: u64) -> WorkspaceRepo {
    WorkspaceRepo {
      name: name.into(),
      source: format!("/src/{name}"),
      path: format!("/ws/x/{name}"),
      base_commit: "0123456789abcdef".into(),
      base_branch: Some("main".into()),
      into: Some("main".into()),
      ahead: Some(ahead),
      behind: Some(0),
      files_changed: Some(1),
      added: Some(added),
      removed: Some(1),
      merged_commit: None,
      shared: false,
      files: Vec::new(),
    }
  }

  fn ws(
    name: &str,
    state: HelperState,
    repos: Vec<WorkspaceRepo>,
  ) -> WorkspaceInfo {
    let files = repos.len() as u64;
    let added = repos.iter().filter_map(|r| r.added).sum();
    WorkspaceInfo {
      name: name.into(),
      short_name: None,
      state,
      task: "fix it".into(),
      last_task: None,
      model: Some("m".into()),
      branch: name.into(),
      session: None,
      this_session: false,
      live: false,
      created: "2026-11-28T10:00:00+00:00".into(),
      updated: Some("2026-11-28T11:00:00+00:00".into()),
      started: None,
      finished: None,
      elapsed_secs: None,
      disk_bytes: Some(1_250_000),
      disk_pending: false,
      stale: false,
      path: Some(format!("/ws/{name}")),
      multi: repos.len() > 1,
      repos,
      files_changed: Some(files),
      added: Some(added),
      removed: Some(files),
      error: None,
      summary: None,
      adopted: false,
    }
  }

  fn noon() -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::parse_from_rfc3339("2026-11-28T12:00:00+00:00")
      .unwrap()
      .with_timezone(&chrono::Local)
  }

  #[test]
  fn columns_say_state_repos_branch_commits_lines_size_and_age() {
    let w = ws(
      "app-login",
      HelperState::Done,
      vec![repo("api", 1, 12), repo("web", 2, 3)],
    );
    assert_eq!(
      columns(&w, noon()),
      [
        "done",
        "api, web",
        "app-login",
        "↑3 ↓0",
        "+15 -2 (2 files)",
        "1.2 MB",
        "1h"
      ]
    );
    let mut gone = ws("app-old", HelperState::Dropped, vec![repo("app", 0, 0)]);
    gone.disk_bytes = None;
    gone.files_changed = None;
    gone.repos[0].ahead = None;
    let c = columns(&gone, noon());
    assert_eq!(
      (c[0].as_str(), c[3].as_str(), c[5].as_str()),
      ("dropped", "–", "–")
    );
  }

  #[test]
  fn rows_line_up_their_columns_and_carry_a_dot() {
    let mut a = ws("app-a", HelperState::Running, vec![repo("app", 1, 5)]);
    a.short_name = Some("login".into());
    a.live = true;
    let b = ws(
      "app-a-much-longer-name",
      HelperState::Merged,
      vec![repo("api", 10, 120), repo("web", 2, 3)],
    );
    let items = rows(&[a, b], noon());
    assert_eq!(items[0].name, "login");
    assert_eq!(items[0].id, "app-a");
    assert_eq!(items[0].dot, Some(Dot::Running));
    assert_eq!(items[1].dot, Some(Dot::Merged));
    // The branch column starts at the same place in both rows.
    let at = |i: usize, text: &str| {
      let about = &items[i].about;
      wrap::width(&about[..about.find(text).unwrap()])
    };
    assert_eq!(at(0, "app-a"), at(1, "app-a-much-longer-name"));
    assert_eq!(at(0, "1.2 MB"), at(1, "1.2 MB"));
    // The filter finds a workspace by its task too.
    assert!(items[0].search.contains("fix it"));
  }

  #[test]
  fn actions_follow_the_state() {
    let ids = |w: &WorkspaceInfo, shell: bool| -> Vec<&'static str> {
      actions(w, shell).into_iter().map(|a| a.0).collect()
    };
    let done = ws("app-a", HelperState::Done, vec![repo("app", 1, 5)]);
    assert_eq!(
      ids(&done, false),
      ["merge", "resume", "rename", "path", "drop", "back"]
    );
    assert!(ids(&done, true).contains(&"shell"));
    let mut running =
      ws("app-b", HelperState::Running, vec![repo("app", 0, 0)]);
    running.live = true;
    running.this_session = true;
    assert_eq!(ids(&running, false), ["watch", "rename", "path", "back"]);
    let merged = ws("app-c", HelperState::Merged, vec![repo("app", 1, 1)]);
    assert_eq!(ids(&merged, false), ["rename", "path", "drop", "back"]);
    let dropped = ws("app-d", HelperState::Dropped, vec![repo("app", 1, 1)]);
    assert_eq!(ids(&dropped, true), ["back"]);
  }

  #[test]
  fn prune_offers_merged_and_dropped_leftovers() {
    let list = [
      ws("a", HelperState::Merged, vec![]),
      ws("b", HelperState::Dropped, vec![]),
      ws("c", HelperState::Dropped, vec![]),
      ws("d", HelperState::Done, vec![]),
    ];
    // d finished without changes: it goes too.
    assert_eq!(
      prune_about(&list).as_deref(),
      Some("delete 1 merged, 1 unchanged · forget 2 dropped")
    );
    assert_eq!(
      prune_about(&list[3..]).as_deref(),
      Some("delete 1 unchanged")
    );
    let busy = [ws("e", HelperState::Running, vec![])];
    assert_eq!(prune_about(&busy), None);
  }

  #[test]
  fn prune_all_is_offered_while_unmerged_work_is_left() {
    let mut list = WorkspaceList {
      workspaces: vec![
        ws("a", HelperState::Done, vec![repo("app", 1, 5)]),
        ws("b", HelperState::Merged, vec![repo("app", 1, 1)]),
        ws("c", HelperState::Running, vec![repo("app", 1, 1)]),
      ],
      ..WorkspaceList::default()
    };
    assert_eq!(
      prune_all_about(&list).as_deref(),
      Some("delete all 2 (unmerged work of 1 kept as a copy for 14 days)")
    );
    list.workspaces.remove(0);
    assert_eq!(prune_all_about(&list), None);
  }

  #[test]
  fn stale_workspaces_and_the_total_are_shown() {
    let mut old = ws("a", HelperState::Done, vec![repo("app", 1, 5)]);
    old.stale = true;
    let mut measuring = ws("b", HelperState::Failed, vec![]);
    measuring.disk_pending = true;
    measuring.disk_bytes = None;
    let mut list = WorkspaceList {
      workspaces: vec![old.clone(), measuring.clone()],
      disk_bytes: Some(710_000_000),
      disk_pending: true,
      stale_days: Some(14),
      ..WorkspaceList::default()
    };
    assert_eq!(columns(&old, noon())[0], "done · stale");
    assert_eq!(columns(&measuring, noon())[5], "…");
    assert_eq!(total_title(&list), " · 710 MB…");
    assert_eq!(
      stale_about(&list).as_deref(),
      Some("delete 1 stale (unmerged work, unchanged for 14 days or more)")
    );
    list.disk_pending = false;
    list.workspaces.remove(0);
    assert_eq!(total_title(&list), " · 710 MB");
    assert_eq!(stale_about(&list), None);
  }

  #[test]
  fn the_list_draws_with_dots_inside_its_frame() {
    let mut a = ws("app-a", HelperState::Done, vec![repo("app", 1, 5)]);
    a.short_name = Some("login".into());
    let b = ws("app-b", HelperState::Failed, vec![repo("app", 0, 0)]);
    let mut picker = Picker::new("Workspaces · 2", "workspaces", None);
    let mut items = rows(&[a, b], noon());
    items.push(Item::new("prune", "delete 1 merged").with_id(PRUNE));
    picker.set_items(items);
    picker.current = None;
    let look = crate::tui::view::Look {
      columns: 100,
      rows: 30,
      colors: false,
    };
    let v = crate::tui::view::picker(&look, &mut picker, 0, None);
    let text: Vec<String> = v.lines.clone();
    assert!(text[0].contains("Workspaces · 2"), "{text:?}");
    assert!(text[2].contains("● login"), "{text:?}");
    assert!(text[3].contains("● app-b"), "{text:?}");
    assert!(text[2].contains("done"), "{text:?}");
    assert!(text[3].contains("failed"), "{text:?}");
    assert!(text[4].contains("prune"), "{text:?}");
    for line in &text {
      assert!(wrap::width(line) <= 100, "{line}");
    }
  }
}
