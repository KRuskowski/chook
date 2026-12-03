//! A conversation as the window shows it: a list of entries built from
//! the engine's events. The main session and every helper tab have one.
//!
//! Entries keep a stable id and a revision, so the view rebuilds only the
//! cards that changed and patches a streaming answer in place.

use chook_protocol::{
  ApprovalRequest, Attachment, Compacted, Decision, Event, HelperQuestion,
  HistoryCompaction, HistoryMessage, HistoryRole, NoticeKind, Outcome,
  QuestionEnd, TaskItem, TaskState, TurnOutcome, TurnSummary, Usage, WebPage,
  WebResult,
};

/// What a web call got, for its card (see docs/web.md).
#[derive(Debug, Clone, PartialEq)]
pub enum Web {
  /// A page `web_fetch` read.
  Page(WebPage),
  /// A search, by `web_search` or by the provider.
  Search {
    query: String,
    via: String,
    results: Vec<WebResult>,
    error: Option<String>,
  },
}

/// Where a line of work stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
  /// The model is still writing the call.
  Preparing,
  Running,
  Done,
  Failed,
  Skipped,
}

impl From<Outcome> for ToolState {
  fn from(o: Outcome) -> ToolState {
    match o {
      Outcome::Done => ToolState::Done,
      Outcome::Failed => ToolState::Failed,
      Outcome::Skipped => ToolState::Skipped,
    }
  }
}

/// One card or line of the transcript.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
  /// A conversation began or was resumed; `notes` are the lines the
  /// terminal shows under its banner.
  Session {
    title: Option<String>,
    resumed: bool,
    messages: u64,
    notes: Vec<String>,
  },
  /// A question, with the files attached to it. `turn` is its index in
  /// the conversation's messages, once known (from the history or a
  /// `checkpoint_recorded`); `changed` how many files its turn changed
  /// that can still be put back ("Undo changes").
  User {
    text: String,
    attachments: Vec<Attachment>,
    turn: Option<u64>,
    changed: u32,
  },
  /// One request's answer. `reasoning` is shown folded unless
  /// `show_reasoning`.
  Assistant {
    text: String,
    reasoning: String,
    streaming: bool,
    show_reasoning: bool,
  },
  /// A line of work: a tool call, or a step under one.
  Tool {
    id: Option<String>,
    tool: String,
    label: String,
    step: bool,
    state: ToolState,
    title: Option<String>,
    detail: Option<String>,
    /// Files the call gave the model (an image `read_file` read).
    attachments: Vec<Attachment>,
    /// A web call's page or search results.
    web: Option<Web>,
  },
  /// A command the model runs (`run_command`): its output as it comes,
  /// and how it ended.
  Command {
    /// The command's number in the session.
    id: u64,
    /// The `tool_started` line it replaces.
    tool_id: Option<String>,
    command: String,
    cwd: String,
    background: bool,
    /// The output kept: the last [`COMMAND_KEEP`] bytes.
    output: String,
    /// Bytes left out at the start of `output`.
    dropped: u64,
    running: bool,
    exit_code: Option<i32>,
    /// `timed out`, `stopped`, `not started: …`, when it did not simply
    /// exit.
    ended: Option<String>,
    duration_ms: u64,
    lines: u64,
    /// The whole output is shown, not only its last lines.
    expanded: bool,
  },
  /// A change applied without asking.
  Change {
    title: String,
    summary: String,
    diff: String,
    /// A long diff is shown whole, not only its first lines.
    expanded: bool,
  },
  /// An approval request and, once answered, the answer.
  Approval {
    id: u64,
    title: String,
    summary: String,
    decision: Option<Decision>,
  },
  /// The end of a turn that did not simply answer (stopped, failed, ...).
  Turn {
    outcome: TurnOutcome,
    model: String,
    usage: Usage,
    error: Option<String>,
  },
  Error {
    text: String,
  },
  /// A notice or helper line kept in the transcript.
  Note {
    kind: NoticeKind,
    text: String,
  },
  /// Where the conversation was summarized for the model: what comes
  /// before it is sent as `summary` (shown when `open`).
  Summary {
    summary: String,
    tokens_before: u64,
    tokens_after: u64,
    open: bool,
  },
  /// A compaction runs (until it is done or the turn ends).
  Compacting,
  /// The messages of a resumed conversation are on their way
  /// (`session/history`).
  Loading {
    messages: u64,
  },
  /// Automatic recall sent passages of these earlier messages with the
  /// question before.
  Recalled {
    passages: u32,
    messages: Vec<u64>,
    /// The titles of earlier conversations some came from (`[context]
    /// history_recall`).
    conversations: Vec<String>,
  },
  /// The question reached a limit and chook asks whether to go on
  /// (`continue_requested`); once answered, the answer.
  Continue {
    id: u64,
    text: String,
    /// What going on gives, e.g. `another 200 rounds`.
    more: String,
    answer: Option<bool>,
  },
  /// A helper's question to its orchestrator (`ask_orchestrator`) and,
  /// once settled, who settled it and the answer.
  Question {
    id: u64,
    question: String,
    options: Vec<String>,
    /// Passed on to the user, with the orchestrator's note.
    escalated: bool,
    note: Option<String>,
    end: Option<(QuestionEnd, Option<String>)>,
  },
}

/// Bytes of a command's output a card keeps.
pub const COMMAND_KEEP: usize = 256 * 1024;

/// What a conversation's turns took so far: tokens, dollars (when the
/// provider says) and time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
  pub tokens_in: u64,
  pub tokens_out: u64,
  pub cost: Option<f64>,
  pub ms: u64,
}

impl Totals {
  fn add(&mut self, u: &Usage) {
    self.add_tokens(u);
    self.ms += u.elapsed_ms;
  }

  /// Tokens and dollars of `u`, not its time (a running turn's time is
  /// counted by the clock).
  fn add_tokens(&mut self, u: &Usage) {
    self.tokens_in += u.prompt_tokens.unwrap_or(0);
    self.tokens_out += u.completion_tokens.unwrap_or(0);
    if let Some(c) = u.cost {
      self.cost = Some(self.cost.unwrap_or(0.0) + c);
    }
  }

  /// Tokens in and out together.
  pub fn tokens(&self) -> u64 {
    self.tokens_in + self.tokens_out
  }
}

/// An entry with its stable id and revision.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
  pub id: u64,
  pub rev: u64,
  pub entry: Entry,
}

/// The entries of one conversation.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
  items: Vec<Item>,
  clock: u64,
  /// The assistant entry of the request that is running.
  current: Option<u64>,
  /// A turn is running: from the user's message (or the first request)
  /// to `turn_finished`.
  pub busy: bool,
  /// What its finished turns took; `totals` adds the running one.
  finished: Totals,
  /// The question of a turn that brought nothing back, for the composer.
  pub returned: Option<String>,
  /// What the finished turns took.
  pub totals: Totals,
  /// The model's task list (`tasks_updated`), for the pinned card.
  pub tasks: Vec<TaskItem>,
  /// The list was all done when the next question came: the card goes
  /// until the model writes a new one.
  pub tasks_put_away: bool,
  /// Entries whose title was clicked open: shown whole below its line,
  /// which is cut to the card's width.
  titles_open: std::collections::HashSet<u64>,
}

impl Transcript {
  pub fn new() -> Transcript {
    Transcript::default()
  }

  pub fn items(&self) -> &[Item] {
    &self.items
  }

  /// A new task list (an event, or the history of a resumed
  /// conversation).
  pub fn set_tasks(&mut self, tasks: Vec<TaskItem>) {
    if tasks != self.tasks {
      self.tasks_put_away = false;
    }
    self.tasks = tasks;
  }

  /// The task list as the card shows it: none once it was put away.
  pub fn shown_tasks(&self) -> &[TaskItem] {
    if self.tasks_put_away {
      &[]
    } else {
      &self.tasks
    }
  }

  /// The task helper `name` works on: in progress first, else the next
  /// one of its that is not done.
  pub fn task_of(&self, name: &str) -> Option<&TaskItem> {
    let mine = |t: &&TaskItem| t.helper.as_deref() == Some(name);
    self
      .tasks
      .iter()
      .filter(mine)
      .find(|t| t.state == TaskState::InProgress)
      .or_else(|| {
        self
          .tasks
          .iter()
          .filter(mine)
          .find(|t| t.state != TaskState::Done)
      })
  }

  pub fn len(&self) -> usize {
    self.items.len()
  }

  pub fn is_empty(&self) -> bool {
    self.items.is_empty()
  }

  /// What the conversation does now, in a few words, for the sidebar:
  /// the running tool, "writing", "thinking"; none when nothing runs.
  pub fn activity(&self) -> Option<String> {
    if !self.busy {
      return None;
    }
    for i in self.items.iter().rev() {
      match &i.entry {
        Entry::Tool {
          state: ToolState::Running,
          label,
          ..
        } => return Some(format!("{label}…")),
        Entry::Command {
          running: true,
          background: false,
          command,
          ..
        } => {
          let first: String = command.chars().take(40).collect();
          return Some(format!("running `{first}`…"));
        }
        Entry::Tool {
          state: ToolState::Preparing,
          tool,
          ..
        } => return Some(format!("preparing {tool}…")),
        Entry::Assistant {
          streaming: true,
          text,
          ..
        } => {
          let what = if text.is_empty() {
            "thinking…"
          } else {
            "writing…"
          };
          return Some(what.into());
        }
        Entry::User { .. } => return Some("thinking…".into()),
        _ => {}
      }
    }
    Some("working…".into())
  }

  /// The first line of the last answer, without Markdown's marks, if
  /// there is one.
  pub fn last_answer(&self) -> Option<String> {
    self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Assistant { text, .. } if !text.trim().is_empty() => {
        let line = text.lines().find(|l| !l.trim().is_empty())?;
        let line = line.trim_start_matches(['#', '-', '*', '>', ' ']);
        Some(line.replace("**", "").replace('`', ""))
      }
      _ => None,
    })
  }

  /// The messages of a resumed conversation are on their way, or could
  /// not be had (which the transcript says, rather than the start page).
  pub fn loading(&self) -> bool {
    self.items.iter().any(|i| {
      matches!(
        i.entry,
        Entry::Loading { .. }
          | Entry::Note {
            kind: NoticeKind::Error,
            ..
          }
      )
    })
  }

  /// Shows that the messages of a resumed conversation are on their way.
  pub fn start_loading(&mut self, messages: u64) {
    self.push(Entry::Loading { messages });
  }

  /// The messages could not be had: says why, where they would be.
  pub fn loading_failed(&mut self, why: &str) {
    let Some(i) = self
      .items
      .iter()
      .position(|i| matches!(i.entry, Entry::Loading { .. }))
    else {
      return;
    };
    let id = self.items[i].id;
    let text = format!("The conversation's messages could not be shown: {why}");
    self.update(id, |e| {
      *e = Entry::Note {
        kind: NoticeKind::Error,
        text,
      }
    });
  }

  /// True when the user has asked something in this conversation.
  pub fn has_messages(&self) -> bool {
    self
      .items
      .iter()
      .any(|i| matches!(i.entry, Entry::User { .. } | Entry::Assistant { .. }))
  }

  fn tick(&mut self) -> u64 {
    self.clock += 1;
    self.clock
  }

  /// Appends an entry and returns its id.
  pub fn push(&mut self, entry: Entry) -> u64 {
    let id = self.tick();
    self.items.push(Item { id, rev: id, entry });
    id
  }

  fn index(&self, id: u64) -> Option<usize> {
    self.items.iter().position(|i| i.id == id)
  }

  /// Changes the entry `id` and gives it a new revision.
  fn update(&mut self, id: u64, f: impl FnOnce(&mut Entry)) {
    let rev = self.tick();
    if let Some(i) = self.index(id) {
      f(&mut self.items[i].entry);
      self.items[i].rev = rev;
    }
  }

  fn remove_where(&mut self, f: impl Fn(&Entry) -> bool) {
    self.items.retain(|i| !f(&i.entry));
  }

  /// A helper's question: a new entry, or the one it was (passed on to
  /// the user now).
  pub fn question(&mut self, q: &HelperQuestion) {
    let found = self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Question { id, .. } if *id == q.id => Some(i.id),
      _ => None,
    });
    let entry = Entry::Question {
      id: q.id,
      question: q.question.clone(),
      options: q.options.clone(),
      escalated: q.escalated,
      note: q.note.clone(),
      end: None,
    };
    match found {
      Some(item) => self.update(item, |e| *e = entry),
      None => {
        self.push(entry);
      }
    }
  }

  /// A helper's question `id` was settled.
  pub fn question_resolved(
    &mut self,
    want: u64,
    by: QuestionEnd,
    answer: Option<&str>,
  ) {
    let found = self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Question { id, end: None, .. } if *id == want => Some(i.id),
      _ => None,
    });
    if let Some(item) = found {
      self.update(item, |e| {
        if let Entry::Question { end, .. } = e {
          *end = Some((by, answer.map(str::to_string)));
        }
      });
    }
  }

  /// The open question of this (helper's) conversation, if any: its
  /// entry id and options.
  pub fn open_question(&self) -> Option<(u64, &[String])> {
    self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Question {
        id,
        options,
        end: None,
        ..
      } => Some((*id, options.as_slice())),
      _ => None,
    })
  }

  /// Folds or unfolds the output of the command entry `id`.
  pub fn toggle_command(&mut self, id: u64) {
    self.update(id, |e| {
      if let Entry::Command { expanded, .. } = e {
        *expanded = !*expanded;
      }
    });
  }

  /// Shows or hides the whole title of entry `id` below its line.
  pub fn toggle_title(&mut self, id: u64) {
    if !self.titles_open.remove(&id) {
      self.titles_open.insert(id);
    }
    self.update(id, |_| {});
  }

  /// Whether the whole title of entry `id` is on show.
  pub fn title_open(&self, id: u64) -> bool {
    self.titles_open.contains(&id)
  }

  /// Folds or unfolds the diff of the change entry `id`.
  pub fn toggle_change(&mut self, id: u64) {
    self.update(id, |e| {
      if let Entry::Change { expanded, .. } = e {
        *expanded = !*expanded;
      }
    });
  }

  fn command_by_id(&self, want: u64) -> Option<u64> {
    self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Command { id, .. } if *id == want => Some(i.id),
      _ => None,
    })
  }

  fn command_by_tool(&self, want: &str) -> Option<u64> {
    self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Command {
        tool_id: Some(t), ..
      } if t == want => Some(i.id),
      _ => None,
    })
  }

  /// Folds or unfolds the reasoning of the assistant entry `id`.
  pub fn toggle_reasoning(&mut self, id: u64) {
    self.update(id, |e| {
      if let Entry::Assistant { show_reasoning, .. } = e {
        *show_reasoning = !*show_reasoning;
      }
    });
  }

  /// Shows or hides the summary of the divider `id`.
  pub fn toggle_summary(&mut self, id: u64) {
    self.update(id, |e| {
      if let Entry::Summary { open, .. } = e {
        *open = !*open;
      }
    });
  }

  fn drop_compacting(&mut self) {
    self.remove_where(|e| matches!(e, Entry::Compacting));
  }

  /// The divider of a compaction, for `at`, the first message (of
  /// `messages`, the whole conversation) still sent word for word: before
  /// the question it starts with, or after the question whose answer it
  /// cuts into. Appended when the transcript has no such question.
  pub fn insert_summary(&mut self, messages: &[HistoryMessage], c: &Compacted) {
    let Some(summary) = c.summary.clone() else {
      return;
    };
    let at = c.at as usize;
    let users = messages
      .iter()
      .take(at)
      .filter(|m| m.role == HistoryRole::User)
      .count();
    let starts = messages
      .get(at)
      .is_some_and(|m| m.role == HistoryRole::User);
    let questions: Vec<usize> = self
      .items
      .iter()
      .enumerate()
      .filter(|(_, i)| matches!(i.entry, Entry::User { .. }))
      .map(|(n, _)| n)
      .collect();
    let place = if starts {
      questions.get(users).copied()
    } else {
      users
        .checked_sub(1)
        .and_then(|q| questions.get(q))
        .map(|&n| n + 1)
    };
    let id = self.tick();
    let item = Item {
      id,
      rev: id,
      entry: Entry::Summary {
        summary,
        tokens_before: c.tokens_before,
        tokens_after: c.tokens_after,
        open: false,
      },
    };
    match place {
      Some(n) => self.items.insert(n, item),
      None => self.items.push(item),
    }
  }

  /// The assistant entry of the running request, made on first use.
  fn assistant(&mut self) -> u64 {
    if let Some(id) = self.current
      && self.index(id).is_some()
    {
      return id;
    }
    let id = self.push(Entry::Assistant {
      text: String::new(),
      reasoning: String::new(),
      streaming: true,
      show_reasoning: false,
    });
    self.current = Some(id);
    id
  }

  fn finish_request(&mut self) {
    if let Some(id) = self.current.take() {
      self.update(id, |e| {
        if let Entry::Assistant { streaming, .. } = e {
          *streaming = false;
        }
      });
    }
  }

  fn tool_by_id(&self, want: &str) -> Option<u64> {
    self.items.iter().rev().find_map(|i| match &i.entry {
      Entry::Tool { id: Some(id), .. } if id == want => Some(i.id),
      _ => None,
    })
  }

  fn first_preparing(&self) -> Option<u64> {
    self.items.iter().find_map(|i| match &i.entry {
      Entry::Tool {
        state: ToolState::Preparing,
        ..
      } => Some(i.id),
      _ => None,
    })
  }

  /// Adds the messages of a resumed conversation after its start: the
  /// questions, the answers, and each tool call as a finished line with
  /// its result's summary.
  pub fn load_history(&mut self, messages: &[HistoryMessage]) {
    self.load_history_with(messages, &[]);
  }

  /// [`Transcript::load_history`] with the conversation's compactions: a
  /// divider before the first message each one kept word for word, and
  /// a line under the questions that got passages recalled.
  pub fn load_history_with(
    &mut self,
    messages: &[HistoryMessage],
    compactions: &[HistoryCompaction],
  ) {
    self.remove_where(|e| matches!(e, Entry::Loading { .. }));
    let mut entries = Vec::new();
    let mut lines: Vec<(String, usize)> = Vec::new();
    let mut seen: Vec<u64> = Vec::new();
    for (i, m) in messages.iter().enumerate() {
      // The last summary at a place says everything before it.
      if let Some(c) = compactions
        .iter()
        .rev()
        .find(|c| c.at == i as u64 && c.summary.is_some())
        .filter(|c| !seen.contains(&c.at))
      {
        seen.push(c.at);
        entries.push(Entry::Summary {
          summary: c.summary.clone().unwrap_or_default(),
          tokens_before: c.tokens_before,
          tokens_after: c.tokens_after,
          open: false,
        });
      }
      match m.role {
        HistoryRole::User => {
          entries.push(Entry::User {
            text: m.text.clone(),
            attachments: m.attachments.clone(),
            turn: Some(i as u64),
            changed: 0,
          });
          if !m.recalled.is_empty() {
            entries.push(Entry::Recalled {
              passages: m.recalled.len() as u32,
              messages: m.recalled.clone(),
              conversations: Vec::new(),
            });
          }
        }
        HistoryRole::Assistant => {
          if !m.text.trim().is_empty() {
            entries.push(Entry::Assistant {
              text: m.text.clone(),
              reasoning: String::new(),
              streaming: false,
              show_reasoning: false,
            });
          }
          for call in &m.tool_calls {
            lines.push((call.id.clone(), entries.len()));
            entries.push(Entry::Tool {
              id: Some(call.id.clone()),
              tool: call.name.clone(),
              label: call.title.clone(),
              step: false,
              state: ToolState::Done,
              title: Some(call.title.clone()),
              detail: None,
              attachments: Vec::new(),
              web: None,
            });
          }
        }
        HistoryRole::Tool => {
          let at = m.tool_call_id.as_ref().and_then(|id| {
            lines.iter().find(|(l, _)| l == id).map(|(_, i)| *i)
          });
          if let Some(Entry::Tool {
            state,
            detail,
            attachments,
            ..
          }) = at.and_then(|i| entries.get_mut(i))
          {
            *detail = (!m.text.is_empty()).then(|| m.text.clone());
            attachments.extend(m.attachments.iter().cloned());
            if m.is_error {
              *state = ToolState::Failed;
            }
          }
        }
      }
    }
    // Everything was summarized.
    if let Some(c) = compactions
      .iter()
      .rev()
      .find(|c| c.at == messages.len() as u64 && c.summary.is_some())
    {
      entries.push(Entry::Summary {
        summary: c.summary.clone().unwrap_or_default(),
        tokens_before: c.tokens_before,
        tokens_after: c.tokens_after,
        open: false,
      });
    }
    // After the start of the conversation, before anything newer.
    let at = self.session_start();
    let mut new = Vec::new();
    for entry in entries {
      let id = self.tick();
      new.push(Item { id, rev: id, entry });
    }
    self.items.splice(at..at, new);
  }

  /// Sets how many files each question's turn changed, by its turn
  /// (from `session/checkpoints`); questions not listed changed none.
  pub fn set_changes(&mut self, by_turn: &[(u64, u32)]) {
    let ids: Vec<(u64, Option<u64>)> = self
      .items
      .iter()
      .filter_map(|i| match &i.entry {
        Entry::User { turn, .. } => Some((i.id, *turn)),
        _ => None,
      })
      .collect();
    for (id, turn) in ids {
      let n = turn
        .and_then(|t| by_turn.iter().find(|(x, _)| *x == t))
        .map_or(0, |(_, n)| *n);
      self.update(id, |e| {
        if let Entry::User { changed, .. } = e {
          *changed = n;
        }
      });
    }
  }

  /// Drops everything after the start of the conversation, before the
  /// history is loaded again (after a rewind of the conversation).
  pub fn clear_messages(&mut self) {
    let keep = self.session_start();
    self.items.truncate(keep);
    self.current = None;
  }

  /// Where the current conversation's messages start: after its banner
  /// (the last one, see [`Transcript::start_below`]).
  fn session_start(&self) -> usize {
    self
      .items
      .iter()
      .rposition(|i| matches!(i.entry, Entry::Session { .. }))
      .map_or(0, |i| i + 1)
  }

  /// A conversation the window did not ask for started: unlike
  /// [`Transcript::apply`], which starts over, what is on show stays,
  /// and the new conversation follows under its own banner.
  pub fn start_below(&mut self, event: &Event) {
    let Event::SessionStarted {
      title,
      resumed,
      messages,
      notes,
      ..
    } = event
    else {
      return;
    };
    self.finish_request();
    self.current = None;
    self.busy = false;
    self.push(Entry::Session {
      title: title.clone(),
      resumed: *resumed,
      messages: *messages,
      notes: notes.clone(),
    });
  }

  /// Adds an approval request to the transcript.
  pub fn approval(&mut self, req: &ApprovalRequest) {
    self.push(Entry::Approval {
      id: req.id,
      title: req.title.clone(),
      summary: req.summary.clone(),
      decision: None,
    });
  }

  /// Applies an event of this conversation. Returns false for events
  /// that are not about the transcript (status, notices, helpers), which
  /// the caller handles.
  pub fn apply(&mut self, event: &Event) -> bool {
    match event {
      Event::SessionStarted {
        title,
        resumed,
        messages,
        notes,
        ..
      } => {
        self.items.clear();
        self.current = None;
        self.busy = false;
        self.totals = Totals::default();
        self.finished = Totals::default();
        self.push(Entry::Session {
          title: title.clone(),
          resumed: *resumed,
          messages: *messages,
          notes: notes.clone(),
        });
      }
      Event::UserMessage { text, attachments } => {
        if all_done(&self.tasks) {
          self.tasks_put_away = true;
        }
        self.finish_request();
        self.busy = true;
        self.returned = None;
        self.push(Entry::User {
          text: text.clone(),
          attachments: attachments.clone(),
          turn: None,
          changed: 0,
        });
      }
      Event::ToolAttachments {
        id,
        attachments: files,
      } => match self.tool_by_id(id) {
        Some(item) => self.update(item, |e| {
          if let Entry::Tool { attachments, .. } = e {
            attachments.extend(files.iter().cloned());
          }
        }),
        None => return false,
      },
      Event::WebFetched {
        tool_id: Some(id),
        page,
      } => match self.tool_by_id(id) {
        Some(item) => self.update(item, |e| {
          if let Entry::Tool { web, .. } = e {
            *web = Some(Web::Page(page.clone()));
          }
        }),
        None => return false,
      },
      Event::WebSearched {
        tool_id: Some(id),
        query,
        via,
        results,
        error,
      } => match self.tool_by_id(id) {
        Some(item) => self.update(item, |e| {
          if let Entry::Tool { web, .. } = e {
            *web = Some(Web::Search {
              query: query.clone(),
              via: via.clone(),
              results: results.clone(),
              error: error.clone(),
            });
          }
        }),
        None => return false,
      },
      Event::WebFetched { tool_id: None, .. }
      | Event::WebSearched { tool_id: None, .. } => return false,
      Event::RequestStarted { .. } => {
        self.finish_request();
        self.busy = true;
      }
      Event::ReasoningDelta { text } => {
        let id = self.assistant();
        self.update(id, |e| {
          if let Entry::Assistant { reasoning, .. } = e {
            reasoning.push_str(text);
          }
        });
      }
      Event::AssistantDelta { text: delta } => {
        let id = self.assistant();
        self.update(id, |e| {
          if let Entry::Assistant { text, .. } = e {
            text.push_str(delta);
          }
        });
      }
      Event::RequestFinished { .. } => self.finish_request(),
      Event::ToolPreparing { name } => {
        self.push(Entry::Tool {
          id: None,
          tool: name.clone(),
          label: name.clone(),
          step: false,
          state: ToolState::Preparing,
          title: None,
          detail: None,
          attachments: Vec::new(),
          web: None,
        });
      }
      Event::ToolsStarted { .. } => {}
      Event::ToolsFinished => {
        self.remove_where(|e| {
          matches!(
            e,
            Entry::Tool {
              state: ToolState::Preparing,
              ..
            }
          )
        });
      }
      Event::ToolStarted {
        id,
        tool,
        label,
        step,
      } => {
        let entry = Entry::Tool {
          id: Some(id.clone()),
          tool: tool.clone(),
          label: label.clone(),
          step: *step,
          state: ToolState::Running,
          title: None,
          detail: None,
          attachments: Vec::new(),
          web: None,
        };
        match self.first_preparing().filter(|_| !*step) {
          Some(prep) => self.update(prep, |e| *e = entry),
          None => {
            self.push(entry);
          }
        }
      }
      // A command's card stands for its tool line.
      Event::ToolFinished { id, .. } if self.command_by_tool(id).is_some() => {}
      Event::ToolFinished {
        id,
        outcome,
        title: t,
        detail: d,
        tool: name,
      } => match self.tool_by_id(id) {
        Some(item) => self.update(item, |e| {
          if let Entry::Tool {
            state,
            title,
            detail,
            ..
          } = e
          {
            *state = (*outcome).into();
            *title = t.clone();
            *detail = d.clone();
          }
        }),
        None => {
          self.push(Entry::Tool {
            id: Some(id.clone()),
            tool: name.clone().unwrap_or_default(),
            label: t.clone().unwrap_or_default(),
            step: false,
            state: (*outcome).into(),
            title: t.clone(),
            detail: d.clone(),
            attachments: Vec::new(),
            web: None,
          });
        }
      },
      Event::ToolCleared { id } => {
        let want = id.clone();
        self.remove_where(
          |e| matches!(e, Entry::Tool { id: Some(i), .. } if *i == want),
        );
      }
      Event::ChangeShown {
        title,
        summary,
        diff,
      } => {
        self.push(Entry::Change {
          title: title.clone(),
          summary: summary.clone(),
          diff: diff.clone(),
          expanded: false,
        });
      }
      Event::CommandStarted {
        id,
        command,
        cwd,
        background,
        tool_id,
      } => {
        let entry = Entry::Command {
          id: *id,
          tool_id: tool_id.clone(),
          command: command.clone(),
          cwd: cwd.clone(),
          background: *background,
          output: String::new(),
          dropped: 0,
          running: true,
          exit_code: None,
          ended: None,
          duration_ms: 0,
          lines: 0,
          expanded: false,
        };
        match tool_id.as_deref().and_then(|t| self.tool_by_id(t)) {
          Some(line) => self.update(line, |e| *e = entry),
          None => {
            self.push(entry);
          }
        }
      }
      Event::CommandOutput { id, text } => match self.command_by_id(*id) {
        Some(item) => self.update(item, |e| {
          if let Entry::Command {
            output, dropped, ..
          } = e
          {
            output.push_str(text);
            if output.len() > COMMAND_KEEP {
              let mut cut = output.len() - COMMAND_KEEP;
              while !output.is_char_boundary(cut) {
                cut += 1;
              }
              // At a line start, so that the first line is whole.
              let cut = output[cut..].find('\n').map_or(cut, |n| cut + n + 1);
              output.drain(..cut);
              *dropped += cut as u64;
            }
          }
        }),
        None => return false,
      },
      Event::CommandFinished {
        id,
        exit_code: code,
        timed_out,
        stopped,
        error,
        duration_ms: ms,
        output_lines,
        ..
      } => match self.command_by_id(*id) {
        Some(item) => self.update(item, |e| {
          if let Entry::Command {
            running,
            exit_code,
            ended,
            duration_ms,
            lines,
            ..
          } = e
          {
            *running = false;
            *exit_code = *code;
            *duration_ms = *ms;
            *lines = *output_lines;
            *ended = match error {
              Some(e) => Some(format!("not started: {e}")),
              None if *timed_out => Some("timed out".into()),
              None if *stopped => Some("stopped".into()),
              None if code.is_none() => Some("killed".into()),
              None => None,
            };
          }
        }),
        None => return false,
      },
      Event::TasksUpdated { tasks } => {
        self.set_tasks(tasks.clone());
        return false;
      }
      Event::ApprovalRequested(req) => self.approval(req),
      Event::ContinueRequested(req) => {
        self.push(Entry::Continue {
          id: req.id,
          text: req.text.clone(),
          more: req.more.clone(),
          answer: None,
        });
      }
      Event::ContinueResolved { id, keep_going } => {
        let found = self.items.iter().rev().find_map(|i| match &i.entry {
          Entry::Continue { id: c, .. } if c == id => Some(i.id),
          _ => None,
        });
        if let Some(item) = found {
          self.update(item, |e| {
            if let Entry::Continue { answer, .. } = e {
              *answer = Some(*keep_going);
            }
          });
        }
      }
      Event::ApprovalResolved { id, decision: d } => {
        let found = self.items.iter().rev().find_map(|i| match &i.entry {
          Entry::Approval { id: a, .. } if a == id => Some(i.id),
          _ => None,
        });
        if let Some(item) = found {
          self.update(item, |e| {
            if let Entry::Approval { decision, .. } = e {
              *decision = Some(*d);
            }
          });
        }
      }
      Event::TurnFinished(summary) => self.turn_finished(summary),
      Event::CompactionStarted { .. } => {
        self.drop_compacting();
        self.push(Entry::Compacting);
      }
      // The divider comes with the history (see the model); here the
      // line of work goes.
      Event::ContextCompacted(_) => self.drop_compacting(),
      Event::ContextRecalled {
        passages,
        messages,
        conversations,
      } => {
        self.push(Entry::Recalled {
          passages: *passages,
          messages: messages.clone(),
          conversations: conversations
            .iter()
            .map(|c| c.title.clone())
            .collect(),
        });
      }
      Event::Error { message } => {
        self.push(Entry::Error {
          text: message.clone(),
        });
      }
      // The question of the turn that just ended: it can be undone.
      Event::CheckpointRecorded { turn, files } => {
        let last = self
          .items
          .iter()
          .rev()
          .find(|i| matches!(i.entry, Entry::User { .. }))
          .map(|i| i.id);
        let n = files.len() as u32;
        if let Some(id) = last {
          self.update(id, |e| {
            if let Entry::User {
              turn: t, changed, ..
            } = e
            {
              *t = Some(*turn);
              *changed = n;
            }
          });
        }
      }
      // The running turn so far: tokens and cost after each request.
      Event::UsageUpdated(u) => {
        if let Some(turn) = &u.turn {
          self.totals = self.finished;
          self.totals.add_tokens(turn);
        }
        return false;
      }
      Event::StatusChanged(_)
      | Event::HelperUpdate { .. }
      | Event::Helper { .. }
      | Event::TeamCall { .. }
      | Event::HelperQuestion { .. }
      | Event::HelperQuestionResolved { .. }
      | Event::HelperReport { .. }
      | Event::BoardPosted { .. }
      | Event::MemoryChanged { .. }
      | Event::Notice { .. }
      | Event::RequestWaiting { .. }
      | Event::ModelsChanged { .. }
      | Event::UpdateAvailable { .. }
      | Event::DocumentIndexing { .. }
      | Event::DocumentIndexed { .. }
      | Event::Rewound(_)
      | Event::McpServer(_)
      | Event::HookFinished { .. }
      // The model's `user_message` follows when they go in.
      | Event::MessageQueued { .. }
      | Event::MessageInjected { .. }
      | Event::QueuedMessageWithdrawn { .. } => return false,
    }
    true
  }

  fn turn_finished(&mut self, s: &TurnSummary) {
    self.finish_request();
    self.drop_compacting();
    self.busy = false;
    self.finished.add(&s.usage);
    self.totals = self.finished;
    // Lines of work that never got a final form.
    self.remove_where(|e| {
      matches!(
        e,
        Entry::Tool {
          state: ToolState::Preparing,
          ..
        }
      )
    });
    if s.nothing
      && let Some(text) = &s.returned
    {
      // The question went back out of the conversation, into the
      // composer.
      let last_user = self.items.iter().rposition(
        |i| matches!(&i.entry, Entry::User { text: t, .. } if t == text),
      );
      if let Some(i) = last_user {
        self.items.remove(i);
      }
      self.returned = Some(text.clone());
    }
    if s.outcome != TurnOutcome::Answer || s.error.is_some() {
      self.push(Entry::Turn {
        outcome: s.outcome,
        model: s.model.clone(),
        usage: s.usage.clone(),
        error: s.error.clone(),
      });
    }
  }
}

/// Whether every task of a list is done.
pub fn all_done(tasks: &[TaskItem]) -> bool {
  !tasks.is_empty() && tasks.iter().all(|t| t.state == TaskState::Done)
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn ev(v: serde_json::Value) -> Event {
    serde_json::from_value(v).unwrap()
  }

  fn kinds(t: &Transcript) -> Vec<&'static str> {
    t.items()
      .iter()
      .map(|i| match &i.entry {
        Entry::Session { .. } => "session",
        Entry::User { .. } => "user",
        Entry::Assistant { .. } => "assistant",
        Entry::Tool { .. } => "tool",
        Entry::Command { .. } => "command",
        Entry::Change { .. } => "change",
        Entry::Loading { .. } => "loading",
        Entry::Approval { .. } => "approval",
        Entry::Turn { .. } => "turn",
        Entry::Error { .. } => "error",
        Entry::Note { .. } => "note",
        Entry::Summary { .. } => "summary",
        Entry::Compacting => "compacting",
        Entry::Recalled { .. } => "recalled",
        Entry::Question { .. } => "question",
        Entry::Continue { .. } => "continue",
      })
      .collect()
  }

  #[test]
  fn web_events_go_to_their_tool_line() {
    let mut t = Transcript::default();
    t.apply(&ev(json!({"type": "tool_started", "id": "t1",
                       "tool": "web_fetch", "label": "web_fetch docs.rs"})));
    assert!(t.apply(&ev(json!({"type": "web_fetched", "tool_id": "t1",
      "page": {"requested": "https://docs.rs/", "url": "https://docs.rs/",
               "domain": "docs.rs", "title": "Docs.rs", "status": 200,
               "kind": "html", "bytes": 52000, "kept": 4100,
               "tokens": 1025}}))));
    t.apply(&ev(json!({"type": "tool_started", "id": "t2",
                       "tool": "web_search", "label": "web_search \"x\""})));
    assert!(t.apply(&ev(json!({"type": "web_searched", "tool_id": "t2",
      "query": "x", "via": "brave",
      "results": [{"title": "X", "url": "https://x.example/",
                   "domain": "x.example"}]}))));
    // Without a line of its own: not about the transcript.
    assert!(!t.apply(&ev(json!({"type": "web_searched", "query": "y",
                                "via": "provider"}))));
    match &t.items()[0].entry {
      Entry::Tool {
        web: Some(Web::Page(p)),
        ..
      } => {
        assert_eq!(p.domain, "docs.rs");
        assert_eq!(p.kept, 4100);
      }
      e => panic!("{e:?}"),
    }
    match &t.items()[1].entry {
      Entry::Tool {
        web: Some(Web::Search { via, results, .. }),
        ..
      } => {
        assert_eq!(via, "brave");
        assert_eq!(results[0].domain, "x.example");
      }
      e => panic!("{e:?}"),
    }
  }

  #[test]
  fn deltas_stream_into_one_answer_per_request() {
    let mut t = Transcript::new();
    t.apply(&ev(json!({"type": "session_started", "resumed": false,
                       "messages": 0, "notes": ["agent mode"]})));
    t.apply(&ev(json!({"type": "user_message", "text": "hi"})));
    assert!(t.busy);
    t.apply(&ev(json!({"type": "request_started", "model": "m"})));
    t.apply(&ev(json!({"type": "reasoning_delta", "text": "hm"})));
    t.apply(&ev(json!({"type": "assistant_delta", "text": "Hel"})));
    let rev = t.items()[2].rev;
    t.apply(&ev(json!({"type": "assistant_delta", "text": "lo"})));
    assert!(t.items()[2].rev > rev, "a new revision per delta");
    t.apply(&ev(
      json!({"type": "request_finished", "interrupted": false}),
    ));
    assert_eq!(kinds(&t), ["session", "user", "assistant"]);
    match &t.items()[2].entry {
      Entry::Assistant {
        text,
        reasoning,
        streaming,
        ..
      } => {
        assert_eq!(text, "Hello");
        assert_eq!(reasoning, "hm");
        assert!(!streaming);
      }
      e => panic!("{e:?}"),
    }
    // The next request gets its own entry.
    t.apply(&ev(json!({"type": "request_started", "model": "m"})));
    t.apply(&ev(json!({"type": "assistant_delta", "text": "More"})));
    assert_eq!(kinds(&t), ["session", "user", "assistant", "assistant"]);
  }

  #[test]
  fn tool_lines_go_from_preparing_to_their_final_form() {
    let mut t = Transcript::new();
    t.apply(&ev(json!({"type": "tool_preparing", "name": "read_file"})));
    t.apply(&ev(json!({"type": "tool_preparing", "name": "list"})));
    t.apply(&ev(json!({"type": "tools_started", "count": 2})));
    t.apply(&ev(json!({"type": "tool_started", "id": "t1",
                       "tool": "read", "label": "reading a.rs"})));
    assert_eq!(kinds(&t), ["tool", "tool"]);
    t.apply(&ev(json!({"type": "tool_finished", "id": "t1",
                       "outcome": "done", "title": "read a.rs",
                       "detail": "12 lines"})));
    t.apply(&ev(json!({"type": "tool_started", "id": "t2", "tool": "w",
                       "label": "writing", "step": true})));
    t.apply(&ev(json!({"type": "tool_cleared", "id": "t2"})));
    t.apply(&ev(json!({"type": "tools_finished"})));
    // The second preparing line never started: it goes.
    assert_eq!(kinds(&t), ["tool"]);
    match &t.items()[0].entry {
      Entry::Tool {
        state,
        title,
        detail,
        ..
      } => {
        assert_eq!(*state, ToolState::Done);
        assert_eq!(title.as_deref(), Some("read a.rs"));
        assert_eq!(detail.as_deref(), Some("12 lines"));
      }
      e => panic!("{e:?}"),
    }
  }

  #[test]
  fn a_command_card_replaces_its_line_and_fills_up() {
    let mut t = Transcript::new();
    t.apply(&ev(json!({"type": "tool_started", "id": "t1",
                       "tool": "run_command", "label": "running `ls`"})));
    t.apply(&ev(
      json!({"type": "command_started", "id": 1, "command": "ls",
                       "cwd": ".", "tool_id": "t1"}),
    ));
    assert_eq!(kinds(&t), ["command"]);
    t.apply(&ev(
      json!({"type": "command_output", "id": 1, "text": "a\n"}),
    ));
    t.apply(&ev(
      json!({"type": "command_output", "id": 1, "text": "b\n"}),
    ));
    t.apply(&ev(
      json!({"type": "command_finished", "id": 1, "exit_code": 2,
                       "duration_ms": 30, "output_bytes": 4,
                       "output_lines": 2}),
    ));
    t.apply(&ev(json!({"type": "tool_finished", "id": "t1",
                       "outcome": "failed", "title": "ran `ls`"})));
    assert_eq!(kinds(&t), ["command"]);
    let id = t.items()[0].id;
    match &t.items()[0].entry {
      Entry::Command {
        output,
        running,
        exit_code,
        lines,
        expanded,
        ..
      } => {
        assert_eq!(output, "a\nb\n");
        assert!(!running);
        assert_eq!(*exit_code, Some(2));
        assert_eq!(*lines, 2);
        assert!(!expanded);
      }
      e => panic!("{e:?}"),
    }
    t.toggle_command(id);
    assert!(matches!(
      t.items()[0].entry,
      Entry::Command { expanded: true, .. }
    ));
  }

  #[test]
  fn a_turn_that_brought_nothing_returns_the_question() {
    let mut t = Transcript::new();
    t.apply(&ev(json!({"type": "user_message", "text": "q"})));
    t.apply(&ev(json!({"type": "turn_finished", "outcome": "error",
      "model": "m", "usage": {"elapsed_ms": 5}, "interrupted": false,
      "added": false, "nothing": true, "returned": "q", "retry": false,
      "max_rounds": 30, "error": "HTTP 500"})));
    assert!(!t.busy);
    assert_eq!(t.returned.as_deref(), Some("q"));
    assert_eq!(kinds(&t), ["turn"]);
  }

  #[test]
  fn approvals_record_their_answer() {
    let mut t = Transcript::new();
    t.apply(&ev(json!({"type": "approval_requested", "id": 4,
      "title": "edit_file a", "summary": "Edit a (+1 -1)", "diff": "",
      "verb": "apply?", "class": "edit", "target": "edit of a",
      "answers": ["yes", "no"]})));
    t.apply(&ev(json!({"type": "approval_resolved", "id": 4,
                       "decision": "session"})));
    assert!(matches!(
      t.items()[0].entry,
      Entry::Approval {
        decision: Some(Decision::Session),
        ..
      }
    ));
  }

  #[test]
  fn a_question_at_a_limit_shows_and_records_its_answer() {
    let mut t = Transcript::new();
    assert!(t.apply(&ev(json!({"type": "continue_requested", "id": 7,
      "reason": "rounds", "rounds": 200,
      "text": "chook has used 200 rounds of tools on this question. Keep \
               going?", "more": "another 200 rounds"}))));
    assert!(matches!(
      &t.items()[0].entry,
      Entry::Continue {
        id: 7,
        answer: None,
        ..
      }
    ));
    t.apply(&ev(json!({"type": "continue_resolved", "id": 7,
                       "keep_going": true})));
    assert!(matches!(
      t.items()[0].entry,
      Entry::Continue {
        answer: Some(true),
        ..
      }
    ));
  }

  #[test]
  fn other_events_are_left_to_the_caller() {
    let mut t = Transcript::new();
    let used =
      t.apply(&ev(json!({"type": "notice", "kind": "note", "text": "x"})));
    assert!(!used);
    assert!(t.is_empty());
  }
}
