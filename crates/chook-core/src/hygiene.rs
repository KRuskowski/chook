//! Cleaning up helpers' workspaces: what deleting one would lose
//! ([`assess`]), deleting it with the memory notes its helper kept there
//! ([`drop`]), and which workspaces hold nothing unmerged
//! ([`cleanup_plan`]). The model's `drop_agent` and `cleanup_agents`, the
//! deletion after a merge and the user's `/drop` all go through here; who
//! is asked first is decided by the callers (see [`crate::agent`]).
//!
//! A workspace holds nothing unmerged when its work was merged (its
//! commits are in the project's history: the merge commit's second
//! parent; or the project has the same changes, applied another way),
//! or when its helper finished without changing anything: no commits
//! that change files, nothing uncommitted in its clones, and no memory
//! notes it kept. Anything else is work that would be lost.
//!
//! [`sweep`] deletes, without asking, the workspaces that hold nothing
//! unmerged: chook runs it at the end of each answer of the main agent
//! (this session's helpers) and at the start (earlier sessions'), so
//! that no workspace is left behind; unmerged work always stays until it
//! is merged or dropped. [`prune_all`] deletes all of them, keeping a
//! copy of unmerged work.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};

use crate::helpers::Helpers;
use crate::memory::session::SessionMemory;
use crate::supervisor::DiffInfo;
use crate::workspace::{self, State};

/// The memory notes of a helper in the copy of its discarded work.
pub const NOTES_FILE: &str = "notes.md";

/// What deleting a workspace would lose.
#[derive(Debug, Clone)]
pub struct Assessment {
  pub workspace: String,
  /// The short name, else the workspace name.
  pub name: String,
  pub state: State,
  /// Changed files that were never merged.
  pub files: Vec<String>,
  /// Uncommitted changes in its clones.
  pub uncommitted: Vec<String>,
  /// Memory notes its helper kept in the workspace (not counted for a
  /// merged one: the user chose at the merge whether to keep them).
  pub notes: usize,
  /// Its changes, when it has any.
  pub diff: Option<DiffInfo>,
}

impl Assessment {
  /// Deleting it would lose work nobody merged.
  pub fn loses_work(&self) -> bool {
    !self.files.is_empty() || !self.uncommitted.is_empty() || self.notes > 0
  }

  /// `3 changed files (+12 -3), 1 uncommitted file and 2 memory notes`.
  pub fn what_is_lost(&self) -> String {
    let mut parts = Vec::new();
    if !self.files.is_empty() {
      let (added, removed) = self
        .diff
        .as_ref()
        .map(|d| (d.diff.added, d.diff.removed))
        .unwrap_or_default();
      parts.push(format!(
        "{} unmerged changed file{} (+{added} -{removed})",
        self.files.len(),
        plural(self.files.len())
      ));
    }
    if !self.uncommitted.is_empty() {
      parts.push(format!(
        "{} uncommitted file{}",
        self.uncommitted.len(),
        plural(self.uncommitted.len())
      ));
    }
    if self.notes > 0 {
      parts.push(format!("{} memory note{}", self.notes, plural(self.notes)));
    }
    join_and(&parts)
  }
}

/// What a deletion did.
#[derive(Debug, Clone, Default)]
pub struct Dropped {
  pub workspace: String,
  pub name: String,
  /// What the folder took, as far as known.
  pub freed: Option<u64>,
  /// Memory notes deleted with it.
  pub notes: usize,
  /// Why its notes could not be deleted.
  pub notes_error: Option<String>,
  /// The folder with the copy of its unmerged work (see [`drop_keeping`]).
  pub kept: Option<std::path::PathBuf>,
}

impl Dropped {
  /// `deleted workspace shop-price (freed 120 MB, 2 memory notes)`.
  pub fn line(&self) -> String {
    let mut extra = Vec::new();
    if let Some(b) = self.freed {
      extra.push(format!("freed {}", workspace::human_size(b)));
    }
    if self.notes > 0 {
      extra.push(format!("{} memory note{}", self.notes, plural(self.notes)));
    }
    if extra.is_empty() {
      format!("deleted workspace {}", self.workspace)
    } else {
      format!(
        "deleted workspace {} ({})",
        self.workspace,
        extra.join(", ")
      )
    }
  }
}

/// The memory, when the session has it switched on.
fn memory_on(mem: Option<&Arc<SessionMemory>>) -> Option<&Arc<SessionMemory>> {
  mem.filter(|m| m.is_on())
}

/// What deleting the workspace `name` (a short name or a workspace name,
/// of any session of the project) would lose. An error for one that does
/// not exist, was dropped already, or whose helper still works.
pub fn assess(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
  name: &str,
) -> Result<Assessment> {
  let workspace = h.resolve_any(name);
  workspace::validate_name(&workspace)?;
  let info = h
    .list(Some(&workspace))?
    .into_iter()
    .next()
    .ok_or_else(|| anyhow!("there is no helper named `{name}`"))?;
  let state = info.meta.state;
  if state.active() {
    bail!(
      "`{name}` is still {}: wait for it (wait_agents), or ask the user to \
       stop it (/cancel {name}) first",
      state.name()
    );
  }
  if state == State::Dropped {
    bail!("`{name}` was dropped already");
  }
  let display = info.meta.display_name().to_string();
  let diff = h.diff(&workspace)?;
  let merged = state == State::Merged;
  let files = if merged {
    Vec::new()
  } else {
    diff.diff.files.clone()
  };
  let notes = match memory_on(mem) {
    Some(m) if !merged => {
      let ws = m.helper_workspace(&workspace, &h.workspaces_dir);
      m.lock()
        .and_then(|mem| mem.workspace_facts(&ws).ok())
        .map_or(0, |f| f.len())
    }
    _ => 0,
  };
  Ok(Assessment {
    workspace,
    name: display,
    state,
    files,
    uncommitted: diff.uncommitted.clone(),
    notes,
    diff: Some(diff),
  })
}

/// Deletes a workspace that is not busy, with the memory notes its
/// helper kept there. Nobody is asked here.
pub fn drop(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
  workspace: &str,
) -> Result<Dropped> {
  drop_keeping(h, mem, workspace, false)
}

/// [`drop`]; with `keep`, a copy of the unmerged work is kept first in
/// chook's data folder (for
/// [`crate::permissions::DISCARD_KEEP_DAYS`] days): a git bundle of each
/// clone's commits (uncommitted changes committed first) and the
/// helper's memory notes in `notes.md`. When the copy cannot be made,
/// nothing is deleted.
pub fn drop_keeping(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
  workspace: &str,
  keep: bool,
) -> Result<Dropped> {
  // Named before the folder goes, so that it matches the helper's.
  let ws = memory_on(mem)
    .map(|m| m.helper_workspace(&h.resolve(workspace), &h.workspaces_dir));
  let name = h.display_name(workspace);
  let (workspace, freed, kept) = h.drop_workspace_keeping(workspace, keep)?;
  let mut out = Dropped {
    workspace,
    name,
    freed,
    kept,
    ..Dropped::default()
  };
  if let (Some(m), Some(ws)) = (memory_on(mem), ws)
    && let Some(mut memory) = m.lock()
  {
    if let Some(dir) = &out.kept
      && let Ok(facts) = memory.workspace_facts(&ws)
      && !facts.is_empty()
    {
      let text: String = facts
        .iter()
        .map(|f| {
          format!(
            "## {} ({})\n\n{}\n\n{}\n\n",
            f.name,
            f.kind,
            f.description,
            f.body.trim()
          )
        })
        .collect();
      let file = dir.join(NOTES_FILE);
      if let Err(e) = std::fs::write(&file, text) {
        out.notes_error =
          Some(format!("could not keep them in {}: {e}", file.display()));
        return Ok(out);
      }
    }
    match memory.drop_workspace(&ws) {
      Ok(n) => out.notes = n,
      Err(e) => out.notes_error = Some(format!("{e:#}")),
    }
  }
  Ok(out)
}

/// What `cleanup_agents` would do.
#[derive(Debug, Clone, Default)]
pub struct Plan {
  /// Workspaces that hold nothing unmerged: merged ones (unless the user
  /// keeps them) and this session's finished ones without changes.
  pub drop: Vec<Assessment>,
  /// This session's finished helpers whose unmerged work stays, with
  /// what it is.
  pub kept: Vec<(String, String)>,
  /// Merged workspaces kept because of `[helpers] keep_merged`.
  pub kept_merged: Vec<String>,
  /// Stale workspaces (finished, never merged, unchanged for
  /// `stale_days`), of any session.
  pub stale: Vec<String>,
}

/// Which workspaces of the project `cleanup_agents` deletes, and which
/// it leaves and why. Workspaces whose work the project has already,
/// applied another way, become merged first. Workspaces of earlier
/// sessions are deleted only when merged: a finished one of another
/// session may still be resumed there.
pub fn cleanup_plan(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
) -> Result<Plan> {
  let mine = h.session_names();
  let now = chrono::Local::now();
  let mut plan = Plan::default();
  // Work the project has already (applied another way) counts as
  // merged; their memory notes nobody was asked about keep them.
  let found = h.settle(None).unwrap_or_default();
  for info in h.list(None)? {
    let m = &info.meta;
    if workspace::is_stale(m, h.stale_days, now) {
      plan.stale.push(m.display_name().to_string());
    }
    let ours = mine.contains(&m.name);
    let candidate = match m.state {
      State::Merged if h.keep_merged => {
        plan.kept_merged.push(m.display_name().to_string());
        false
      }
      State::Merged => true,
      s if s.finished() || s == State::Created => ours,
      _ => false,
    };
    if !candidate {
      continue;
    }
    // One that cannot be looked at now is left alone.
    let Ok(a) = assess(h, mem, &m.name) else {
      continue;
    };
    if a.loses_work() {
      if a.state != State::Merged {
        plan.kept.push((a.name.clone(), a.what_is_lost()));
      }
      continue;
    }
    if found.contains(&a.workspace)
      && let Err(why) = keep_found_notes(h, mem, &a.workspace, false)
    {
      plan.kept.push((a.name.clone(), why));
      continue;
    }
    plan.drop.push(a);
  }
  Ok(plan)
}

/// Which workspaces a [`sweep`] looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
  /// The helpers of this session: at the end of each answer of the main
  /// agent, and after a stop.
  Session,
  /// The project's workspaces from earlier sessions: at the start.
  Earlier,
}

/// How long a workspace of an earlier session must have been left alone
/// before a [`sweep`] at the start deletes it (unless it was merged): a
/// chook running at the same time in the same project may still work in
/// it, and no helper runs that long without its record changing.
pub const EARLIER_GRACE: chrono::Duration = chrono::Duration::hours(1);

/// What a [`sweep`] (or [`prune_all`]) did.
#[derive(Debug, Clone, Default)]
pub struct Swept {
  /// The workspaces deleted.
  pub dropped: Vec<Dropped>,
  /// Found merged now: the project had their work already, merged or
  /// applied another way (display names).
  pub found_merged: Vec<String>,
  /// Finished ones that keep their unmerged work: the display name and
  /// what it is.
  pub kept: Vec<(String, String)>,
  /// Merged ones kept because of `[helpers] keep_merged`.
  pub kept_merged: Vec<String>,
  /// Memory notes kept for the project before their workspace went:
  /// the display name and how many.
  pub notes_kept: Vec<(String, usize)>,
  /// Those that could not be deleted, and why.
  pub failed: Vec<(String, String)>,
}

impl Swept {
  /// What the deleted folders took together.
  pub fn freed(&self) -> u64 {
    self.dropped.iter().filter_map(|d| d.freed).sum()
  }

  /// `deleted 3 helper workspaces that hold nothing unmerged (docs, api
  /// and web; freed 1.2 GB)`; none when nothing was deleted.
  pub fn line(&self) -> Option<String> {
    if self.dropped.is_empty() {
      return None;
    }
    let names: Vec<String> =
      self.dropped.iter().map(|d| d.name.clone()).collect();
    let n = names.len();
    Some(format!(
      "deleted {n} helper workspace{} that hold{} nothing unmerged ({}; \
       freed {})",
      plural(n),
      if n == 1 { "s" } else { "" },
      join_and(&names),
      workspace::human_size(self.freed())
    ))
  }
}

/// Deletes the workspaces in `scope` that hold nothing unmerged, so that
/// none is left behind: first those whose work the project has already
/// without a merge through chook become merged (see
/// [`Helpers::settle`]); then go the merged ones (unless `keep_merged`)
/// and the finished ones that changed nothing (no changes, nothing
/// uncommitted, no memory notes). A merged one whose helper kept memory
/// notes nobody was asked about keeps them for the project when
/// `keep_notes` (the memory may be written without asking), else it
/// stays. Workspaces whose helper is queued or running are left alone,
/// and so is unmerged work: it is listed in [`Swept::kept`]. Nobody is
/// asked here; the caller decided that deleting is allowed.
pub fn sweep(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
  scope: Scope,
  keep_notes: bool,
) -> Result<Swept> {
  let mine = h.session_names();
  let ours = |name: &str| mine.iter().any(|m| m == name);
  let now = chrono::Local::now();
  // Earlier sessions' workspaces only once they were left alone a while
  // (merged ones at once: nobody works in those any more).
  let wanted = |m: &workspace::Meta| match scope {
    Scope::Session => ours(&m.name),
    Scope::Earlier => {
      !ours(&m.name)
        && (m.state == State::Merged
          || now - workspace::last_change(m) >= EARLIER_GRACE)
    }
  };
  let mut out = Swept::default();
  let finished: Vec<String> = h
    .list(None)?
    .into_iter()
    .filter(|i| i.meta.state.finished() && wanted(&i.meta))
    .map(|i| i.meta.name)
    .collect();
  let mut found_now = Vec::new();
  if !finished.is_empty() {
    found_now = h.settle(Some(finished))?;
    out.found_merged = found_now.iter().map(|w| h.display_name(w)).collect();
  }
  for info in h.list(None)? {
    let m = &info.meta;
    let settled = found_now.contains(&m.name);
    if !(settled || wanted(m)) || m.state.active() {
      continue;
    }
    if !(m.state.finished() || m.state == State::Merged) {
      continue;
    }
    if m.state == State::Merged && h.keep_merged {
      out.kept_merged.push(m.display_name().to_string());
      continue;
    }
    // One that cannot be looked at now is left alone.
    let Ok(a) = assess(h, mem, &m.name) else {
      continue;
    };
    if a.loses_work() {
      out.kept.push((a.name.clone(), a.what_is_lost()));
      continue;
    }
    // Merged just now: its notes were never offered to the user.
    if a.state == State::Merged && found_now.contains(&a.workspace) {
      match keep_found_notes(h, mem, &a.workspace, keep_notes) {
        Ok(0) => {}
        Ok(n) => out.notes_kept.push((a.name.clone(), n)),
        Err(why) => {
          out.kept.push((a.name.clone(), why));
          continue;
        }
      }
    }
    match drop(h, mem, &a.workspace) {
      Ok(d) => out.dropped.push(d),
      Err(e) => out.failed.push((a.name.clone(), format!("{e:#}"))),
    }
  }
  Ok(out)
}

/// The memory notes of a workspace found merged, kept for the project
/// when `allowed`; how many. An error (the workspace stays) when it has
/// notes that cannot be kept.
fn keep_found_notes(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
  workspace: &str,
  allowed: bool,
) -> Result<usize, String> {
  let Some(m) = memory_on(mem) else {
    return Ok(0);
  };
  let ws = m.helper_workspace(workspace, &h.workspaces_dir);
  let Some(mut memory) = m.lock() else {
    return Ok(0);
  };
  let facts = memory.workspace_facts(&ws).unwrap_or_default();
  if facts.is_empty() {
    return Ok(0);
  }
  let n = facts.len();
  if !allowed {
    return Err(format!("{n} memory note{} nobody decided about", plural(n)));
  }
  let names: Vec<&str> = facts.iter().map(|f| f.name.as_str()).collect();
  match memory.promote(&ws, &names, crate::memory::PromoteTo::Project(None)) {
    Ok(r) if r.conflicts.is_empty() => Ok(r.moved.len()),
    Ok(r) => Err(format!(
      "memory notes that could not be kept for the project: {}",
      r.conflicts.join(", ")
    )),
    Err(e) => Err(format!("memory notes that could not be kept: {e:#}")),
  }
}

/// `/prune all`: deletes every workspace of the project whose helper is
/// not at work. Those whose work the project has already become merged
/// first; for the rest, unmerged work is kept as a copy before the
/// workspace goes (see [`drop_keeping`]), so nothing is truly lost.
/// The caller asked the user.
pub fn prune_all(
  h: &Helpers,
  mem: Option<&Arc<SessionMemory>>,
) -> Result<Swept> {
  let mut out = Swept::default();
  let finished: Vec<String> = h
    .list(None)?
    .into_iter()
    .filter(|i| i.meta.state.finished())
    .map(|i| i.meta.name)
    .collect();
  if !finished.is_empty() {
    let found = h.settle(Some(finished))?;
    out.found_merged = found.iter().map(|w| h.display_name(w)).collect();
  }
  for info in h.list(None)? {
    let m = &info.meta;
    if m.state.active() || m.state == State::Dropped {
      continue;
    }
    let Ok(a) = assess(h, mem, &m.name) else {
      out
        .failed
        .push((m.display_name().to_string(), "cannot look at it".into()));
      continue;
    };
    match drop_keeping(h, mem, &a.workspace, a.loses_work()) {
      Ok(d) => out.dropped.push(d),
      Err(e) => out.failed.push((a.name.clone(), format!("{e:#}"))),
    }
  }
  Ok(out)
}

fn plural(n: usize) -> &'static str {
  if n == 1 { "" } else { "s" }
}

/// `a`, `a and b`, `a, b and c`.
pub fn join_and(parts: &[String]) -> String {
  match parts {
    [] => String::new(),
    [one] => one.clone(),
    [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn assessment() -> Assessment {
    Assessment {
      workspace: "p-x".into(),
      name: "x".into(),
      state: State::Done,
      files: Vec::new(),
      uncommitted: Vec::new(),
      notes: 0,
      diff: None,
    }
  }

  #[test]
  fn work_is_files_uncommitted_changes_or_notes() {
    let mut a = assessment();
    assert!(!a.loses_work());
    assert_eq!(a.what_is_lost(), "");
    a.files = vec!["a.rs".into(), "b.rs".into()];
    a.uncommitted = vec!["c.rs".into()];
    a.notes = 1;
    assert!(a.loses_work());
    assert_eq!(
      a.what_is_lost(),
      "2 unmerged changed files (+0 -0), 1 uncommitted file and 1 memory \
       note"
    );
    let mut b = assessment();
    b.notes = 2;
    assert!(b.loses_work());
  }

  #[test]
  fn dropped_lines_say_what_was_freed() {
    let d = Dropped {
      workspace: "p-x".into(),
      name: "x".into(),
      freed: Some(120_000_000),
      notes: 2,
      notes_error: None,
      kept: None,
    };
    assert_eq!(
      d.line(),
      "deleted workspace p-x (freed 120 MB, 2 memory notes)"
    );
    let bare = Dropped {
      workspace: "p-y".into(),
      ..Dropped::default()
    };
    assert_eq!(bare.line(), "deleted workspace p-y");
    assert_eq!(
      join_and(&["a".into(), "b".into(), "c".into()]),
      "a, b and c"
    );
  }
}
