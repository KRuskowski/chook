//! Conversions between chook's own types and those of the protocol.

use chook_protocol as p;

use crate::effort::Effort;
use crate::models::{Info, Price, Tier};
use crate::permissions::Mode;
use crate::workspace::State;

impl From<Effort> for p::Effort {
  fn from(e: Effort) -> p::Effort {
    match e {
      Effort::Low => p::Effort::Low,
      Effort::Medium => p::Effort::Medium,
      Effort::High => p::Effort::High,
      Effort::XHigh => p::Effort::Xhigh,
      Effort::Max => p::Effort::Max,
    }
  }
}

impl From<p::Effort> for Effort {
  fn from(e: p::Effort) -> Effort {
    match e {
      p::Effort::Low => Effort::Low,
      p::Effort::Medium => Effort::Medium,
      p::Effort::High => Effort::High,
      p::Effort::Xhigh => Effort::XHigh,
      p::Effort::Max => Effort::Max,
    }
  }
}

impl From<Mode> for p::Mode {
  fn from(m: Mode) -> p::Mode {
    match m {
      Mode::Chat => p::Mode::Chat,
      Mode::Plan => p::Mode::Plan,
      Mode::Ask => p::Mode::Ask,
      Mode::AutoEdit => p::Mode::AutoEdit,
      Mode::Yolo => p::Mode::Yolo,
    }
  }
}

impl From<p::Mode> for Mode {
  fn from(m: p::Mode) -> Mode {
    match m {
      p::Mode::Chat => Mode::Chat,
      p::Mode::Plan => Mode::Plan,
      p::Mode::Ask => Mode::Ask,
      p::Mode::AutoEdit => Mode::AutoEdit,
      p::Mode::Yolo => Mode::Yolo,
    }
  }
}

impl From<Tier> for p::Tier {
  fn from(t: Tier) -> p::Tier {
    match t {
      Tier::Light => p::Tier::Light,
      Tier::Standard => p::Tier::Standard,
      Tier::Frontier => p::Tier::Frontier,
    }
  }
}

impl From<p::Tier> for Tier {
  fn from(t: p::Tier) -> Tier {
    match t {
      p::Tier::Light => Tier::Light,
      p::Tier::Standard => Tier::Standard,
      p::Tier::Frontier => Tier::Frontier,
    }
  }
}

impl From<Price> for p::Price {
  fn from(price: Price) -> p::Price {
    p::Price {
      input: price.input,
      output: price.output,
    }
  }
}

impl From<State> for p::HelperState {
  fn from(s: State) -> p::HelperState {
    match s {
      State::Created => p::HelperState::Created,
      State::Queued => p::HelperState::Queued,
      State::Running => p::HelperState::Running,
      State::Done => p::HelperState::Done,
      State::Failed => p::HelperState::Failed,
      State::Timeout => p::HelperState::Timeout,
      State::Interrupted => p::HelperState::Interrupted,
      State::Merged => p::HelperState::Merged,
      State::Dropped => p::HelperState::Dropped,
    }
  }
}

/// What chook knows about the model `id`, for lists.
pub fn model_info(id: &str, current: bool) -> p::ModelInfo {
  let info: Info = crate::models::info(id);
  p::ModelInfo {
    id: id.to_string(),
    tier: info.tier.map(Into::into),
    levels: info.levels.iter().map(|&l| l.into()).collect(),
    default_level: info.default.map(Into::into),
    start_level: info.start_level().map(Into::into),
    price: info.price.map(Into::into),
    vision: info.vision,
    context: info.context,
    current,
    recommended: false,
  }
}

/// The protocol's form of a saved conversation.
/// The messages of a conversation as `session/history` sends them: tool
/// calls with the titles of the terminal's lines, tool results cut to
/// their one-line summary.
pub fn history(conv: &crate::store::Conversation) -> p::History {
  use std::collections::HashMap;
  let mut tool_names: HashMap<&str, &str> = HashMap::new();
  let mut messages = Vec::new();
  let elided: &[usize] = conv
    .compaction()
    .map(|c| c.elided.as_slice())
    .unwrap_or(&[]);
  for (i, e) in conv.messages.iter().enumerate() {
    let role = match e.role.as_str() {
      "user" => p::HistoryRole::User,
      "assistant" => p::HistoryRole::Assistant,
      "tool" => p::HistoryRole::Tool,
      _ => continue,
    };
    let calls: Vec<p::HistoryToolCall> = e
      .tool_calls
      .iter()
      .flatten()
      .map(|c| {
        tool_names.insert(&c.id, &c.name);
        p::HistoryToolCall {
          id: c.id.clone(),
          name: c.name.clone(),
          title: crate::agent::describe(c, None),
        }
      })
      .collect();
    let text = if role == p::HistoryRole::Tool {
      let name = e
        .tool_call_id
        .as_deref()
        .and_then(|id| tool_names.get(id))
        .copied()
        .unwrap_or("");
      crate::agent::result_summary(name, &e.content)
        .unwrap_or_else(|| crate::engine::preview(&e.content, 160))
    } else {
      e.content.clone()
    };
    let vision = crate::models::info(&conv.model).vision != Some(false);
    messages.push(p::HistoryMessage {
      role,
      text,
      model: e.model.clone(),
      interrupted: e.interrupted,
      tool_calls: calls,
      tool_call_id: e.tool_call_id.clone(),
      is_error: e.is_error,
      attachments: e
        .attachments
        .iter()
        .map(|a| a.info(&conv.model, vision, true))
        .collect(),
      elided: elided.contains(&i),
      recalled: e
        .recalled
        .iter()
        .flat_map(|r| &r.messages)
        .map(|&n| n as u64)
        .collect(),
    });
  }
  p::History {
    id: conv.id.clone(),
    title: (!conv.messages.is_empty()).then(|| conv.title()),
    messages,
    compactions: conv
      .compactions
      .iter()
      .map(|c| p::HistoryCompaction {
        at: c.upto as u64,
        summary: c.summary.clone(),
        reason: c.reason.into(),
        created: c.created.to_rfc3339(),
        tokens_before: c.tokens_before,
        tokens_after: c.tokens_after,
      })
      .collect(),
    tasks: conv.tasks.clone(),
  }
}

impl From<crate::store::CompactReason> for p::CompactReason {
  fn from(r: crate::store::CompactReason) -> p::CompactReason {
    use crate::store::CompactReason as R;
    match r {
      R::Manual => p::CompactReason::Manual,
      R::Auto => p::CompactReason::Auto,
      R::Overflow => p::CompactReason::Overflow,
    }
  }
}

/// A question of the conversation (message `turn`, the `number`th) with
/// what its turn changed.
pub fn checkpoint_turn(
  turn: usize,
  number: u32,
  question: &str,
  record: Option<&crate::checkpoints::TurnRecord>,
) -> p::CheckpointTurn {
  use crate::checkpoints::State;
  let preview = question.split_whitespace().collect::<Vec<_>>().join(" ");
  let preview = match preview.char_indices().nth(120) {
    Some((i, _)) => format!("{}…", &preview[..i]),
    None => preview,
  };
  let files = record
    .map(|r| {
      r.paths
        .iter()
        .map(|f| p::CheckpointFile {
          path: f.shown.clone(),
          change: match (&f.before, &f.after) {
            (State::Missing, State::File { .. }) => p::FileChange::Created,
            (State::File { .. }, State::Missing) => p::FileChange::Deleted,
            (State::File { .. }, State::File { .. }) => p::FileChange::Modified,
            (State::Missing, State::Dir) => p::FileChange::FolderCreated,
            (State::Dir, State::Missing) => p::FileChange::FolderDeleted,
            _ => p::FileChange::Other,
          },
          note: f.note.clone(),
        })
        .collect()
    })
    .unwrap_or_default();
  p::CheckpointTurn {
    turn: turn as u64,
    number,
    question: preview,
    time: record.map(|r| r.time.to_rfc3339()),
    files,
    merges: record
      .map(|r| r.merges.iter().map(merge).collect())
      .unwrap_or_default(),
    unrecorded: record.map(|r| r.unrecorded.clone()).unwrap_or_default(),
  }
}

fn merge(m: &crate::checkpoints::MergeRecord) -> p::CheckpointMerge {
  p::CheckpointMerge {
    helper: m.helper.clone(),
    repo: m.repo.clone(),
    commit: m.commit.clone(),
    revert: m.revert_command(),
  }
}

/// Fills in the files, merges and conflicts of a rewind.
pub fn rewound_files(
  out: &mut p::Rewound,
  report: &crate::checkpoints::Report,
) {
  use crate::checkpoints::{Action, Outcome};
  for (step, outcome) in &report.steps {
    let (outcome, detail) = match outcome {
      Outcome::Done => (p::RewindOutcome::Done, step.conflict.clone()),
      Outcome::Conflict(why) => (p::RewindOutcome::Conflict, Some(why.clone())),
      Outcome::Failed(why) => (p::RewindOutcome::Failed, Some(why.clone())),
    };
    if step.conflict.is_some() {
      out.conflicts += 1;
    }
    out.files.push(p::RewoundFile {
      path: step.shown.clone(),
      action: match step.action() {
        Action::Restore => p::RewindAction::Restore,
        Action::Recreate => p::RewindAction::Recreate,
        Action::Remove => p::RewindAction::Remove,
        Action::RemoveFolder => p::RewindAction::RemoveFolder,
        Action::RecreateFolder => p::RewindAction::RecreateFolder,
        Action::Nothing => p::RewindAction::Nothing,
      },
      outcome,
      detail,
    });
  }
  out.merges = report.merges.iter().map(merge).collect();
  out.unrecorded = report.unrecorded.clone();
}

/// The protocol's form of what a compaction did.
pub fn compacted(o: &crate::context::compact::Outcome) -> p::Compacted {
  let c = &o.compaction;
  p::Compacted {
    reason: c.reason.into(),
    tokens_before: c.tokens_before,
    tokens_after: c.tokens_after,
    summarized: o.summarized as u64,
    elided: o.elided as u64,
    at: c.upto as u64,
    archived: o.archived as u64,
    summary: c.summary.clone(),
    model: c.model.clone(),
    note: o.note.clone(),
  }
}

pub fn session_summary(s: &crate::store::Summary) -> p::SessionSummary {
  p::SessionSummary {
    id: s.id.clone(),
    title: s.title.clone(),
    updated: s.updated.to_rfc3339(),
    model: s.model.clone(),
    provider: s.provider.clone(),
    messages: s.messages as u64,
    root: s.root.clone(),
  }
}

/// Back from the protocol's form, for clients that use chook's own
/// formatting (`2 h ago · model · ...`).
pub fn summary_of(s: &p::SessionSummary) -> crate::store::Summary {
  let updated = chrono::DateTime::parse_from_rfc3339(&s.updated)
    .map(|d| d.with_timezone(&chrono::Local))
    .unwrap_or_else(|_| chrono::Local::now());
  crate::store::Summary {
    id: s.id.clone(),
    title: s.title.clone(),
    updated,
    model: s.model.clone(),
    provider: s.provider.clone(),
    messages: s.messages as usize,
    root: s.root.clone(),
  }
}

// The memory.

impl From<crate::memory::RegionKind> for p::MemoryRegionKind {
  fn from(k: crate::memory::RegionKind) -> p::MemoryRegionKind {
    use crate::memory::RegionKind as R;
    match k {
      R::Global => p::MemoryRegionKind::Global,
      R::Project => p::MemoryRegionKind::Project,
      R::Workspace => p::MemoryRegionKind::Workspace,
      R::Agent => p::MemoryRegionKind::Agent,
    }
  }
}

impl From<p::MemoryRegionKind> for crate::memory::RegionKind {
  fn from(k: p::MemoryRegionKind) -> crate::memory::RegionKind {
    use crate::memory::RegionKind as R;
    match k {
      p::MemoryRegionKind::Global => R::Global,
      p::MemoryRegionKind::Project => R::Project,
      p::MemoryRegionKind::Workspace => R::Workspace,
      p::MemoryRegionKind::Agent => R::Agent,
    }
  }
}

impl From<crate::memory::Kind> for p::MemoryKind {
  fn from(k: crate::memory::Kind) -> p::MemoryKind {
    use crate::memory::Kind as K;
    match k {
      K::User => p::MemoryKind::User,
      K::Feedback => p::MemoryKind::Feedback,
      K::Project => p::MemoryKind::Project,
      K::Reference => p::MemoryKind::Reference,
      K::Note => p::MemoryKind::Note,
      K::Reminder => p::MemoryKind::Reminder,
    }
  }
}

impl From<p::MemoryKind> for crate::memory::Kind {
  fn from(k: p::MemoryKind) -> crate::memory::Kind {
    use crate::memory::Kind as K;
    match k {
      p::MemoryKind::User => K::User,
      p::MemoryKind::Feedback => K::Feedback,
      p::MemoryKind::Project => K::Project,
      p::MemoryKind::Reference => K::Reference,
      p::MemoryKind::Note => K::Note,
      p::MemoryKind::Reminder => K::Reminder,
    }
  }
}

impl From<crate::memory::Via> for p::MemoryVia {
  fn from(v: crate::memory::Via) -> p::MemoryVia {
    use crate::memory::Via as V;
    match v {
      V::Text => p::MemoryVia::Text,
      V::Entity => p::MemoryVia::Entity,
      V::Link => p::MemoryVia::Link,
      V::Top => p::MemoryVia::Top,
      V::Meaning => p::MemoryVia::Meaning,
    }
  }
}

/// Seconds since the epoch as RFC 3339.
fn rfc3339(ts: i64) -> String {
  chrono::DateTime::from_timestamp(ts, 0)
    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    .unwrap_or_default()
}

pub fn memory_fact(f: &crate::memory::Fact) -> p::MemoryFact {
  p::MemoryFact {
    name: f.name.clone(),
    kind: f.kind.into(),
    region: f.region.into(),
    layer: format!("{:x}", f.row.region),
    region_label: f.region_label.clone(),
    description: f.description.clone(),
    importance: f.importance,
    source: f.source.clone(),
    created: rfc3339(f.created_at),
    updated: rfc3339(f.updated_at),
    last_used: f.last_used_at.map(rfc3339),
    use_count: u64::try_from(f.use_count).unwrap_or(0),
    superseded: f.superseded_by.is_some(),
    reminder: f.reminder.as_ref().map(|r| p::MemoryReminder {
      trigger: r.trigger.as_ref().map(|t| t.spec()),
      when: r.trigger.as_ref().map(|t| t.describe()),
      done: r.done_at.map(rfc3339),
    }),
    links: None,
  }
}

/// Why `memory/list` found a fact for its query.
pub fn memory_found(f: Option<&crate::memory::Found>) -> p::MemoryFound {
  match f {
    Some(f) => p::MemoryFound {
      score: f.score,
      via: f.via.into(),
      reasons: f.reasons.clone(),
      matched: f.matched.clone(),
    },
    None => p::MemoryFound {
      score: 0.0,
      via: p::MemoryVia::Text,
      reasons: Vec::new(),
      matched: Vec::new(),
    },
  }
}

pub fn memory_facets(f: &crate::memory::Facets) -> p::MemoryFacets {
  let count = |key: String, label: String, n: usize| p::MemoryCount {
    key,
    label,
    count: n as u64,
  };
  p::MemoryFacets {
    total: f.total as u64,
    layers: f
      .layers
      .iter()
      .map(|(id, label, n)| count(format!("{id:x}"), label.clone(), *n))
      .collect(),
    kinds: f
      .kinds
      .iter()
      .map(|(k, n)| count(k.as_str().into(), k.as_str().into(), *n))
      .collect(),
    importance: f.importance.iter().map(|n| *n as u64).collect(),
    open_reminders: f.open_reminders as u64,
    due_reminders: f.due_reminders as u64,
    changed_week: f.changed_week as u64,
    about: f
      .about
      .iter()
      .map(|(e, n)| {
        let label = e.split_once(':').map_or(e.as_str(), |(_, k)| k);
        count(e.clone(), label.to_string(), *n)
      })
      .collect(),
  }
}

pub fn memory_details(d: &crate::memory::FactDetails) -> p::MemoryFactDetails {
  let links = |list: &[(crate::memory::Rel, String)]| -> Vec<p::MemoryLink> {
    list
      .iter()
      .map(|(rel, name)| p::MemoryLink {
        rel: rel.as_str().to_string(),
        name: name.clone(),
      })
      .collect()
  };
  p::MemoryFactDetails {
    fact: memory_fact(&d.fact),
    body: d.fact.body.clone(),
    links_out: links(&d.links_out),
    links_in: links(&d.links_in),
    about: d.about.iter().map(|e| e.to_string()).collect(),
    dangling: d.dangling.clone(),
    superseded_by: d.superseded_by.as_ref().map(|(n, _)| n.clone()),
    superseded_reason: d.superseded_by.as_ref().and_then(|(_, r)| r.clone()),
  }
}

pub fn memory_recalled(r: &crate::memory::Recalled) -> p::MemoryRecalled {
  p::MemoryRecalled {
    fact: memory_fact(&r.fact),
    score: r.score,
    via: r.via.into(),
    reasons: r.reasons.clone(),
    matched: r.matched.clone(),
  }
}

pub fn memory_layer(l: &crate::memory::LayerStats) -> p::MemoryLayer {
  p::MemoryLayer {
    id: format!("{:x}", l.id),
    kind: l.kind.into(),
    label: l.label.clone(),
    path: l.path.clone(),
    facts: l.facts as u64,
    superseded: l.superseded as u64,
    open_reminders: l.open_reminders as u64,
    bytes: l.bytes,
    oldest: l.oldest.map(rfc3339),
    newest: l.newest.map(rfc3339),
    vectors: l.vectors as u64,
    missing_vectors: l.missing_vectors as u64,
    writable: l.writable,
    helper: l.helper,
  }
}

/// A layer as `memory/list` names it.
pub fn memory_region(l: &crate::memory::LayerStats) -> p::MemoryRegion {
  p::MemoryRegion {
    kind: l.kind.into(),
    label: l.label.clone(),
    facts: (l.facts + l.superseded) as u64,
    writable: l.writable,
    id: format!("{:x}", l.id),
    helper: l.helper,
  }
}

pub fn memory_bulk(b: &crate::memory::Bulk) -> p::MemoryBulkResult {
  p::MemoryBulkResult {
    done: b.done.iter().map(memory_fact).collect(),
    failed: b
      .failed
      .iter()
      .map(|(name, error)| p::MemoryFailure {
        name: name.clone(),
        error: error.clone(),
      })
      .collect(),
  }
}

pub fn memory_graph(g: &crate::memory::Graph) -> p::MemoryGraph {
  p::MemoryGraph {
    nodes: g
      .nodes
      .iter()
      .map(|n| p::MemoryGraphNode {
        key: n.key.clone(),
        label: n.label.clone(),
        fact: n.fact.as_ref().map(memory_fact),
      })
      .collect(),
    edges: g
      .edges
      .iter()
      .map(|e| p::MemoryGraphEdge {
        from: e.from as u32,
        to: e.to as u32,
        rel: e.rel.as_str().to_string(),
      })
      .collect(),
    left_out: g.left_out as u64,
  }
}

/// A layer id as the protocol writes it (hex).
pub fn parse_layer_id(id: &str) -> anyhow::Result<i64> {
  i64::from_str_radix(id.trim(), 16)
    .map_err(|_| anyhow::anyhow!("`{id}` is not a layer id"))
}

pub fn memory_remembered(r: &crate::memory::Remembered) -> p::MemoryRemembered {
  p::MemoryRemembered {
    fact: memory_fact(&r.fact),
    created: r.created,
    links: r.links.clone(),
    dangling: r.dangling.clone(),
    also_in: r.also_in.clone(),
    similar: r.similar.iter().map(|(n, _)| n.clone()).collect(),
  }
}

/// A workspace for `workspaces/list` and `workspaces/get` (`get` adds the
/// files and the final answer).
pub fn workspace_info(
  d: &crate::supervisor::Details,
  this_session: bool,
  get: bool,
) -> p::WorkspaceInfo {
  let m = &d.info.meta;
  let time = |t: &chrono::DateTime<chrono::Local>| {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
  };
  let repos: Vec<p::WorkspaceRepo> = d
    .repo_status
    .iter()
    .map(|r| p::WorkspaceRepo {
      name: r.name.clone(),
      source: r.source.display().to_string(),
      path: r.path.display().to_string(),
      base_commit: r.base_commit.clone(),
      base_branch: r.base_branch.clone(),
      into: r.into.clone(),
      ahead: r.ahead,
      behind: r.behind,
      files_changed: r.files_changed.map(|n| n as u64),
      added: r.added.map(|n| n as u64),
      removed: r.removed.map(|n| n as u64),
      merged_commit: r.merged.clone(),
      shared: r.shared,
      files: r
        .files
        .iter()
        .map(|f| p::WorkspaceFile {
          path: f.path.clone(),
          added: f.added.map(|n| n as u64),
          removed: f.removed.map(|n| n as u64),
        })
        .collect(),
    })
    .collect();
  let sum = |f: fn(&p::WorkspaceRepo) -> Option<u64>| -> Option<u64> {
    repos
      .iter()
      .filter(|r| !r.shared)
      .map(f)
      .sum::<Option<u64>>()
  };
  let files_changed =
    sum(|r| r.files_changed).or(m.files_changed.map(|n| n as u64));
  let added = sum(|r| r.added);
  let removed = sum(|r| r.removed);
  p::WorkspaceInfo {
    name: m.name.clone(),
    short_name: m.short_name.clone(),
    state: m.state.into(),
    task: m.task.clone(),
    last_task: m.last_task.clone(),
    model: m.model.clone(),
    branch: m.branch.clone(),
    session: m.session.clone(),
    this_session,
    live: d.live,
    created: time(&m.created),
    updated: m.updated.as_ref().map(time),
    started: m.started.as_ref().map(time),
    finished: m.finished.as_ref().map(time),
    elapsed_secs: d.info.elapsed_secs,
    disk_bytes: d.disk_bytes,
    disk_pending: d.disk_pending,
    stale: false,
    path: Some(d.info.path.display().to_string()),
    multi: m.multi(),
    repos,
    files_changed,
    added,
    removed,
    error: m.error.clone(),
    summary: if get { m.summary.clone() } else { None },
    adopted: m.adopted,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn efforts_and_modes_round_trip() {
    for e in Effort::ALL {
      assert_eq!(Effort::from(p::Effort::from(e)), e);
    }
    for m in Mode::ALL {
      assert_eq!(Mode::from(p::Mode::from(m)), m);
      // The same names on the wire as on the command line.
      assert_eq!(
        serde_json::to_value(p::Mode::from(m)).unwrap(),
        serde_json::json!(m.name())
      );
    }
  }

  #[test]
  fn history_carries_the_attachments() {
    use crate::store::{Conversation, Entry};
    let mut conv = Conversation::new("acme", "claude-opus-5-5", None);
    let image = crate::attach::from_bytes(
      "shot.png",
      &crate::attach::samples::png(300, 150),
    )
    .unwrap();
    conv
      .messages
      .push(Entry::user_with("what is this?", vec![image.clone()]));
    conv.messages.push(Entry::assistant(
      "a gradient",
      "claude-opus-5-5",
      false,
    ));
    let h = history(&conv);
    assert_eq!(h.messages.len(), 2);
    let a = &h.messages[0].attachments[0];
    assert_eq!(a.name, "shot.png");
    assert_eq!(a.kind, p::AttachmentKind::Image);
    assert_eq!((a.width, a.height), (Some(300), Some(150)));
    assert_eq!(a.tokens, 11 * 6);
    assert!(a.thumbnail.is_some() && a.data.is_some());
    assert!(h.messages[1].attachments.is_empty());
    // On the wire, messages without files carry no `attachments`.
    let v = serde_json::to_value(&h.messages[1]).unwrap();
    assert!(v.get("attachments").is_none(), "{v}");
  }

  #[test]
  fn summaries_round_trip() {
    let s = crate::store::Summary {
      id: "2026-01-01_10-00-00".into(),
      title: "t".into(),
      updated: chrono::Local::now(),
      model: "m".into(),
      provider: "p".into(),
      messages: 3,
      root: Some("/x".into()),
    };
    let back = summary_of(&session_summary(&s));
    assert_eq!(back.id, s.id);
    assert_eq!(back.messages, 3);
    assert_eq!(back.updated.timestamp(), s.updated.timestamp());
  }
}
