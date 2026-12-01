//! Files the user opens and saves in a client's editor (the desktop
//! app's editor): `files/read` and `files/write`.
//!
//! An Office document (Word, Excel, PowerPoint, OpenDocument) opens as
//! its text converted to Markdown, read-only: the note says to edit the
//! original in its program ([`crate::office`]).
//!
//! They go through the sandbox the model's file tools use, so a path
//! leads where the tools' would (the project's folders, the extra
//! folders of `[sandbox]`), files that look like secrets and chook's own
//! folders stay closed, and read-only folders cannot be written. The
//! user's permission rules that deny reading or changing a path are
//! obeyed. A save is the user's own act, so nothing is asked: rules
//! that ask, and the mode's defaults, are about the model.
//!
//! Reading needs nothing the session's task holds: while a turn runs, the
//! engine reads through a [`Viewer`], a copy of the sandbox's paths with
//! the agent's permissions, so the user can open files then too. A save
//! waits for the turn, as the file tools are the turn's meanwhile.
//!
//! A save is a `write_file` through the sandbox: written atomically,
//! with the file's CRLF line endings kept, recorded in the audit log as
//! the user's, and kept in the conversation's checkpoints under its
//! latest question, so `/rewind` (Undo changes) puts the file back.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use chook_protocol as p;
use serde_json::json;

use crate::agent::{Agent, ModeSwitch};
use crate::audit::{Decision, Outcome};
use crate::checkpoints::Recorder;
use crate::instruction_files::revision;
use crate::permissions::{Class, Policy, Subject, Verdict};
use crate::sandbox::{Access, Intent, Sandbox};
use crate::tools::{self, ToolCall};

/// The largest file the editor opens and saves: what `write_file`
/// writes.
pub const LIMIT: usize = tools::WRITE_LIMIT;

/// The question a save is kept under: its index in the conversation's
/// messages and its text.
pub struct Question<'a> {
  pub index: usize,
  pub text: &'a str,
}

/// A deny that comes from one of the user's rules (the mode's defaults
/// are about the model, not about the user).
fn denied_by_rule(v: &Verdict) -> Option<String> {
  (v.policy == Policy::Deny && v.rule.is_some()).then(|| v.why())
}

fn subject(l: &crate::sandbox::Located) -> Subject<'_> {
  Subject::Path {
    rel: l.rel.as_deref(),
    abs: &l.abs,
  }
}

/// The text of a file's bytes, or why it is not one.
fn text_of(bytes: &[u8]) -> Result<String> {
  if bytes.contains(&0) {
    bail!("it is not a text file");
  }
  let text = std::str::from_utf8(bytes)
    .map_err(|_| anyhow!("it is not a text file in UTF-8"))?;
  Ok(text.replace("\r\n", "\n"))
}

/// Decides a call of a class on a path: the agent's permissions.
type Decide<'a> = &'a dyn Fn(Class, &Subject) -> Verdict;

/// Why `path` cannot be saved, if it cannot.
fn not_editable(
  sandbox: &Sandbox,
  decide: Decide,
  path: &str,
) -> Option<String> {
  if sandbox.access() != Access::ReadWrite {
    return Some("this session only reads files".into());
  }
  let target = match sandbox.resolve(path, Intent::Write) {
    Ok(t) => t,
    Err(e) => return Some(e.to_string()),
  };
  let located = sandbox.located(&target.abs);
  let v = decide(Class::Edit, &subject(&located));
  denied_by_rule(&v).map(|why| format!("your permission {why} denies it"))
}

/// How often a read is tried again when the file changed while it was
/// read.
const STEADY_TRIES: usize = 5;

/// The file's bytes as one state of it. chook's own changes replace a
/// file whole (write and rename), so a read sees the old or the new
/// text; a program that writes into the file in place (a command the
/// model runs) could be caught halfway, so a read during which the
/// file's size or time changed is done again, a few times at most.
fn read_steady(abs: &Path) -> std::io::Result<Vec<u8>> {
  let stamp = |m: &std::fs::Metadata| (m.len(), m.modified().ok());
  let mut tries = 0;
  loop {
    let before = std::fs::metadata(abs)?;
    let bytes = std::fs::read(abs)?;
    let after = std::fs::metadata(abs)?;
    tries += 1;
    let steady =
      stamp(&before) == stamp(&after) && bytes.len() as u64 == after.len();
    if steady || tries >= STEADY_TRIES {
      return Ok(bytes);
    }
    std::thread::sleep(std::time::Duration::from_millis(10));
  }
}

/// `files/read`: the file's text and revision.
pub fn read(agent: &Agent, path: &str) -> Result<p::FileText> {
  read_in(&agent.sandbox, &|c, s| agent.decide(c, s), path)
}

/// [`read`] with the sandbox's paths and the permissions.
fn read_in(
  sandbox: &Sandbox,
  decide: Decide,
  path: &str,
) -> Result<p::FileText> {
  let target = sandbox
    .resolve(path, Intent::Read)
    .map_err(|e| anyhow!("{e}"))?;
  let located = sandbox.located(&target.abs);
  if sandbox.is_protected(&target.abs) {
    bail!("`{}` is one of chook's own files", located.shown);
  }
  let v = decide(Class::Read, &subject(&located));
  if let Some(why) = denied_by_rule(&v) {
    bail!("your permission {why} keeps `{}` closed", located.shown);
  }
  let size = target.meta.as_ref().map_or(0, |m| m.len());
  if size > LIMIT as u64 {
    bail!(
      "`{}` is too large for the editor ({:.1} MiB; at most {} MiB)",
      located.shown,
      size as f64 / (1024.0 * 1024.0),
      LIMIT / (1024 * 1024)
    );
  }
  let bytes = read_steady(&target.abs)
    .map_err(|e| anyhow!("cannot read `{}`: {e}", located.shown))?;
  if bytes.len() > LIMIT {
    bail!("`{}` is too large for the editor", located.shown);
  }
  // An Office document: its text, to read, not to save.
  if crate::office::maybe(&bytes)
    && let Some(format) = crate::office::detect(&located.shown, &bytes)
  {
    let name = crate::attach::clean_name(&located.shown);
    let c = crate::office::convert(&name, &bytes)?;
    return Ok(p::FileText {
      path: located.shown,
      text: c.with_banner(&name),
      revision: revision(&bytes),
      size: bytes.len() as u64,
      crlf: false,
      editable: false,
      not_editable: Some(crate::office::edit_note(format)),
    });
  }
  let text =
    text_of(&bytes).map_err(|e| anyhow!("`{}`: {e}", located.shown))?;
  let not_editable = not_editable(sandbox, decide, &located.shown);
  Ok(p::FileText {
    path: located.shown,
    text,
    revision: revision(&bytes),
    size: bytes.len() as u64,
    crlf: tools::uses_crlf(&bytes),
    editable: not_editable.is_none(),
    not_editable,
  })
}

/// What `files/read` needs, apart from the session's task, so that the
/// user can open files while a turn runs: a copy of the sandbox's paths
/// (the same folders, secrets, chook's own files and read-only folders;
/// see `Sandbox::paths_view`) and the agent's permissions as they are
/// now (rules the user added in the session included). Reading takes
/// nothing the turn holds.
pub struct Viewer {
  sandbox: Sandbox,
  modes: ModeSwitch,
}

impl Viewer {
  pub fn of(agent: &Agent) -> Viewer {
    Viewer {
      sandbox: agent.sandbox.paths_view(),
      modes: agent.mode_switch(),
    }
  }

  /// [`read`], from any thread.
  pub fn read(&self, path: &str) -> Result<p::FileText> {
    read_in(&self.sandbox, &|c, s| self.modes.decide(c, s), path)
  }
}

/// `files/write`: saves `text` when the file is still at `revision`;
/// otherwise writes nothing and answers with what is there now. The
/// earlier state goes into `rec` (with the conversation's id) under
/// `question`, when both are given. Also returns the paths that
/// question's checkpoint holds now, when the save went into it.
pub fn write(
  agent: &Agent,
  params: &p::FileWriteParams,
  rec: Option<(&Recorder, Option<&str>)>,
  question: Option<Question>,
) -> Result<(p::FileWritten, Vec<String>)> {
  let text = &params.text;
  if text.len() > LIMIT {
    bail!(
      "the text is too large to save ({} bytes; at most {} MiB)",
      text.len(),
      LIMIT / (1024 * 1024)
    );
  }
  if text.contains('\0') {
    bail!("the text contains a NUL character");
  }
  if agent.sandbox.access() != Access::ReadWrite {
    bail!("this session only reads files, so nothing can be saved");
  }
  let target = agent
    .sandbox
    .resolve(&params.path, Intent::Write)
    .map_err(|e| anyhow!("{e}"))?;
  let located = agent.sandbox.located(&target.abs);
  let shown = located.shown.clone();
  let now = match &target.meta {
    Some(_) => Some(
      std::fs::read(&target.abs)
        .map_err(|e| anyhow!("cannot read `{shown}`: {e}"))?,
    ),
    None => None,
  };
  // An Office document is shown converted; its text is not the file.
  if let Some(b) = now.as_deref()
    && crate::office::maybe(b)
    && let Some(format) = crate::office::detect(&shown, b)
  {
    bail!(
      "not saved: `{shown}` is {} that chook shows converted to text; \
       edit the original in {}",
      format.label(),
      format.app()
    );
  }
  let now_rev = revision(now.as_deref().unwrap_or_default());
  if now_rev != params.revision {
    let current = now.as_deref().map(|b| {
      text_of(b).unwrap_or_else(|_| String::from_utf8_lossy(b).into_owned())
    });
    let written = p::FileWritten {
      saved: false,
      path: shown,
      revision: now_rev,
      current: Some(current.unwrap_or_default()),
      checkpoint: None,
      note: None,
    };
    return Ok((written, Vec::new()));
  }
  let class = if now.is_some() {
    Class::Edit
  } else {
    Class::Write
  };
  let v = agent.decide(class, &subject(&located));
  if let Some(why) = denied_by_rule(&v) {
    bail!("not saved: your permission {why} does not allow changing `{shown}`");
  }
  // Kept under the conversation's latest question.
  let kept = match (rec, &question) {
    (Some((rec, conv)), Some(q)) if rec.enabled() => {
      rec.set_conversation(conv);
      rec.begin_turn(q.index, q.text);
      Some(rec)
    }
    _ => None,
  };
  agent.sandbox.set_decision(Some(Decision {
    decision: "allow".into(),
    rule: (v.policy == Policy::Allow)
      .then(|| v.rule.clone())
      .flatten(),
    source: "user (editor)".into(),
    answer: None,
  }));
  let call = ToolCall {
    id: "user-save".into(),
    name: "write_file".into(),
    arguments: json!({"path": params.path, "content": text}).to_string(),
  };
  let result = agent
    .sandbox
    .plan(&call)
    .map(|plan| agent.sandbox.apply(plan))
    .map_err(|e| e.to_string());
  let outcome = agent.sandbox.take_last_outcome();
  agent.sandbox.set_decision(None);
  let notice = agent.sandbox.take_checkpoint_notice();
  let files = kept.map(|r| r.end_turn()).unwrap_or_default();
  match (result, outcome) {
    (Ok(_), Some(Outcome::Approved)) => {}
    (Ok(message), _) | (Err(message), _) => bail!("not saved: {message}"),
  }
  let bytes = std::fs::read(&target.abs).unwrap_or_default();
  let checkpoint = match (&kept, &question, &notice) {
    (Some(_), Some(q), None) => Some(q.index as u64),
    _ => None,
  };
  let note = match (checkpoint, notice) {
    (_, Some(n)) => format!("Saved {shown}, but {n}."),
    (Some(_), None) => format!(
      "Saved {shown}. Undo changes on the last question (or /rewind) puts \
       it back."
    ),
    (None, None) => match (rec, question) {
      (Some((r, _)), _) if !r.enabled() => format!(
        "Saved {shown}. Checkpoints are switched off, so /rewind cannot put \
         it back."
      ),
      (_, None) => format!(
        "Saved {shown}. This conversation has no question yet, so /rewind \
         cannot put it back."
      ),
      _ => format!("Saved {shown}."),
    },
  };
  let written = p::FileWritten {
    saved: true,
    path: shown,
    revision: revision(&bytes),
    current: None,
    checkpoint,
    note: Some(note),
  };
  Ok((
    written,
    if checkpoint.is_some() {
      files
    } else {
      Vec::new()
    },
  ))
}
