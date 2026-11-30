//! What requests read while a long job holds the session's task.
//!
//! The session's task runs one job at a time, and a turn is one job: in
//! a long agent turn it holds the session for minutes. Reads must not
//! wait for that. So the task publishes a [`Live`] snapshot of what they
//! need: after every job, at the start of a turn, before each request to
//! the model and after each save. A snapshot is replaced whole under a
//! lock and never changed, so a read sees one consistent state: the
//! conversation as of the turn's last step, never half a change.
//!
//! The saved conversations are read from their files with the newest
//! states the saver was handed ([`crate::store::Saves`]), so a list
//! waits neither for the turn nor for the disk.
//!
//! The functions here compute the answers from such a snapshot; the
//! session's task uses the same ones for its own answers when it is idle,
//! so both give the same numbers.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};
use chook_protocol::{self as p, NoticeKind, SessionList};
use serde_json::Value;

use crate::checkpoints::Recorder;
use crate::client::Message;
use crate::context::archive::Archive;
use crate::context::{self as ctx};
use crate::store::{Conversation, Saves, Store};

/// What the context report needs besides the conversation; computed by
/// the session's task, which owns the agent.
#[derive(Debug, Clone, Default)]
pub(super) struct ContextInputs {
  pub model: String,
  /// The tools of the next request (none without file tools).
  pub tools: Option<Value>,
  /// What goes in front of the conversation's own system prompt: the
  /// agent's instructions with tools, the instruction files without.
  pub front: Option<String>,
  /// The parts of `front` the instruction files and the memory index
  /// take.
  pub instructions: Option<String>,
  pub memory: Option<String>,
  /// The provider's count of the last request's prompt.
  pub reported: Option<ctx::Reported>,
}

/// The session as reads see it while a long job runs.
pub(super) struct Live {
  pub conv: Conversation,
  pub context: ContextInputs,
  /// The conversation's archive, when the session has it open.
  pub archive: Option<Arc<Archive>>,
  /// Why file changes cannot be undone here, if they cannot.
  pub checkpoints_unavailable: Option<String>,
}

/// The request for the next round: `front` (the agent's instructions,
/// or the instruction files without tools) in front of the system
/// prompt; without tools, earlier tool calls go as plain text.
pub(super) fn request_of(
  conv: &Conversation,
  with_tools: bool,
  front: Option<&str>,
) -> Vec<Message> {
  let mut request = if with_tools {
    conv.request()
  } else {
    conv.request_without_tools()
  };
  if let Some(text) = front {
    match request.first_mut() {
      Some(first) if first.role == "system" => {
        first.content = format!("{text}\n\n{}", first.content);
      }
      _ => request.insert(0, Message::new("system", text)),
    }
  }
  request
}

/// The system prompt of the next request: `front` before the
/// conversation's own.
pub(super) fn system_text_of(
  front: Option<String>,
  own: Option<&String>,
) -> Option<String> {
  match (front, own) {
    (Some(f), Some(own)) => Some(format!("{f}\n\n{own}")),
    (Some(f), None) => Some(f),
    (None, own) => own.cloned(),
  }
}

/// chook's estimate of the next request: (the system prompt and the
/// tools, everything).
pub(super) fn estimate_of(
  model: &str,
  tools: Option<&Value>,
  system: Option<&str>,
  conv: &Conversation,
) -> (u64, u64) {
  let vision = crate::models::info(model).vision != Some(false);
  let system = system
    .map(|t| ctx::estimate_message(&Message::new("system", t), model, vision))
    .unwrap_or(0);
  let fixed = system + ctx::estimate_tools(tools);
  (fixed, fixed + ctx::conversation_tokens(conv, model))
}

/// Tokens the next request takes (`estimate` scaled by the provider's
/// last count), and whether that rests on the provider's count.
pub(super) fn used_of(
  estimate: u64,
  reported: Option<&ctx::Reported>,
  compactions: usize,
) -> (u64, bool) {
  let exact = reported.is_some_and(|r| r.compactions == compactions);
  (ctx::calibrated(estimate, reported, compactions), exact)
}

/// What fills the context window (`session/context`), from `c` and the
/// conversation.
pub(super) fn report_of(
  c: &ContextInputs,
  conv: &Conversation,
  archive: Option<&Arc<Archive>>,
  history: Option<&ctx::history::History>,
) -> p::ContextReport {
  let s = ctx::settings();
  let tools = c.tools.as_ref();
  let request = request_of(conv, tools.is_some(), c.front.as_deref());
  let est =
    |t: &Option<String>| t.as_deref().map(ctx::estimate_text).unwrap_or(0);
  let summary = conv.compaction().and_then(|c| c.summary.clone());
  let mut b = ctx::Breakdown::of(
    &request,
    tools,
    &c.model,
    est(&c.instructions),
    est(&c.memory),
    summary.as_deref(),
  );
  let recalled: u64 = conv
    .sent()
    .iter()
    .filter_map(|e| e.recalled.as_ref())
    .map(|r| ctx::estimate_text(&r.text))
    .sum();
  b.recalled = recalled;
  b.messages = b.messages.saturating_sub(recalled);
  let part = |name: &str, tokens: u64| p::ContextPart {
    name: name.to_string(),
    tokens,
  };
  let parts = vec![
    part("system prompt", b.system),
    part("instructions", b.instructions),
    part("memory index", b.memory),
    part("tools", b.tools),
    part("summary", b.summary),
    part("messages", b.messages),
    part("tool results", b.tool_results),
    part("attachments", b.attachments),
    part("recalled", b.recalled),
  ];
  let system = system_text_of(c.front.clone(), conv.system.as_ref());
  let (_, estimate) = estimate_of(&c.model, tools, system.as_deref(), conv);
  let n = conv.compactions.len();
  let (used, reported) = used_of(estimate, c.reported.as_ref(), n);
  let compacted = conv.compaction().cloned();
  let archive = compacted.as_ref().and(archive);
  let left_out = compacted
    .as_ref()
    .map(|c| c.upto + c.elided.iter().filter(|&&i| i >= c.upto).count())
    .unwrap_or(0);
  p::ContextReport {
    model: c.model.clone(),
    window: crate::models::info(&c.model).context,
    used,
    reported,
    parts,
    compactions: n as u32,
    summary: compacted.and_then(|c| c.summary),
    archived_messages: left_out as u64,
    archived_passages: archive.map(|a| a.len() as u64).unwrap_or(0),
    meaning: archive.is_some_and(|a| a.meaning()),
    auto_compact: s.auto_compact,
    threshold: s.threshold,
    auto_recall: s.auto_recall,
    compact_model: s.compact_model,
    history: history.map_or("off", |h| h.mode().name()).to_string(),
    history_recall: history.is_some() && s.history_recall,
    during_turn: false,
  }
}

/// Every question of the conversation, with what its turn changed
/// (`session/checkpoints`).
pub(super) fn checkpoints_of(
  conv: &Conversation,
  rec: Option<&Arc<Recorder>>,
  unavailable: Option<String>,
) -> p::CheckpointList {
  let records = rec.map(|r| r.turns()).unwrap_or_default();
  let mut turns = Vec::new();
  for (i, e) in conv.messages.iter().enumerate() {
    if e.role != "user" {
      continue;
    }
    let number = turns.len() as u32 + 1;
    let record = records.iter().find(|r| r.turn == i);
    turns.push(crate::proto::checkpoint_turn(i, number, &e.content, record));
  }
  p::CheckpointList {
    turns,
    unavailable,
    bytes: rec.map(|r| r.used()).unwrap_or(0),
    limit: rec.map(|r| r.limit()).unwrap_or(0),
  }
}

/// Checks a rewind: the message it goes back to, and whether it takes
/// the files and the conversation back.
pub(super) fn rewind_target(
  conv: &Conversation,
  params: &p::RewindParams,
  unavailable: Option<&str>,
) -> Result<(usize, bool, bool)> {
  let turn = usize::try_from(params.turn).unwrap_or(usize::MAX);
  if conv.messages.get(turn).is_none_or(|e| e.role != "user") {
    bail!(
      "there is no question {} in this conversation; session/checkpoints \
       lists them",
      params.turn
    );
  }
  let files = params.scope != p::RewindScope::Conversation;
  let conversation = params.scope != p::RewindScope::Files;
  if files && let Some(why) = unavailable {
    bail!("file changes cannot be undone: {why}");
  }
  Ok((turn, files, conversation))
}

/// What rewinding the files to before message `turn` would do, without
/// doing it (a dry run).
pub(super) fn preview(
  rec: &Recorder,
  turn: usize,
) -> crate::checkpoints::Report {
  use crate::checkpoints::Outcome;
  let plan = rec.plan(turn);
  crate::checkpoints::Report {
    applied: false,
    steps: plan
      .steps
      .into_iter()
      .map(|s| {
        let o = match &s.conflict {
          Some(why) => Outcome::Conflict(why.clone()),
          None => Outcome::Done,
        };
        (s, o)
      })
      .collect(),
    merges: plan.merges,
    unrecorded: plan.unrecorded,
  }
}

/// A dry run of a rewind from a snapshot (`session/rewind` with
/// `dry_run` while a turn runs).
pub(super) fn rewind_preview(
  live: &Live,
  rec: Option<&Arc<Recorder>>,
  params: &p::RewindParams,
) -> Result<p::Rewound> {
  let unavailable = live.checkpoints_unavailable.as_deref();
  let (turn, files, _) = rewind_target(&live.conv, params, unavailable)?;
  let mut out = p::Rewound {
    turn: params.turn,
    dry_run: true,
    ..p::Rewound::default()
  };
  if files && let Some(rec) = rec {
    let report = preview(rec, turn);
    crate::proto::rewound_files(&mut out, &report);
    out.applied = report.applied;
  }
  out.messages = live.conv.messages.len() as u64;
  rewind_notices(&mut out, false);
  Ok(out)
}

/// The notices of a rewind: why nothing changed (`stopped`), merges
/// chook does not undo, files it kept no earlier state of.
pub(super) fn rewind_notices(out: &mut p::Rewound, stopped: bool) {
  let note = |kind, text: String| p::NoticeLine { kind, text };
  if stopped {
    out.notices.push(note(
      NoticeKind::Warning,
      format!(
        "nothing was changed: {} changed by something else since chook \
         changed {}",
        if out.conflicts == 1 {
          "1 file was".to_string()
        } else {
          format!("{} files were", out.conflicts)
        },
        if out.conflicts == 1 { "it" } else { "them" }
      ),
    ));
  }
  let merges: Vec<_> = out
    .merges
    .iter()
    .map(|m| {
      note(
        NoticeKind::Note,
        format!(
          "the work of helper {} was merged as commit {}; chook does not \
           undo merges, run `{}` to revert it",
          m.helper,
          m.commit.get(..10).unwrap_or(&m.commit),
          m.revert
        ),
      )
    })
    .collect();
  out.notices.extend(merges);
  if !out.unrecorded.is_empty() {
    let one = out.unrecorded.len() == 1;
    out.notices.push(note(
      NoticeKind::Warning,
      format!(
        "chook did not keep the earlier state of {}, so {} as {}",
        out.unrecorded.join(", "),
        if one { "it stays" } else { "they stay" },
        if one { "it is" } else { "they are" }
      ),
    ));
  }
}

/// The saved conversations, newest first (`session/list`): the files,
/// with the newest states handed to the saver in place of what is on
/// disk, and `renamed` (the current conversation's id and a name given
/// during a turn, not saved yet). Waits for neither the disk nor a turn.
pub(super) fn list_saved(
  root: Option<&Path>,
  saves: Option<&Saves>,
  renamed: Option<(String, String)>,
) -> Result<SessionList> {
  let Some(root) = root else {
    return Ok(SessionList::default());
  };
  let mut newer = saves.map(Saves::summaries).unwrap_or_default();
  if let Some((id, title)) = renamed
    && let Some(s) = newer.get_mut(&id)
  {
    s.title = title;
  }
  Ok(SessionList {
    sessions: Store::new(root)
      .list_with(&newer)?
      .iter()
      .map(crate::proto::session_summary)
      .collect(),
  })
}

/// Deletes the saved conversation `id` (`session/delete`), which is not
/// `current`, after its last state handed to the saver is written.
pub(super) fn delete_saved(
  root: Option<&Path>,
  saves: Option<&Saves>,
  current: Option<&str>,
  id: &str,
) -> Result<p::SessionDeleted> {
  let Some(root) = root else {
    bail!("this system has no data folder for conversations");
  };
  if current == Some(id) {
    bail!(
      "`{id}` is the conversation of this session; start or resume \
       another one first"
    );
  }
  if let Some(s) = saves {
    s.flush_id(id);
  }
  let d = Store::new(root).delete(id)?;
  if let Some(s) = saves {
    s.forget(id);
  }
  Ok(p::SessionDeleted {
    id: id.to_string(),
    title: d.title,
    archive: d.archive,
    documents: d.documents,
    history: d.history,
    checkpoints: d.checkpoints,
  })
}
