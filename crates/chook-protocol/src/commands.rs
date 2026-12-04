//! The slash commands of the chat, in one catalogue for the terminal chat
//! and the desktop app: names, arguments, what they do, their long help,
//! whether they run while the model works, and which values their
//! arguments take. Both lists of commands, `/help` and the menu under the
//! input box come from here, so they cannot drift apart.
//!
//! The catalogue is plain data; what a command does is up to the client.
//! The terminal chat handles every command here (a test checks that);
//! the desktop app runs those it has a view for and says so for the rest.

/// Where a command shows in `/help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
  Session,
  Model,
  Files,
  Helpers,
  Commands,
  Setup,
  Display,
}

impl Group {
  /// In the order `/help` lists them.
  pub const ALL: [Group; 7] = [
    Group::Session,
    Group::Model,
    Group::Files,
    Group::Helpers,
    Group::Commands,
    Group::Setup,
    Group::Display,
  ];

  pub fn title(self) -> &'static str {
    match self {
      Group::Session => "Session",
      Group::Model => "Model",
      Group::Files => "Files & memory",
      Group::Helpers => "Helpers",
      Group::Commands => "The model's commands",
      Group::Setup => "Setup",
      Group::Display => "Display & other",
    }
  }
}

/// Whether a command runs while the model works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
  /// At once: it only shows something, or changes what is safe to change
  /// mid-turn.
  Now,
  /// After the turn: it needs the session idle.
  AfterTurn,
  /// At once with an argument; its list (without one) waits.
  NowWithArgument,
}

impl Busy {
  /// Whether the command runs at once during a turn, typed with or
  /// without an argument.
  pub fn runs_now(self, has_argument: bool) -> bool {
    match self {
      Busy::Now => true,
      Busy::AfterTurn => false,
      Busy::NowWithArgument => has_argument,
    }
  }
}

/// What the first argument of a command can be, for the menu. The
/// clients fill in the lists that change (models, themes, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Values {
  /// Free text, or nothing to choose from.
  None,
  /// Fixed words, each with a line about it.
  Words(&'static [(&'static str, &'static str)]),
  /// The provider's models (then their effort levels).
  Models,
  /// The effort levels of the model in use.
  Effort,
  /// The permission modes.
  Modes,
  Themes,
  /// The saved conversations.
  Sessions,
  /// The helpers of the session.
  Helpers,
  /// The configured providers.
  Providers,
  /// File paths (the input box completes them with Tab).
  Paths,
  /// The commands and the topics of `/help`.
  Help,
}

/// One slash command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
  /// As typed, with the slash: `/model`.
  pub name: &'static str,
  /// Other names that do the same (`/quit` for `/exit`).
  pub aliases: &'static [&'static str],
  /// The arguments: `[name]` is optional, `NAME` required.
  pub args: &'static str,
  /// One line: what it does.
  pub about: &'static str,
  pub group: Group,
  pub busy: Busy,
  pub values: Values,
  /// Left out of lists and of the menu unless typed in full.
  pub hidden: bool,
  /// The long help, a few short lines (`/help NAME`).
  pub help: &'static str,
  /// Examples: what is typed, and what it does.
  pub examples: &'static [(&'static str, &'static str)],
  /// Related commands, topics and keys.
  pub see: &'static str,
}

const fn cmd(
  name: &'static str,
  group: Group,
  args: &'static str,
  about: &'static str,
) -> Command {
  Command {
    name,
    aliases: &[],
    args,
    about,
    group,
    busy: Busy::AfterTurn,
    values: Values::None,
    hidden: false,
    help: "",
    examples: &[],
    see: "",
  }
}

impl Command {
  const fn now(mut self) -> Command {
    self.busy = Busy::Now;
    self
  }

  const fn now_with_argument(mut self) -> Command {
    self.busy = Busy::NowWithArgument;
    self
  }

  const fn alias(mut self, aliases: &'static [&'static str]) -> Command {
    self.aliases = aliases;
    self
  }

  const fn values(mut self, values: Values) -> Command {
    self.values = values;
    self
  }

  const fn hidden(mut self) -> Command {
    self.hidden = true;
    self
  }

  const fn help(mut self, help: &'static str) -> Command {
    self.help = help;
    self
  }

  const fn examples(
    mut self,
    examples: &'static [(&'static str, &'static str)],
  ) -> Command {
    self.examples = examples;
    self
  }

  const fn see(mut self, see: &'static str) -> Command {
    self.see = see;
    self
  }

  /// `/model [name] [effort]`.
  pub fn usage(&self) -> String {
    if self.args.is_empty() {
      self.name.to_string()
    } else {
      format!("{} {}", self.name, self.args)
    }
  }

  /// Whether it needs an argument: one of its arguments is outside
  /// brackets (`NAME`, `[--read-only] PATH`).
  pub fn required(&self) -> bool {
    let mut depth = 0usize;
    for c in self.args.chars() {
      match c {
        '[' => depth += 1,
        ']' => depth = depth.saturating_sub(1),
        c if depth == 0 && !c.is_whitespace() => return true,
        _ => {}
      }
    }
    false
  }

  /// When it runs during a turn, in words.
  pub fn when(&self) -> &'static str {
    match self.busy {
      Busy::Now => "runs at once, also while the model works",
      Busy::AfterTurn => {
        "while the model works, it waits for the end of the turn"
      }
      Busy::NowWithArgument => {
        "with an argument it runs at once, also while the model works; \
         its list waits for the end of the turn"
      }
    }
  }

  /// Whether `name` (with or without the slash) is this command.
  pub fn is(&self, name: &str) -> bool {
    let name = slashed(name);
    self.name == name || self.aliases.contains(&name.as_str())
  }
}

const ON_OFF: &[(&str, &str)] =
  &[("on", "switch it on"), ("off", "switch it off")];

const PRUNE_WORDS: &[(&str, &str)] = &[(
  "stale",
  "finished, never merged, unchanged for [helpers] stale_days",
)];

/// Every command, in the order of the lists.
pub const COMMANDS: &[Command] = &[
  // Session.
  cmd(
    "/clear",
    Group::Session,
    "",
    "start a new conversation (the old one stays saved)",
  )
  .alias(&["/new"])
  .help("The conversation so far is saved; /resume brings it back.")
  .see("/resume, /sessions"),
  cmd(
    "/resume",
    Group::Session,
    "[ID]",
    "switch to an earlier conversation (a list without an ID)",
  )
  .values(Values::Sessions)
  .help(
    "Without an ID: the saved conversations, newest first; type to \
       filter, Enter switches. With an ID: switches to it at once.",
  )
  .examples(&[
    ("/resume", "the list"),
    ("/resume 2026-05-01_09-12-03", "that one"),
  ])
  .see("/sessions, /rename, chook --resume"),
  cmd(
    "/rename",
    Group::Session,
    "NAME",
    "give this conversation a name for /resume",
  )
  .examples(&[("/rename Parser refactoring", "")])
  .see("/resume")
  .now(),
  cmd(
    "/sessions",
    Group::Session,
    "[rm ID]",
    "the saved conversations; rm deletes one with its archive, documents, \
     history and checkpoints (asks first)",
  )
  .values(Values::Words(&[
    ("list", "the saved conversations"),
    ("rm", "delete one: /sessions rm ID (asks first)"),
  ]))
  .see("/resume, /history"),
  cmd(
    "/history",
    Group::Session,
    "[search WORDS]",
    "search the text of earlier conversations (with [context] history on)",
  )
  .values(Values::Words(&[(
    "search",
    "search earlier conversations for words",
  )]))
  .examples(&[("/history search staging port", "")])
  .see("/resume"),
  cmd(
    "/retry",
    Group::Session,
    "",
    "drop the last answer and ask again",
  ),
  cmd(
    "/undo",
    Group::Session,
    "",
    "put back the files the last turn that changed files changed (asks first)",
  )
  .see("/rewind"),
  cmd(
    "/rewind",
    Group::Session,
    "",
    "go back to before a question: its files, the conversation, or both \
     (asks first)",
  )
  .help("A list of the questions; pick one, then what to take back.")
  .see("/undo"),
  cmd(
    "/compact",
    Group::Session,
    "[focus]",
    "summarize the conversation so far to free the context window",
  )
  .help(
    "The model writes a summary that replaces the conversation so far; \
     nothing is lost: the old messages stay in the archive, which the \
     model can search. A focus says what the summary should keep.",
  )
  .examples(&[
    ("/compact", ""),
    ("/compact the parser bug", "keep that in detail"),
  ])
  .see("/context"),
  cmd(
    "/context",
    Group::Session,
    "",
    "what fills the model's context window",
  )
  .see("/compact, /usage")
  .now(),
  cmd("/usage", Group::Session, "", "spend and budget of the key")
    .alias(&["/cost"])
    .help(
      "What the key has spent and its limit, where the provider tells \
       (LiteLLM gateways). The status line shows what this conversation \
       cost.",
    )
    .see("/context"),
  cmd(
    "/save",
    Group::Session,
    "[file]",
    "save the conversation as a Markdown file",
  )
  .examples(&[("/save notes.md", "")]),
  cmd(
    "/copy",
    Group::Session,
    "",
    "copy the last answer to the clipboard",
  ),
  cmd("/exit", Group::Session, "", "leave (also /quit or Ctrl+D)")
    .alias(&["/quit"]),
  // Model.
  cmd(
    "/model",
    Group::Model,
    "[name] [effort]",
    "switch the model and its effort (a list without a name)",
  )
  .values(Values::Models)
  .help(
    "Without a name: the provider's models to choose from; ↑↓ a model, \
     ←→ its effort, Enter switches. With a name: switches to that model, \
     with a level after it at that effort.",
  )
  .examples(&[
    ("/model", "the list"),
    ("/model gemini-pro", "switch"),
    ("/model gemini-pro high", "switch, at effort high"),
  ])
  .see("/models, /effort"),
  cmd(
    "/effort",
    Group::Model,
    "[level]",
    "how hard the model thinks (also ←→ in the list of /model)",
  )
  .values(Values::Effort)
  .hidden()
  .help(
    "Without a level: the list of /model. With one: the effort of the \
     model in use: low, medium, high, xhigh or max, as far as the model \
     takes them.",
  )
  .see("/model"),
  cmd("/models", Group::Model, "", "list the provider's models").see("/model"),
  cmd(
    "/mode",
    Group::Model,
    "[name] [--default]",
    "what the model may do: chat, plan, ask, auto-edit or yolo (a list \
     without a name)",
  )
  .values(Values::Modes)
  .now_with_argument()
  .help(
    "--default keeps the mode for new sessions too. Shift+Tab goes to the \
     next mode, stricter first.",
  )
  .examples(&[("/mode plan", "read only"), ("/mode ask --default", "")])
  .see("/help modes, /permissions"),
  cmd(
    "/permissions",
    Group::Model,
    "",
    "what the model may do: classes, rules, session settings",
  )
  .see("/mode"),
  cmd(
    "/status",
    Group::Model,
    "",
    "the session's setup: model, folder, mode, sandbox, network, commands \
     and helpers, each with what it means",
  )
  .now()
  .see("/agent, /mode, /permissions"),
  cmd(
    "/agent",
    Group::Model,
    "[on|off]",
    "file tools status; off is /mode chat, on goes back",
  )
  .values(Values::Words(ON_OFF))
  .see("/mode"),
  cmd(
    "/system",
    Group::Model,
    "[text|off]",
    "show, set or remove the system prompt",
  )
  .values(Values::Words(&[("off", "remove the system prompt")]))
  .examples(&[
    ("/system answer in German", "set it"),
    ("/system off", "remove it"),
  ])
  .see("/instructions"),
  // Files & memory.
  cmd(
    "/attach",
    Group::Files,
    "[PATH]",
    "attach an image, a PDF or a text file to the next message (a list \
     without a path; also @path in a message)",
  )
  .values(Values::Paths)
  .now()
  .help(
    "Tab completes the path. Backspace in the empty box removes the last file.",
  )
  .examples(&[
    ("/attach plot.png", ""),
    ("what is in @notes.md?", "the same, in a message"),
  ])
  .see("/detach, /screenshot"),
  cmd(
    "/detach",
    Group::Files,
    "[N|all]",
    "remove the last attached file, the Nth, or all",
  )
  .values(Values::Words(&[("all", "remove all attached files")]))
  .now()
  .see("/attach"),
  cmd(
    "/screenshot",
    Group::Files,
    "[full]",
    "take a screenshot (you pick the area) and attach it; full for the \
     whole screen",
  )
  .values(Values::Words(&[(
    "full",
    "the whole screen instead of an area",
  )])),
  cmd(
    "/memory",
    Group::Files,
    "[search WORDS|reminders]",
    "what chook remembers: browse the layers, search, move, forget",
  )
  .values(Values::Words(&[
    ("search", "search what chook remembers"),
    ("reminders", "the things to do later"),
  ]))
  .see("/help memory, /instructions"),
  cmd(
    "/documents",
    Group::Files,
    "[keep NAME [project|global]|forget NAME]",
    "large files the model searches instead of reading whole: list them, \
     keep one for the project, forget one",
  )
  .values(Values::Words(&[
    ("keep", "keep a document for the project (or global)"),
    ("forget", "forget a document"),
  ])),
  cmd(
    "/instructions",
    Group::Files,
    "[global|project]",
    "your standing instructions (CHOOK.md): which apply here; with an \
     argument, edit yours or the project's in your editor",
  )
  .values(Values::Words(&[
    ("global", "edit yours, for every project"),
    ("project", "edit the project's"),
  ]))
  .see("/init, /help memory"),
  cmd(
    "/init",
    Group::Files,
    "",
    "let the model look through the project and propose a CHOOK.md (or \
     improvements to the one there), shown for your approval",
  )
  .see("/instructions"),
  cmd(
    "/folders",
    Group::Files,
    "",
    "the session's folders and what the model may do there",
  )
  .now()
  .see("/add-dir, /remove-dir"),
  cmd(
    "/add-dir",
    Group::Files,
    "[--read-only] PATH",
    "add a folder: chook starts again with it, in this conversation",
  )
  .values(Values::Words(&[(
    "--read-only",
    "the model may read the folder, not change it",
  )]))
  .examples(&[
    ("/add-dir ../api", ""),
    ("/add-dir --read-only ~/notes", ""),
  ])
  .see("/folders, /remove-dir"),
  cmd(
    "/remove-dir",
    Group::Files,
    "NAME",
    "leave a folder out: chook starts again without it",
  )
  .see("/folders"),
  // Helpers.
  cmd(
    "/helpers",
    Group::Helpers,
    "",
    "this session's helpers: state, what they do, tokens, cost, time",
  )
  .now()
  .see("/help helpers"),
  cmd(
    "/agents",
    Group::Helpers,
    "",
    "helper agents of this project and their state",
  )
  .now()
  .see("/workspaces"),
  cmd(
    "/watch",
    Group::Helpers,
    "NAME",
    "watch a helper: its output, live, and the box talks to it",
  )
  .values(Values::Helpers)
  .now()
  .help("Esc on the empty box, Alt+0 or /main go back.")
  .see("/main, Alt+1 … Alt+9"),
  cmd(
    "/main",
    Group::Helpers,
    "",
    "back to the main agent from a helper's view",
  )
  .now(),
  cmd(
    "/answer",
    Group::Helpers,
    "NAME TEXT",
    "answer a helper's question yourself (the panel shows ? at it)",
  )
  .values(Values::Helpers)
  .now()
  .examples(&[("/answer api use cents", "")]),
  cmd(
    "/cancel",
    Group::Helpers,
    "NAME",
    "stop a helper; its changes so far are kept",
  )
  .values(Values::Helpers)
  .now(),
  cmd(
    "/nick",
    Group::Helpers,
    "NAME NEW",
    "give a helper a new short name",
  )
  .values(Values::Helpers)
  .now()
  .examples(&[("/nick login auth", "")]),
  cmd(
    "/merge",
    Group::Helpers,
    "NAME",
    "review a helper's changes and merge them into the project",
  )
  .values(Values::Helpers)
  .see("/drop, /workspaces"),
  cmd(
    "/drop",
    Group::Helpers,
    "NAME",
    "delete a helper's workspace (asks first)",
  )
  .values(Values::Helpers)
  .see("/merge"),
  cmd(
    "/prune",
    Group::Helpers,
    "[stale]",
    "delete merged workspaces; stale: those never merged and unchanged \
     for days (asks first)",
  )
  .values(Values::Words(PRUNE_WORDS))
  .see("/workspaces, /drop"),
  cmd(
    "/workspaces",
    Group::Helpers,
    "",
    "manage helper workspaces: state, changes, size; merge, resume, \
     rename, open, drop, prune",
  ),
  cmd(
    "/orchestrate",
    Group::Helpers,
    "[on|off]",
    "the model as orchestrator: it plans and hands the work to helpers",
  )
  .values(Values::Words(ON_OFF)),
  cmd(
    "/board",
    Group::Helpers,
    "[KIND|WORDS|keep ID…]",
    "the team board of helpers and orchestrator: all, one kind, a search, \
     or keep entries as project notes",
  )
  .values(Values::Words(&[(
    "keep",
    "keep entries as project notes: /board keep ID…",
  )]))
  .now(),
  // The model's commands.
  cmd(
    "/commands",
    Group::Commands,
    "",
    "the commands the model ran: state, time, output size",
  )
  .now()
  .see("/help commands, /output, /stop"),
  cmd(
    "/output",
    Group::Commands,
    "[ID]",
    "the whole output of a command (the last one without an ID; also Ctrl+O)",
  )
  .now(),
  cmd(
    "/stop",
    Group::Commands,
    "ID",
    "stop a running command and everything it started",
  )
  .now(),
  // Setup.
  cmd(
    "/login",
    Group::Setup,
    "[provider]",
    "enter an API key, keep it, and switch to that provider (also /api)",
  )
  .alias(&["/api"])
  .values(Values::Providers)
  .see("/logout, chook --providers"),
  cmd(
    "/logout",
    Group::Setup,
    "[provider]",
    "remove a stored API key (asks first)",
  )
  .values(Values::Providers),
  cmd(
    "/mcp",
    Group::Setup,
    "[NAME]",
    "MCP servers: their state, tools and prompts; approve a project's, \
     switch one off or on, restart it (/mcp:SERVER:PROMPT runs a prompt)",
  ),
  cmd(
    "/hooks",
    Group::Setup,
    "[approve NAME|all]",
    "hooks: what runs on which event, and approving a project's hooks",
  )
  .values(Values::Words(&[(
    "approve",
    "let a project's hook run: /hooks approve NAME (or all)",
  )]))
  .now(),
  cmd(
    "/skills",
    Group::Setup,
    "",
    "the skills the model can load, and the custom commands",
  )
  .now(),
  // Display & other.
  cmd(
    "/help",
    Group::Display,
    "[command|topic|question]",
    "the commands; /help NAME for one command or topic, /help QUESTION \
     looks it up in chook's documentation",
  )
  .alias(&["/?"])
  .values(Values::Help)
  .now()
  .help(
    "/help all lists every command with what it does. Words that are no \
     command or topic are looked up in chook's documentation, without the \
     model: the best sections, where to read on, and where this computer \
     keeps chook's files (chook help QUESTION in the shell does the same).",
  )
  .examples(&[
    ("/help model", "the details of /model"),
    ("/help keys", "the keys of the input box"),
    ("/help all", "every command in one list"),
    (
      "/help add a folder to the project",
      "the documentation on it",
    ),
  ]),
  cmd(
    "/theme",
    Group::Display,
    "[name]",
    "switch the colour theme (a list without a name)",
  )
  .values(Values::Themes)
  .now_with_argument(),
  cmd(
    "/version",
    Group::Display,
    "",
    "chook's version, build, installation, updates and folders (also \
     /about)",
  )
  .alias(&["/about"])
  .now()
  .help(
    "The version and the commit it was built from, the protocol, how \
     chook was installed, whether a newer release is known, and where the \
     config file and the data folder are. The same as `chook version` in \
     a shell; `chook version --check` asks GitHub right away.",
  )
  .see("chook version, chook update"),
  cmd("/cluck", Group::Display, "", "a chicken fact").now(),
  cmd("/egg", Group::Display, "", "a surprise").hidden().now(),
];

/// A topic of `/help` that is not a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Topic {
  pub name: &'static str,
  pub about: &'static str,
  pub help: &'static str,
}

/// The topics of `/help TOPIC`. `keys` is the clients' own: they add
/// their keys to its text.
pub const TOPICS: &[Topic] = &[
  Topic {
    name: "keys",
    about: "the keys of the input box",
    help: "",
  },
  Topic {
    name: "modes",
    about: "what the model may do without asking",
    help: "The mode says what the model may do without asking:\n\
      \x20 chat       no file tools, a plain chat\n\
      \x20 plan       read-only: list, read and search\n\
      \x20 ask        reads are free, every change asks\n\
      \x20 auto-edit  changes inside the folder apply without asking; \
      helpers ask (the default)\n\
      \x20 yolo       everything without asking (the sandbox still \
      applies)\n\
      Shift+Tab goes to the next mode, stricter first. /mode NAME \
      switches; /mode NAME --default keeps it for new sessions. \
      /permissions shows the rules that apply. More: docs/permissions.md.",
  },
  Topic {
    name: "helpers",
    about: "other agents that work on parts of the task",
    help: "Helpers are agents the model starts for parts of the work, each \
      in its own copy of the project (a workspace). The panel under the \
      status line lists them.\n\
      \x20 /helpers         what they do, tokens, cost\n\
      \x20 /watch NAME      their output; the box talks to them (Esc back)\n\
      \x20 /answer NAME T   answer a helper's question\n\
      \x20 /cancel NAME     stop one; its changes are kept\n\
      \x20 /merge NAME      review its changes and take them\n\
      \x20 /drop NAME       delete its workspace\n\
      \x20 /prune [stale]   delete merged (or stale) workspaces\n\
      \x20 /orchestrate on  the model plans and hands the work out\n\
      Keys: Alt+Down and Alt+Up select a helper, Alt+1 … Alt+9 watch one. \
      More: docs/subagents.md.",
  },
  Topic {
    name: "memory",
    about: "what chook remembers between conversations",
    help: "chook remembers two kinds of things between conversations: \
      instruction files you write (CHOOK.md; AGENTS.md, CLAUDE.md and the \
      like are read too) and facts the model saves as it works (a \
      preference, a correction, a decision). All of it stays on your \
      computer.\n\
      \x20 /memory        browse, search, move and forget facts\n\
      \x20 /instructions  which instruction files apply; edit yours\n\
      \x20 /init          the model proposes a CHOOK.md for the project\n\
      \x20 /documents     large files kept for searching\n\
      --no-memory starts a session without it. More: docs/memory.md.",
  },
  Topic {
    name: "commands",
    about: "the commands the model runs, and their network",
    help: "The model runs commands (builds, tests, git) in a sandbox of \
      their own: the session's folders only, and by default HTTPS only \
      (port 443, no SSH). With [run] network = \"none\" they get no \
      network, except the commands in [run] network_commands (git clone, \
      fetch and pull by default). When a command fails for lack of \
      network, chook asks to run it again with it: y once, s for the \
      session, p always, n no.\n\
      \x20 /commands  what ran: state, time, output size\n\
      \x20 /output    the whole output of one (Ctrl+O: the last)\n\
      \x20 /stop ID   stop one and everything it started\n\
      More: docs/commands.md.",
  },
  Topic {
    name: "limits",
    about: "how long a question may run, and what it may cost",
    help: "A question has no hard cap. After 200 rounds of tool calls \
      ([agent] max_rounds) chook asks whether to go on: Enter for as many \
      again, n stops and the model sums up. A model that repeats the same \
      call is told so; if it goes on circling, chook asks too. [agent] \
      max_turn_cost asks once a question has cost that many dollars. A \
      project's config can only lower these. Scripts have --max-turns \
      and --max-cost. More: docs/agent.md.",
  },
  Topic {
    name: "steering",
    about: "typing while the model works",
    help: "While the model works the box stays yours. Enter queues the \
      message: it goes to the model after its current step, or starts \
      the next turn. Up or Esc in the empty box takes the last queued \
      message back; Esc with nothing queued stops the answer, and so \
      does Ctrl+C. Commands that only show something run at once; those \
      that need the session idle wait for the end of the turn, marked \
      (after this turn) in the list and above the box. More: \
      docs/agent.md.",
  },
];

fn slashed(name: &str) -> String {
  if name.starts_with('/') {
    name.to_string()
  } else {
    format!("/{name}")
  }
}

/// The command `name` (`/model`, `model` or an alias), hidden ones too.
pub fn find(name: &str) -> Option<&'static Command> {
  COMMANDS.iter().find(|c| c.is(name))
}

/// The topic `name`.
pub fn topic(name: &str) -> Option<&'static Topic> {
  let name = name.trim().to_ascii_lowercase();
  TOPICS.iter().find(|t| t.name == name)
}

/// Whether `line` (a command as typed) runs at once while the model
/// works. Custom commands and unknown names wait.
pub fn runs_while_busy(line: &str) -> bool {
  let line = line.trim();
  let (name, arg) = match line.split_once(char::is_whitespace) {
    Some((name, arg)) => (name, arg.trim()),
    None => (line, ""),
  };
  find(name).is_some_and(|c| c.busy.runs_now(!arg.is_empty()))
}

/// How well `query` fits a thing called `name` that does `about`, lower
/// is better; None when it does not fit at all. 0: the name itself; 1:
/// the name starts with it; 2: the name contains it; from three letters
/// on also 3: the name starts with its first and has the others in
/// order; 4: a word of `about` starts with it. Case does not matter; a
/// leading slash on either is ignored.
pub fn score(query: &str, name: &str, about: &str) -> Option<u8> {
  let q = query.trim_start_matches('/').to_lowercase();
  let n = name.trim_start_matches('/').to_lowercase();
  if q.is_empty() {
    return Some(1);
  }
  if n == q {
    return Some(0);
  }
  if n.starts_with(&q) {
    return Some(1);
  }
  if n.contains(&q) {
    return Some(2);
  }
  let long = q.chars().count() >= 3;
  if long && n.starts_with(&q[..1]) && subsequence(&q, &n) {
    return Some(3);
  }
  let about = about.to_lowercase();
  let word = about
    .split(|c: char| !c.is_alphanumeric())
    .any(|w| !w.is_empty() && w.starts_with(&q));
  (long && word).then_some(4)
}

/// Whether the characters of `q` appear in `s` in order.
fn subsequence(q: &str, s: &str) -> bool {
  let mut chars = s.chars();
  q.chars().all(|c| chars.any(|d| d == c))
}

/// The commands that fit `query` (what is typed after the slash), best
/// first; equally good ones in the order of the catalogue. A hidden
/// command only when typed in full; an alias counts like the name.
pub fn matches(query: &str) -> Vec<&'static Command> {
  ranked(query).into_iter().map(|(_, c)| c).collect()
}

/// [`matches`] with each command's [`score`].
pub fn ranked(query: &str) -> Vec<(u8, &'static Command)> {
  let mut found: Vec<(u8, usize, &'static Command)> = COMMANDS
    .iter()
    .enumerate()
    .filter_map(|(i, c)| {
      if c.hidden {
        return c.is(query).then_some((0, i, c));
      }
      let by_alias = c
        .aliases
        .iter()
        .filter_map(|a| score(query, a, "").filter(|s| *s <= 1))
        .min();
      let s = [score(query, c.name, c.about), by_alias]
        .into_iter()
        .flatten()
        .min()?;
      Some((s, i, c))
    })
    .collect();
  found.sort_by_key(|(s, i, _)| (*s, *i));
  found.into_iter().map(|(s, _, c)| (s, c)).collect()
}

/// The commands that `name` (an unknown one, as typed) may have been
/// meant as, best first, at most three: names that fit it, then names a
/// typo or two away.
pub fn closest(name: &str) -> Vec<&'static str> {
  let q = name.trim_start_matches('/').to_lowercase();
  if q.is_empty() {
    return Vec::new();
  }
  // Typos, then how much is missing, then the catalogue's order.
  let mut found: Vec<(usize, usize, usize, &'static str)> = Vec::new();
  for (i, c) in COMMANDS.iter().enumerate().filter(|(_, c)| !c.hidden) {
    let best = std::iter::once(c.name)
      .chain(c.aliases.iter().copied())
      .filter_map(|n| {
        let n = n.trim_start_matches('/');
        let typo = distance(&q, n);
        if n.starts_with(&q) || q.starts_with(n) {
          Some(0)
        } else if typo <= 2.min(n.len() / 2) {
          Some(typo)
        } else {
          None
        }
      })
      .min();
    if let Some(d) = best {
      let missing = c.name.len().abs_diff(q.len() + 1);
      found.push((d, missing, i, c.name));
    }
  }
  found.sort();
  found.into_iter().take(3).map(|(.., n)| n).collect()
}

/// The edit distance between `a` and `b` (insert, delete, replace).
fn distance(a: &str, b: &str) -> usize {
  let b: Vec<char> = b.chars().collect();
  let mut row: Vec<usize> = (0..=b.len()).collect();
  for (i, ca) in a.chars().enumerate() {
    let mut prev = row[0];
    row[0] = i + 1;
    for (j, cb) in b.iter().enumerate() {
      let next = (prev + usize::from(ca != *cb))
        .min(row[j] + 1)
        .min(row[j + 1] + 1);
      prev = row[j + 1];
      row[j + 1] = next;
    }
  }
  row[b.len()]
}

/// The line for an unknown command: `unknown command /x. Did you mean
/// /y?` and how to send text that starts with a slash.
pub fn unknown(name: &str) -> String {
  let close = closest(name);
  let hint = match close.as_slice() {
    [] => String::new(),
    [one] => format!(" Did you mean {one}?"),
    [rest @ .., last] => {
      format!(" Did you mean {} or {last}?", rest.join(", "))
    }
  };
  format!(
    "unknown command {name}.{hint} /help lists the commands; to send a \
     message that starts with /, write // or a space first."
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  fn names(list: &[&Command]) -> Vec<&'static str> {
    list.iter().map(|c| c.name).collect()
  }

  #[test]
  fn names_and_aliases_are_unique_and_slashed() {
    let mut all: Vec<&str> = Vec::new();
    for c in COMMANDS {
      assert!(c.name.starts_with('/'), "{}", c.name);
      assert!(!c.about.is_empty(), "{} says what it does", c.name);
      for n in std::iter::once(&c.name).chain(c.aliases) {
        assert!(!all.contains(n), "{n} twice");
        all.push(n);
      }
    }
    for t in TOPICS {
      assert!(!t.about.is_empty());
    }
  }

  #[test]
  fn finds_by_name_alias_and_without_the_slash() {
    assert_eq!(find("/model").unwrap().name, "/model");
    assert_eq!(find("model").unwrap().name, "/model");
    assert_eq!(find("/quit").unwrap().name, "/exit");
    assert_eq!(find("/cost").unwrap().name, "/usage");
    assert_eq!(find("/?").unwrap().name, "/help");
    assert!(find("/nope").is_none());
    assert!(topic("Keys").is_some());
  }

  #[test]
  fn version_and_its_alias_about_are_in_the_catalogue() {
    let c = find("/about").expect("/about");
    assert_eq!(c.name, "/version");
    assert_eq!(c.group, Group::Display);
    // Only shows something: at once, also during a turn.
    assert_eq!(c.busy, Busy::Now);
    assert!(!c.required() && !c.hidden);
    assert!(c.help.contains("chook version"), "{}", c.help);
  }

  #[test]
  fn required_arguments() {
    let req = |n: &str| find(n).unwrap().required();
    assert!(!req("/model"));
    assert!(!req("/help"));
    assert!(!req("/board"));
    assert!(req("/rename"));
    assert!(req("/nick"));
    assert!(req("/add-dir"));
    assert!(!req("/clear"));
  }

  #[test]
  fn ranking_puts_the_name_before_fuzzy_and_description_hits() {
    assert_eq!(names(&matches("mo"))[..3], ["/model", "/models", "/mode"]);
    // Two letters: names only, no letters scattered over a name.
    assert_eq!(names(&matches("mo"))[3..], ["/memory", "/remove-dir"]);
    assert_eq!(names(&matches("model"))[..2], ["/model", "/models"]);
    let he = names(&matches("he"));
    assert_eq!(he[..2], ["/helpers", "/help"]);
    // `/mdl` has the letters of /model in order.
    assert_eq!(names(&matches("mdl"))[0], "/model");
    // A word of the description: `/key` finds /login ("an API key").
    assert!(names(&matches("key")).contains(&"/login"));
    // An alias counts as the name.
    assert_eq!(names(&matches("quit")), ["/exit"]);
    assert_eq!(names(&matches("cost"))[0], "/usage");
    // Hidden ones only in full.
    assert!(!names(&matches("eff")).contains(&"/effort"));
    assert_eq!(names(&matches("effort"))[0], "/effort");
    assert!(names(&matches("eg")).iter().all(|n| *n != "/egg"));
    // Everything visible for a bare slash, in catalogue order.
    let all = matches("");
    assert_eq!(all.len(), COMMANDS.iter().filter(|c| !c.hidden).count());
    assert_eq!(all[0].name, COMMANDS[0].name);
    assert!(matches("zzzz").is_empty());
  }

  #[test]
  fn scores() {
    assert_eq!(score("mo", "/model", ""), Some(1));
    assert_eq!(score("/model", "model", ""), Some(0));
    assert_eq!(score("del", "/model", ""), Some(2));
    assert_eq!(score("mdl", "/model", ""), Some(3));
    assert_eq!(score("del", "/xdel", ""), Some(2));
    assert_eq!(score("swi", "/x", "switch it"), Some(4));
    assert_eq!(
      score("s", "/x", "switch it"),
      None,
      "one letter: names only"
    );
    assert_eq!(score("", "/x", ""), Some(1));
    assert_eq!(score("zz", "/model", "the model"), None);
  }

  #[test]
  fn unknown_commands_suggest_the_closest() {
    assert_eq!(closest("/usge"), ["/usage"]);
    assert_eq!(closest("/modle"), ["/mode", "/model", "/models"]);
    assert_eq!(closest("/hel")[0], "/help");
    assert!(closest("/xyzzy").is_empty());
    let line = unknown("/usge");
    assert!(line.contains("unknown command /usge. Did you mean /usage?"));
    assert!(line.contains("// or a space"), "{line}");
  }

  #[test]
  fn busy_commands() {
    assert!(runs_while_busy("/help"));
    assert!(runs_while_busy("/? model"));
    assert!(runs_while_busy("/mode plan"));
    assert!(!runs_while_busy("/mode"));
    assert!(!runs_while_busy("/model x"));
    assert!(!runs_while_busy("/review"));
  }
}
