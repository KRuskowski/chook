//! `chook memory ...`: the memory from the shell, without starting a
//! chat. Search it, list it, look at a fact, forget, move between layers,
//! edit a fact in your editor, mark reminders done, and see per layer how
//! much is kept. The older `chook --memory stats | export DIR | import
//! DIR | fetch-model` still work.
//!
//! The project is the one of the current folder, as a chat started there
//! sees it (`--project DIR` picks another, `--project NAME` a saved
//! project of several folders; `--all-projects` lists and searches every
//! layer). Output is plain text, coloured only on a
//! terminal; without a terminal every fact is one tab-separated line, and
//! `--json` prints the shapes of the `memory/*` protocol methods.
//!
//! This runs outside any session, so nothing here is sandboxed: like
//! `/memory` in a chat it is the user's own action. A layer is opened
//! only for the moment a command reads or writes it, so a running chat
//! is not held up, also not while `edit` waits for the editor; `edit`
//! saves only over the version it showed.

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand};

use chook_core::memory::embed::{self, LOCAL_MODEL};
use chook_core::memory::engine::{Memory, dir};
use chook_core::memory::{
  Fact, FactDetails, Kind, MemoryAccess, RegionKind, RegionSet, Via, export,
};
use chook_protocol as p;

/// The old form's usage, for `chook --memory` with wrong arguments.
pub const USAGE: &str = "usage: chook --memory stats | export DIR | import DIR | fetch-model \
   (or chook memory --help)";

/// The word that starts the memory commands: `chook memory ...`.
pub const ARG: &str = "memory";

const COMMANDS: &[&str] = &[
  "search",
  "list",
  "show",
  "forget",
  "promote",
  "demote",
  "edit",
  "reminders",
  "done",
  "stats",
  "export",
  "import",
  "fetch-model",
  "help",
];

/// True when the command line asks for the memory commands: `chook
/// memory` followed by nothing, an option or one of its commands
/// (`chook memory leaks in rust?` is still a question).
pub fn wanted(args: &[OsString]) -> bool {
  args.get(1).is_some_and(|a| a == ARG)
    && args.get(2).is_none_or(|a| {
      let a = a.to_string_lossy();
      a.starts_with('-') || COMMANDS.contains(&a.as_ref())
    })
}

#[derive(Debug, Parser)]
#[command(
  name = "chook memory",
  about = "What chook remembers: search it, list it, tidy it up",
  after_help = "The project is the one of the current folder; --project \
                picks another. Without a terminal, facts come one per \
                line, tab-separated; --json prints the protocol's shapes."
)]
struct MemoryCli {
  #[command(subcommand)]
  cmd: Cmd,
  #[command(flatten)]
  scope: Scope,
}

#[derive(Debug, Clone, Default, Args)]
struct Scope {
  /// The project whose memory to use: a folder, or the name of a saved
  /// project of several folders (default: this folder).
  #[arg(long, global = true, value_name = "DIR|NAME")]
  project: Option<PathBuf>,
  /// Every layer of every project (list, search, stats).
  #[arg(long, global = true)]
  all_projects: bool,
  /// JSON instead of text, for scripts.
  #[arg(long, global = true)]
  json: bool,
}

#[derive(Debug, Subcommand)]
enum Cmd {
  /// Find facts by words and meaning, best first, with why each was found.
  Search {
    /// Words, a question or a file name.
    #[arg(required = true, num_args = 1..)]
    query: Vec<String>,
    /// Only this layer: global, project, workspace or agent.
    #[arg(long, value_name = "LAYER")]
    layer: Option<String>,
    /// Only this kind: user, feedback, project, reference, note, reminder.
    #[arg(long)]
    kind: Option<String>,
    /// At most this many (1 to 50).
    #[arg(long, default_value_t = 10)]
    limit: usize,
  },
  /// The facts, by layer.
  List {
    #[arg(long, value_name = "LAYER")]
    layer: Option<String>,
    #[arg(long)]
    kind: Option<String>,
    /// Only the open reminders.
    #[arg(long)]
    reminders: bool,
    /// Also facts replaced by newer ones.
    #[arg(long)]
    superseded: bool,
  },
  /// One fact in full: its text, links, what it is about.
  Show { name: String },
  /// Delete facts for good (asks first unless --yes).
  Forget {
    #[arg(required = true, num_args = 1..)]
    names: Vec<String>,
    /// Do not ask.
    #[arg(short, long)]
    yes: bool,
  },
  /// Keep facts more widely: an agent's or workspace's note for the
  /// project, a project's fact for every project.
  Promote {
    #[arg(required = true, num_args = 1..)]
    names: Vec<String>,
    /// project or global (default: the next wider layer).
    #[arg(long, value_name = "LAYER")]
    to: Option<String>,
  },
  /// Keep facts more narrowly: a global fact for this project only, a
  /// project's fact for the main agent only.
  Demote {
    #[arg(required = true, num_args = 1..)]
    names: Vec<String>,
    /// project or agent (default: the next narrower layer).
    #[arg(long, value_name = "LAYER")]
    to: Option<String>,
  },
  /// Open a fact in your editor ($VISUAL, $EDITOR) as Markdown.
  Edit { name: String },
  /// The open reminders, with when each comes up.
  Reminders,
  /// Mark reminders done (or open again with --undo).
  Done {
    #[arg(required = true, num_args = 1..)]
    names: Vec<String>,
    #[arg(long)]
    undo: bool,
  },
  /// Per layer: facts, size on disk, oldest and newest, vectors; and the
  /// model for meaning search.
  Stats,
  /// Every layer as a folder of Markdown files.
  Export { dir: PathBuf },
  /// Markdown files back in (also a Claude Code memory folder).
  Import { dir: PathBuf },
  /// Download the local model for meaning search once.
  FetchModel,
}

/// `chook memory ARGS` (the arguments after `memory`).
pub fn main(args: Vec<OsString>) -> ExitCode {
  let mut all = vec![OsString::from("chook memory")];
  all.extend(args);
  let cli = match MemoryCli::try_parse_from(all) {
    Ok(c) => c,
    Err(e) => e.exit(),
  };
  crate::trace::init();
  let result = data_dir().and_then(|data| {
    let cwd = std::env::current_dir().context("cannot find this folder")?;
    let out = Out::stdout(cli.scope.json, meaning_mode());
    run_cmd(cli.cmd, &cli.scope, &dir(&data), &cwd, &out, &mut Terminal)
  });
  match result {
    Ok(text) => {
      if !text.is_empty() {
        println!("{text}");
      }
      ExitCode::SUCCESS
    }
    Err(e) => {
      let style = crate::error_style();
      eprintln!("{}error:{} {e:#}", style.render(), style.render_reset());
      ExitCode::FAILURE
    }
  }
}

fn data_dir() -> Result<PathBuf> {
  chook_core::config::data_dir().context("this system has no data folder")
}

/// The old `--memory CMD [ARG]`, using the memory in `data_dir`.
pub fn run(args: &[String], data_dir: &Path) -> Result<String> {
  let cmd = match args {
    [c] if c == "stats" => Cmd::Stats,
    [c] if c == "fetch-model" => Cmd::FetchModel,
    [c, path] if c == "export" => Cmd::Export { dir: path.into() },
    [c, path] if c == "import" => Cmd::Import { dir: path.into() },
    _ => bail!("{USAGE}"),
  };
  let cwd = std::env::current_dir().unwrap_or_else(|_| data_dir.into());
  // As before: every layer.
  let scope = Scope {
    all_projects: true,
    ..Scope::default()
  };
  let out = Out::stdout(false, meaning_mode());
  run_cmd(cmd, &scope, &dir(data_dir), &cwd, &out, &mut Terminal)
}

/// How to print (JSON, colours, one line per fact), and the config's
/// meaning search.
#[derive(Debug, Clone, Copy)]
struct Out {
  json: bool,
  colors: bool,
  /// A terminal: aligned and grouped; else tab-separated lines.
  terminal: bool,
  /// `local`, `off` or `provider` (see [`meaning_mode`]).
  meaning: &'static str,
}

impl Out {
  fn stdout(json: bool, meaning: &'static str) -> Out {
    Out {
      json,
      colors: crate::chat::stdout_colors(),
      terminal: std::io::stdout().is_terminal(),
      meaning,
    }
  }

  fn paint(&self, style: anstyle::Style, text: &str) -> String {
    if self.colors {
      format!("{}{text}{}", style.render(), style.render_reset())
    } else {
      text.to_string()
    }
  }

  fn dim(&self, text: &str) -> String {
    self.paint(anstyle::Style::new().dimmed(), text)
  }

  fn bold(&self, text: &str) -> String {
    self.paint(anstyle::Style::new().bold(), text)
  }

  fn accent(&self, text: &str) -> String {
    self.paint(
      anstyle::Style::new()
        .fg_color(Some(anstyle::AnsiColor::Yellow.into()))
        .bold(),
      text,
    )
  }
}

/// Asks yes/no questions and runs the editor (a terminal, or a script in
/// tests).
trait Ask {
  /// `None` when there is nobody to ask.
  fn confirm(&mut self, question: &str) -> Option<bool>;
  /// The text after editing, `None` when it was left empty or the editor
  /// failed (with why on stderr).
  fn edit(&mut self, text: &str) -> Result<Option<String>>;
}

struct Terminal;

impl Ask for Terminal {
  fn confirm(&mut self, question: &str) -> Option<bool> {
    if !std::io::stdin().is_terminal() {
      return None;
    }
    eprint!("{question}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    Some(matches!(line.trim(), "y" | "Y" | "yes" | "j" | "ja"))
  }

  fn edit(&mut self, text: &str) -> Result<Option<String>> {
    use chook_core::editor::{self, Edited};
    match editor::edit(&editor::editor(), text)? {
      Edited::Text(t) => Ok(Some(t)),
      Edited::Kept(why) => {
        eprintln!("{why}");
        Ok(None)
      }
    }
  }
}

/// The memory handle for a command.
struct Target<'a> {
  dir: &'a Path,
  root: PathBuf,
  all: bool,
}

impl Target<'_> {
  /// A handle that may `write` (creating the project's layer if needed),
  /// else a read-only one, which changes nothing.
  fn open(&self, write: bool) -> Result<Memory> {
    if self.all {
      return Memory::open_admin_with(self.dir, vectors());
    }
    let ctx = chook_core::memory::session::context_for(&self.root);
    let access = if write {
      MemoryAccess::main()
    } else {
      MemoryAccess::read_only()
    };
    Memory::open_with(self.dir, &ctx, access, "user", vectors())
  }
}

fn vectors() -> Option<chook_core::memory::store::VectorModel> {
  Some(LOCAL_MODEL.vector_model())
}

/// Whether the config switches meaning search off or to a provider
/// (which `chook memory` does not call: it would send the query).
fn meaning_mode() -> &'static str {
  use chook_core::config::EmbeddingsConfig;
  let file = chook_core::config::load_file_config().ok();
  match file
    .as_ref()
    .and_then(|f| f.memory.as_ref())
    .and_then(|m| m.embeddings.as_ref())
  {
    Some(EmbeddingsConfig::Name(n)) if n == "off" => "off",
    Some(EmbeddingsConfig::Provider(_)) => "provider",
    _ => "local",
  }
}

/// Loads the local model for meaning search when it is there and wanted;
/// a note when recall matches words only.
fn with_meaning(m: &mut Memory, dir: &Path, mode: &str) -> Option<String> {
  match mode {
    "off" => return None,
    "provider" => {
      return Some(
        "meaning search uses your provider, which chook memory does not \
         call; matching words only"
          .into(),
      );
    }
    _ => {}
  }
  if !embed::model_present(dir, &LOCAL_MODEL) {
    return Some(
      "the local model is not downloaded (chook memory fetch-model); \
       matching words only"
        .into(),
    );
  }
  let local = embed::LocalEmbedder::new(dir, LOCAL_MODEL, false);
  if let Err(e) = local.load_now() {
    return Some(format!("meaning search is off ({e:#})"));
  }
  let local: Arc<dyn embed::Embedder> = Arc::new(local);
  // Facts saved while the model was not there have no vector yet, and
  // would be found by words only: they get one now (what a session
  // would do in the background), in every layer.
  if let Err(e) = fill_vectors(dir, &local) {
    return Some(format!("cannot store the vectors ({e:#})"));
  }
  m.set_embedder(Some(local));
  None
}

/// Gives every fact without a current vector one.
fn fill_vectors(dir: &Path, e: &Arc<dyn embed::Embedder>) -> Result<usize> {
  let mut admin = Memory::open_admin_with(dir, vectors())?;
  admin.set_embedder(Some(Arc::clone(e)));
  let mut stored = 0;
  loop {
    let todo = admin.vector_todo(256)?;
    if todo.is_empty() {
      return Ok(stored);
    }
    let texts: Vec<String> = todo.iter().map(|t| t.text.clone()).collect();
    let items: Vec<_> = todo
      .iter()
      .zip(e.passages(&texts)?)
      .map(|(t, v)| (t.id, t.hash, v))
      .collect();
    let n = admin.store_vectors(&**e, &items)?;
    if n == 0 {
      return Ok(stored);
    }
    stored += n;
  }
}

fn parse_layer(text: Option<&str>) -> Result<RegionSet> {
  Ok(match text {
    Some(l) => RegionSet::of(&[RegionKind::parse(l)?]),
    None => RegionSet::ALL,
  })
}

fn parse_kind(text: Option<&str>) -> Result<Option<Kind>> {
  text.map(Kind::parse).transpose()
}

fn run_cmd(
  cmd: Cmd,
  scope: &Scope,
  dir: &Path,
  cwd: &Path,
  out: &Out,
  ask: &mut dyn Ask,
) -> Result<String> {
  let root = match &scope.project {
    Some(p) => project_root(p, cwd)?,
    None => chook_core::paths::canonical(cwd).unwrap_or_else(|_| cwd.into()),
  };
  let t = Target {
    dir,
    root,
    all: scope.all_projects,
  };
  match cmd {
    Cmd::Search {
      query,
      layer,
      kind,
      limit,
    } => {
      let mut m = t.open(false)?;
      let note = with_meaning(&mut m, dir, out.meaning);
      let found = m.search(
        &query.join(" "),
        parse_layer(layer.as_deref())?,
        parse_kind(kind.as_deref())?,
        limit.clamp(1, 50),
      )?;
      if let Some(n) = note.or_else(|| m.recall_note())
        && !out.json
      {
        eprintln!("{}", out.dim(&n));
      }
      if out.json {
        let r = p::MemoryRecallResult {
          results: found
            .iter()
            .map(chook_core::proto::memory_recalled)
            .collect(),
        };
        return Ok(serde_json::to_string_pretty(&r)?);
      }
      Ok(search_text(&found, out))
    }
    Cmd::List {
      layer,
      kind,
      reminders,
      superseded,
    } => {
      let m = t.open(false)?;
      let mut facts = if reminders {
        m.open_reminders()?
      } else {
        m.list(parse_layer(layer.as_deref())?, superseded)?
      };
      if let Some(k) = parse_kind(kind.as_deref())? {
        facts.retain(|f| f.kind == k);
      }
      if out.json {
        let list: Vec<p::MemoryFact> =
          facts.iter().map(chook_core::proto::memory_fact).collect();
        return Ok(serde_json::to_string_pretty(&list)?);
      }
      Ok(list_text(&m, &facts, out)?)
    }
    Cmd::Show { name } => {
      let m = t.open(false)?;
      let d = m.details(&name)?;
      if out.json {
        let d = chook_core::proto::memory_details(&d);
        return Ok(serde_json::to_string_pretty(&d)?);
      }
      Ok(details_text(&d, out))
    }
    Cmd::Forget { names, yes } => {
      let mut m = t.open(true)?;
      let mut facts = Vec::new();
      for n in &names {
        facts.push(m.details(n)?.fact);
      }
      if !yes {
        let list: Vec<String> = facts
          .iter()
          .map(|f| format!("[{}] ({})", f.name, f.region_label))
          .collect();
        let question = format!("forget {}? [y/N] ", list.join(", "));
        match ask.confirm(&question) {
          Some(true) => {}
          Some(false) => return Ok("nothing forgotten".into()),
          None => bail!("nobody to ask: add --yes to forget without asking"),
        }
      }
      let refs: Vec<String> = facts.iter().map(Fact::reference).collect();
      bulk_text(&m.forget_many(&refs), "forgot", out)
    }
    Cmd::Promote { names, to } => {
      let mut m = t.open(true)?;
      move_cmd(&mut m, &names, to.as_deref(), true, out)
    }
    Cmd::Demote { names, to } => {
      let mut m = t.open(true)?;
      move_cmd(&mut m, &names, to.as_deref(), false, out)
    }
    Cmd::Edit { name } => {
      let before = t.open(false)?.details(&name)?;
      let Some(text) = ask.edit(&export::editable(&before))? else {
        return Ok(format!("[{}] is unchanged", before.fact.name));
      };
      let change = export::parse_editable(&text)?;
      let mut m = t.open(true)?;
      let reference = before.fact.reference();
      let now = m.details(&reference)?;
      if now.fact.row != before.fact.row {
        let saved = keep_text(t.dir, &text)?;
        bail!(
          "[{}] was changed elsewhere while you edited it; nothing saved. \
           Your text is in {}",
          before.fact.name,
          saved.display()
        );
      }
      let fact = m.edit(&reference, change)?;
      if out.json {
        let r = p::MemoryFactResult {
          fact: chook_core::proto::memory_fact(&fact),
        };
        return Ok(serde_json::to_string_pretty(&r)?);
      }
      Ok(format!("saved [{}] ({})", fact.name, fact.region_label))
    }
    Cmd::Reminders => {
      let m = t.open(false)?;
      let facts = m.open_reminders()?;
      if out.json {
        let list: Vec<p::MemoryFact> =
          facts.iter().map(chook_core::proto::memory_fact).collect();
        return Ok(serde_json::to_string_pretty(&list)?);
      }
      Ok(reminders_text(&facts, out))
    }
    Cmd::Done { names, undo } => {
      let mut m = t.open(true)?;
      let mut lines = Vec::new();
      for n in &names {
        let f = m.set_done(n, !undo)?;
        lines.push(if undo {
          format!("[{}] is open again", f.name)
        } else {
          format!("[{}] is done", f.name)
        });
      }
      Ok(lines.join("\n"))
    }
    Cmd::Stats => stats(&t, dir, out),
    Cmd::Export { dir: path } => {
      let m = Memory::open_admin(dir)?;
      let report = export::export(&m, &path)?;
      Ok(format!("{report} to {}", path.display()))
    }
    Cmd::Import { dir: path } => {
      let mut m = Memory::open_admin(dir)?;
      Ok(export::import(&mut m, &path)?.to_string())
    }
    Cmd::FetchModel => fetch_model(dir),
  }
}

/// The folder of `--project`: a folder, or the name of a saved project of
/// several folders (`chook project`), whose memory is kept under its name
/// (its first folder stands for it, as in its sessions).
fn project_root(given: &Path, cwd: &Path) -> Result<PathBuf> {
  let path = if given.is_absolute() {
    given.to_path_buf()
  } else {
    cwd.join(given)
  };
  if path.is_dir() {
    return chook_core::paths::canonical(&path)
      .with_context(|| format!("cannot find {}", path.display()));
  }
  let name = given.to_string_lossy();
  let dir = chook_core::projects::projects_dir()
    .context("this system has no config folder")?;
  let project = chook_core::projects::load(&dir, &name).with_context(|| {
    format!(
      "{} is neither a folder nor a saved project",
      given.display()
    )
  })?;
  let primary = project
    .folders
    .primary()
    .map(|f| f.path.clone())
    .with_context(|| format!("project `{name}` has no folder"))?;
  let primary = chook_core::paths::canonical(&primary)
    .with_context(|| format!("cannot find {}", primary.display()))?;
  chook_core::projects::register_named(&primary, &name);
  Ok(primary)
}

/// Moves facts one layer wider (`promote`) or narrower, or to `to`.
fn move_cmd(
  m: &mut Memory,
  names: &[String],
  to: Option<&str>,
  wider: bool,
  out: &Out,
) -> Result<String> {
  let mut report = chook_core::memory::Bulk::default();
  for name in names {
    let target = match to {
      Some(kind) => m.layer_of_kind(RegionKind::parse(kind)?),
      None if wider => m.details(name).and_then(|d| {
        m.layer_of_kind(match d.fact.region {
          RegionKind::Agent | RegionKind::Workspace => RegionKind::Project,
          RegionKind::Project => RegionKind::Global,
          RegionKind::Global => {
            bail!("[{}] is global already, the widest layer", d.fact.name)
          }
        })
      }),
      None => m.demote_target(name),
    };
    let result = target.and_then(|t| m.move_to_layer(name, t.id));
    match result {
      Ok(f) => report.done.push(f),
      Err(e) => report.failed.push((name.clone(), format!("{e:#}"))),
    }
  }
  bulk_text(&report, "moved", out)
}

fn bulk_text(
  b: &chook_core::memory::Bulk,
  verb: &str,
  out: &Out,
) -> Result<String> {
  if out.json {
    return Ok(serde_json::to_string_pretty(
      &chook_core::proto::memory_bulk(b),
    )?);
  }
  let mut lines: Vec<String> = b
    .done
    .iter()
    .map(|f| match verb {
      "moved" => format!("moved [{}] to {}", f.name, f.region_label),
      _ => format!("{verb} [{}] ({})", f.name, f.region_label),
    })
    .collect();
  for (name, why) in &b.failed {
    lines.push(format!("{name}: {why}"));
  }
  if !b.failed.is_empty() && b.done.is_empty() {
    bail!("{}", lines.join("\n"));
  }
  Ok(lines.join("\n"))
}

/// Writes text that could not be saved to a file the user can find: in
/// `kept/` of the memory folder `dir`, readable only by the user (the
/// shared temporary folder would let others read it, and a temporary
/// file would go when chook ends).
fn keep_text(dir: &Path, text: &str) -> Result<PathBuf> {
  use chook_core::scratch;
  let kept = dir.join("kept");
  scratch::private_dir(&kept)?;
  let path = kept.join(format!(
    "edit-{}.md",
    chrono::Utc::now().format("%Y%m%d-%H%M%S")
  ));
  scratch::AtomicWrite::new(&path)
    .private()
    .write(text.as_bytes())
    .with_context(|| format!("cannot write {}", path.display()))?;
  Ok(path)
}

fn stars(importance: u8) -> String {
  (0..3)
    .map(|n| if n < importance { '★' } else { '☆' })
    .collect()
}

fn day(ts: i64) -> String {
  chrono::DateTime::from_timestamp(ts, 0)
    .map(|d| d.format("%Y-%m-%d").to_string())
    .unwrap_or_default()
}

/// `3 days ago`, `5 months ago`.
fn age(now: i64, ts: i64) -> String {
  let d = (now - ts).max(0) / 86_400;
  match d {
    0 => "today".into(),
    1 => "yesterday".into(),
    2..=59 => format!("{d} days ago"),
    60..=729 => format!("{} months ago", d / 30),
    _ => format!("{} years ago", d / 365),
  }
}

fn when(f: &Fact) -> String {
  match f.reminder.as_ref().and_then(|r| r.trigger.as_ref()) {
    Some(t) => t.describe(),
    None => "any time".into(),
  }
}

fn search_text(found: &[chook_core::memory::Recalled], out: &Out) -> String {
  if found.is_empty() {
    return if out.terminal {
      out.dim("nothing found")
    } else {
      String::new()
    };
  }
  let mut lines = Vec::new();
  for (i, r) in found.iter().enumerate() {
    let f = &r.fact;
    let why = match r.via {
      Via::Meaning => "similar meaning".to_string(),
      Via::Text if r.reasons.iter().any(|x| x == "similar in meaning") => {
        "matched words, similar meaning".to_string()
      }
      Via::Text => "matched words".to_string(),
      Via::Entity => "about it".to_string(),
      Via::Link => "linked".to_string(),
      Via::Top => "important".to_string(),
    };
    if !out.terminal {
      lines.push(format!(
        "{:.3}\t{}\t{}\t{}\t{}",
        r.score, f.region_label, f.name, why, f.description
      ));
      continue;
    }
    lines.push(format!(
      "{:>2}. {}  {}  {}",
      i + 1,
      out.bold(&f.name),
      out.dim(&format!(
        "{} · {} · {} · {:.2}",
        f.kind,
        f.region_label,
        stars(f.importance),
        r.score
      )),
      out.accent(&why)
    ));
    lines.push(format!(
      "    {}",
      highlight(&f.description, &r.matched, out)
    ));
    lines.push(format!("    {}", out.dim(&r.reasons.join("; "))));
  }
  lines.join("\n")
}

/// `text` with the words in `matched` in bold colour.
fn highlight(text: &str, matched: &[String], out: &Out) -> String {
  if !out.colors || matched.is_empty() {
    return text.to_string();
  }
  let mut result = String::new();
  let mut word = String::new();
  let flush = |word: &mut String, result: &mut String| {
    if matched.iter().any(|m| *m == word.to_lowercase()) {
      result.push_str(&out.accent(word));
    } else {
      result.push_str(word);
    }
    word.clear();
  };
  for c in text.chars() {
    if c.is_alphanumeric() {
      word.push(c);
    } else {
      flush(&mut word, &mut result);
      result.push(c);
    }
  }
  flush(&mut word, &mut result);
  result
}

fn list_text(m: &Memory, facts: &[Fact], out: &Out) -> Result<String> {
  if !out.terminal {
    return Ok(
      facts
        .iter()
        .map(|f| {
          format!(
            "{}\t{}\t{}\t{}\t{}",
            f.region_label, f.name, f.kind, f.importance, f.description
          )
        })
        .collect::<Vec<_>>()
        .join("\n"),
    );
  }
  let mut lines = Vec::new();
  let mut current = String::new();
  let layers = m.layers()?;
  for f in facts {
    if f.region_label != current {
      current = f.region_label.clone();
      let n = facts.iter().filter(|g| g.region_label == current).count();
      let helper = layers.iter().any(|l| l.id == f.row.region && l.helper);
      let mut head =
        format!("{current} · {n} fact{}", if n == 1 { "" } else { "s" });
      if helper {
        head.push_str(" · a helper's own notes");
      }
      if !lines.is_empty() {
        lines.push(String::new());
      }
      lines.push(out.bold(&head));
    }
    let width = 28;
    let mut line = format!(
      "  {:<width$} {:<9} {}  {}",
      f.name,
      f.kind.as_str(),
      stars(f.importance),
      f.description
    );
    if f.kind == Kind::Reminder {
      let done = f.reminder.as_ref().is_some_and(|r| r.done_at.is_some());
      line.push_str(&out.dim(&if done {
        " (done)".to_string()
      } else {
        format!(" ({})", when(f))
      }));
    }
    if f.superseded_by.is_some() {
      line.push_str(&out.dim(" (superseded)"));
    }
    lines.push(line);
  }
  if lines.is_empty() {
    return Ok(out.dim("nothing remembered here yet"));
  }
  Ok(lines.join("\n"))
}

fn reminders_text(facts: &[Fact], out: &Out) -> String {
  if !out.terminal {
    return facts
      .iter()
      .map(|f| {
        let t = f
          .reminder
          .as_ref()
          .and_then(|r| r.trigger.as_ref())
          .map(|t| t.spec())
          .unwrap_or_default();
        format!("{}\t{}\t{t}\t{}", f.region_label, f.name, f.description)
      })
      .collect::<Vec<_>>()
      .join("\n");
  }
  if facts.is_empty() {
    return out.dim("no open reminders");
  }
  facts
    .iter()
    .map(|f| {
      format!(
        "{}  {}  {}\n    {}",
        out.bold(&f.name),
        out.accent(&when(f)),
        out.dim(&f.region_label),
        f.description
      )
    })
    .collect::<Vec<_>>()
    .join("\n")
}

fn details_text(d: &FactDetails, out: &Out) -> String {
  let f = &d.fact;
  let mut text = format!(
    "{} {}\n{}\n",
    out.bold(&format!("[{}]", f.name)),
    out.dim(&format!(
      "{} · {} · importance {} · saved {} · changed {} · by {}",
      f.kind,
      f.region_label,
      f.importance,
      day(f.created_at),
      day(f.updated_at),
      f.source
    )),
    f.description
  );
  if let Some(r) = &f.reminder {
    let state = match r.done_at {
      Some(t) => format!("done {}", day(t)),
      None => "open".into(),
    };
    text.push_str(&format!("reminder · {state} · comes up {}\n", when(f)));
  }
  if let Some((new, why)) = &d.superseded_by {
    text.push_str(&format!("superseded by [{new}]"));
    if let Some(why) = why {
      text.push_str(&format!(": {why}"));
    }
    text.push('\n');
  }
  if !f.body.is_empty() {
    text.push('\n');
    text.push_str(&f.body);
    text.push_str("\n\n");
  }
  let links = |list: &[(chook_core::memory::Rel, String)]| {
    list
      .iter()
      .map(|(rel, n)| format!("{rel} [{n}]"))
      .collect::<Vec<_>>()
      .join("; ")
  };
  let mut more = Vec::new();
  if !d.links_out.is_empty() {
    more.push(format!("links: {}", links(&d.links_out)));
  }
  if !d.links_in.is_empty() {
    more.push(format!("linked from: {}", links(&d.links_in)));
  }
  if !d.about.is_empty() {
    let about: Vec<String> = d.about.iter().map(|e| e.to_string()).collect();
    more.push(format!("about: {}", about.join(", ")));
  }
  if !d.dangling.is_empty() {
    more.push(format!("links to missing: {}", d.dangling.join(", ")));
  }
  if f.use_count > 0 {
    more.push(format!("used {} times", f.use_count));
  }
  more.push(format!("reference: {}", f.reference()));
  for line in more {
    text.push_str(&out.dim(&line));
    text.push('\n');
  }
  text.trim_end().to_string()
}

fn size(bytes: u64) -> String {
  match bytes {
    b if b < 1024 => format!("{b} B"),
    b if b < 1024 * 1024 => format!("{} KiB", b.div_ceil(1024)),
    b => format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0)),
  }
}

fn stats(t: &Target, dir: &Path, out: &Out) -> Result<String> {
  let m = t.open(false)?;
  let layers = m.layers()?;
  let mode = out.meaning;
  let present = embed::model_present(dir, &LOCAL_MODEL);
  let (meaning, note) = match mode {
    "off" => (
      "off".to_string(),
      Some("switched off ([memory] embeddings = \"off\")".to_string()),
    ),
    "provider" => ("provider".into(), None),
    _ if present => ("local".into(), None),
    _ => (
      "local".into(),
      Some(
        "the local model is not downloaded (chook memory fetch-model)".into(),
      ),
    ),
  };
  if out.json {
    let r = p::MemoryLayers {
      layers: layers.iter().map(chook_core::proto::memory_layer).collect(),
      meaning: p::MemoryMeaning {
        mode: meaning,
        ready: mode == "local" && present,
        note,
      },
    };
    return Ok(serde_json::to_string_pretty(&r)?);
  }
  let now = chrono::Utc::now().timestamp();
  let mut lines = Vec::new();
  if let Some(r) = m.migrated() {
    lines.push(r.to_string());
  }
  lines.push(out.dim(&format!("memory: {}", dir.display())));
  if !out.terminal {
    for l in &layers {
      lines.push(format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
        l.label,
        l.facts,
        l.bytes,
        l.oldest.map(day).unwrap_or_default(),
        l.newest.map(day).unwrap_or_default(),
        l.vectors,
        l.missing_vectors
      ));
    }
  } else {
    for l in &layers {
      let mut head = format!(
        "{}  {} fact{}",
        out.bold(&l.label),
        l.facts,
        if l.facts == 1 { "" } else { "s" }
      );
      if l.open_reminders > 0 {
        head.push_str(&format!(", {} open reminders", l.open_reminders));
      }
      if l.superseded > 0 {
        head.push_str(&format!(", {} superseded", l.superseded));
      }
      if l.helper {
        head.push_str(&out.dim(" · a helper's own notes"));
      }
      lines.push(head);
      let mut detail = vec![size(l.bytes)];
      if let (Some(o), Some(n)) = (l.oldest, l.newest) {
        detail.push(format!("oldest {}, newest {}", age(now, o), age(now, n)));
      }
      if l.facts > 0 && mode == "local" {
        detail.push(format!(
          "vectors {} of {}",
          l.vectors,
          l.vectors + l.missing_vectors
        ));
      }
      lines.push(format!("  {}", out.dim(&detail.join(" · "))));
    }
    if layers.is_empty() {
      lines.push(out.dim("nothing remembered here yet"));
    }
  }
  let model = match (mode, present) {
    ("off", _) => "meaning search: off ([memory] embeddings = \"off\")".into(),
    ("provider", _) => "meaning search: your provider's embeddings".into(),
    (_, true) => format!(
      "meaning search: local model {} ({} dimensions)",
      LOCAL_MODEL.repo, LOCAL_MODEL.dims
    ),
    (_, false) => "meaning search: local model not downloaded (chook memory \
                   fetch-model)"
      .into(),
  };
  lines.push(model);
  Ok(lines.join("\n"))
}

fn fetch_model(dir: &Path) -> Result<String> {
  let total = LOCAL_MODEL.total_bytes();
  let mut last = 0;
  let path = embed::fetch_model(dir, &LOCAL_MODEL, &mut |done, _| {
    let step = done * 20 / total.max(1);
    if step != last {
      last = step;
      eprint!("\rdownloading the local model: {:3}%", step * 5);
      let _ = std::io::stderr().flush();
    }
  })?;
  eprintln!();
  Ok(format!(
    "the local model is in {} ({} MB, {} licence); meaning search works \
     offline from now on",
    path.display(),
    total.div_ceil(1_000_000),
    LOCAL_MODEL.licence
  ))
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_core::memory::{Context, ProjectRef, RememberInput, Trigger};

  /// What the scripted editor does with the text.
  type EditFn = Box<dyn FnMut(&str) -> Option<String>>;

  struct Script {
    answers: Vec<bool>,
    edits: Vec<EditFn>,
    asked: Vec<String>,
  }

  impl Ask for Script {
    fn confirm(&mut self, question: &str) -> Option<bool> {
      self.asked.push(question.to_string());
      if self.answers.is_empty() {
        None
      } else {
        Some(self.answers.remove(0))
      }
    }

    fn edit(&mut self, text: &str) -> Result<Option<String>> {
      self.asked.push(text.to_string());
      Ok((self.edits.remove(0))(text))
    }
  }

  fn script() -> Script {
    Script {
      answers: Vec::new(),
      edits: Vec::new(),
      asked: Vec::new(),
    }
  }

  const PLAIN: Out = Out {
    json: false,
    colors: false,
    terminal: false,
    meaning: "local",
  };
  const TERM: Out = Out {
    json: false,
    colors: false,
    terminal: true,
    meaning: "local",
  };
  const JSON: Out = Out {
    json: true,
    colors: false,
    terminal: false,
    meaning: "local",
  };

  struct Fx {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    project: PathBuf,
    other: PathBuf,
  }

  /// A memory with facts in global, this project and another project.
  fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = chook_core::paths::canonical(tmp.path()).unwrap();
    let dir = base.join("memory");
    let project = base.join("calc");
    let other = base.join("other");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let fact = |name: &str, description: &str, body: &str| RememberInput {
      name: name.into(),
      description: description.into(),
      body: body.into(),
      ..RememberInput::default()
    };
    let ctx = chook_core::memory::session::context_for(&project);
    let mut m = Memory::open(&dir, &ctx, MemoryAccess::main(), "t").unwrap();
    m.remember(fact("uses-tokio", "The async runtime is tokio", ""))
      .unwrap();
    let mut rem = fact("update-screenshots", "Update the screenshots", "");
    rem.trigger = Some(Trigger::Session);
    m.remember(rem).unwrap();
    let mut g = fact("short-answers", "Keep answers short", "no recap");
    g.region = Some(RegionKind::Global);
    g.kind = Some(Kind::User);
    g.importance = Some(3);
    m.remember(g).unwrap();
    drop(m);
    let ctx = Context::project(ProjectRef::at(&other)).with_agent("main");
    let mut m = Memory::open(&dir, &ctx, MemoryAccess::main(), "t").unwrap();
    m.remember(fact("other-fact", "Elsewhere the runtime is smol", ""))
      .unwrap();
    Fx {
      _tmp: tmp,
      dir,
      project,
      other,
    }
  }

  fn run(fx: &Fx, args: &[&str], out: &Out, ask: &mut Script) -> String {
    try_run(fx, args, out, ask).unwrap()
  }

  fn try_run(
    fx: &Fx,
    args: &[&str],
    out: &Out,
    ask: &mut Script,
  ) -> Result<String> {
    let mut all = vec!["chook memory"];
    all.extend(args);
    let cli = MemoryCli::try_parse_from(all)?;
    run_cmd(cli.cmd, &cli.scope, &fx.dir, &fx.project, out, ask)
  }

  #[test]
  fn the_word_memory_starts_the_commands_only_before_one() {
    let os =
      |a: &[&str]| -> Vec<OsString> { a.iter().map(OsString::from).collect() };
    assert!(wanted(&os(&["chook", "memory"])));
    assert!(wanted(&os(&["chook", "memory", "list"])));
    assert!(wanted(&os(&["chook", "memory", "--help"])));
    assert!(wanted(&os(&["chook", "memory", "fetch-model"])));
    assert!(!wanted(&os(&["chook", "memory", "leaks", "in", "rust?"])));
    assert!(!wanted(&os(&["chook", "--memory", "stats"])));
  }

  #[test]
  fn list_by_project_and_all_projects() {
    let fx = fx();
    let mut s = script();
    let text = run(&fx, &["list"], &PLAIN, &mut s);
    assert_eq!(
      text,
      "project calc\tupdate-screenshots\treminder\t1\tUpdate the \
       screenshots\n\
       project calc\tuses-tokio\tnote\t1\tThe async runtime is tokio\n\
       global\tshort-answers\tuser\t3\tKeep answers short"
    );
    let text = run(&fx, &["list", "--layer", "global"], &PLAIN, &mut s);
    assert_eq!(text, "global\tshort-answers\tuser\t3\tKeep answers short");
    let text = run(&fx, &["list", "--reminders"], &PLAIN, &mut s);
    assert!(
      text.starts_with("project calc\tupdate-screenshots"),
      "{text}"
    );
    let text = run(&fx, &["list", "--kind", "user"], &PLAIN, &mut s);
    assert_eq!(text.lines().count(), 1);
    let other = fx.other.display().to_string();
    let text = run(&fx, &["list", "--project", &other], &PLAIN, &mut s);
    assert!(text.contains("project other\tother-fact"), "{text}");
    assert!(!text.contains("uses-tokio"), "{text}");
    let text = run(&fx, &["list", "--all-projects"], &PLAIN, &mut s);
    assert!(text.contains("other-fact") && text.contains("uses-tokio"));
    // On a terminal: grouped by layer.
    let text = run(&fx, &["list"], &TERM, &mut s);
    assert!(text.starts_with("project calc · 2 facts\n"), "{text}");
    assert!(text.contains("(next session)"), "{text}");
    let json = run(&fx, &["list", "--json"], &JSON, &mut s);
    let v: Vec<p::MemoryFact> = serde_json::from_str(&json).unwrap();
    assert_eq!(v.len(), 3);
    assert!(!v[0].layer.is_empty());
  }

  #[test]
  fn search_says_why_and_reads_json() {
    let fx = fx();
    let mut s = script();
    let text = run(&fx, &["search", "runtime"], &PLAIN, &mut s);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("\tproject calc\tuses-tokio\tmatched words\t"));
    let text = run(
      &fx,
      &["search", "runtime", "--all-projects"],
      &PLAIN,
      &mut s,
    );
    assert_eq!(text.lines().count(), 2, "{text}");
    let text = run(&fx, &["search", "runtime"], &TERM, &mut s);
    assert!(text.starts_with(" 1. uses-tokio  note · project calc"));
    assert!(
      text.contains("matches \"runtime\" in description"),
      "{text}"
    );
    let json = run(&fx, &["search", "answers", "--json"], &JSON, &mut s);
    let r: p::MemoryRecallResult = serde_json::from_str(&json).unwrap();
    assert_eq!(r.results[0].fact.name, "short-answers");
    assert_eq!(r.results[0].matched, ["answers"]);
    let text = run(
      &fx,
      &["search", "runtime", "--kind", "user"],
      &PLAIN,
      &mut s,
    );
    assert_eq!(text, "");
  }

  #[test]
  fn show_forget_asks_unless_yes() {
    let fx = fx();
    let mut s = script();
    let text = run(&fx, &["show", "short-answers"], &TERM, &mut s);
    assert!(text.starts_with("[short-answers] user · global · importance 3"));
    assert!(text.contains("\nno recap\n"), "{text}");
    // Nobody to ask: refused.
    let err = try_run(&fx, &["forget", "uses-tokio"], &PLAIN, &mut s);
    assert!(err.unwrap_err().to_string().contains("--yes"));
    s.answers = vec![false];
    let text = run(&fx, &["forget", "uses-tokio"], &PLAIN, &mut s);
    assert_eq!(text, "nothing forgotten");
    assert_eq!(
      s.asked.last().unwrap(),
      "forget [uses-tokio] (project calc)? [y/N] "
    );
    s.answers = vec![true];
    let text = run(&fx, &["forget", "uses-tokio"], &PLAIN, &mut s);
    assert_eq!(text, "forgot [uses-tokio] (project calc)");
    let text = run(&fx, &["forget", "--yes", "short-answers"], &PLAIN, &mut s);
    assert_eq!(text, "forgot [short-answers] (global)");
    let text = run(&fx, &["list"], &PLAIN, &mut s);
    assert_eq!(text.lines().count(), 1, "{text}");
  }

  #[test]
  fn promote_demote_and_reminders() {
    let fx = fx();
    let mut s = script();
    let text = run(&fx, &["promote", "uses-tokio"], &PLAIN, &mut s);
    assert_eq!(text, "moved [uses-tokio] to global");
    let err = try_run(&fx, &["promote", "uses-tokio"], &PLAIN, &mut s);
    assert!(err.unwrap_err().to_string().contains("widest"));
    let text = run(
      &fx,
      &["demote", "uses-tokio", "short-answers"],
      &PLAIN,
      &mut s,
    );
    assert_eq!(
      text,
      "moved [uses-tokio] to project calc\nmoved [short-answers] to \
       project calc"
    );
    let text = run(&fx, &["demote", "uses-tokio"], &PLAIN, &mut s);
    assert_eq!(text, "moved [uses-tokio] to agent main");
    let text = run(
      &fx,
      &["promote", "uses-tokio", "--to", "global"],
      &PLAIN,
      &mut s,
    );
    assert_eq!(text, "moved [uses-tokio] to global");
    let text = run(&fx, &["reminders"], &PLAIN, &mut s);
    assert_eq!(
      text,
      "project calc\tupdate-screenshots\tsession\tUpdate the screenshots"
    );
    let text = run(&fx, &["done", "update-screenshots"], &PLAIN, &mut s);
    assert_eq!(text, "[update-screenshots] is done");
    assert_eq!(run(&fx, &["reminders"], &PLAIN, &mut s), "");
    let text = run(
      &fx,
      &["done", "--undo", "update-screenshots"],
      &PLAIN,
      &mut s,
    );
    assert_eq!(text, "[update-screenshots] is open again");
  }

  #[test]
  fn edit_round_trips_and_refuses_a_change_made_meanwhile() {
    let fx = fx();
    let mut s = script();
    s.edits.push(Box::new(|text| {
      Some(
        text
          .replace("importance: 1", "importance: 2")
          .replace("\"Update the screenshots\"", "\"Update all screenshots\"")
          .replace("\"session\"", "\"date:2030-01-02\"")
          + "Before the release.\n",
      )
    }));
    let text = run(&fx, &["edit", "update-screenshots"], &PLAIN, &mut s);
    assert_eq!(text, "saved [update-screenshots] (project calc)");
    assert!(
      s.asked[0].contains("name: update-screenshots\nlayer: \"project calc\"")
    );
    let json = run(
      &fx,
      &["show", "update-screenshots", "--json"],
      &JSON,
      &mut s,
    );
    let d: p::MemoryFactDetails = serde_json::from_str(&json).unwrap();
    assert_eq!(d.fact.description, "Update all screenshots");
    assert_eq!(d.fact.importance, 2);
    assert_eq!(d.body, "Before the release.");
    let r = d.fact.reminder.unwrap();
    assert_eq!(r.trigger.as_deref(), Some("date:2030-01-02"));
    // Left empty: nothing changes.
    s.edits.push(Box::new(|_| None));
    let text = run(&fx, &["edit", "uses-tokio"], &PLAIN, &mut s);
    assert_eq!(text, "[uses-tokio] is unchanged");
    // Changed by someone else while the editor was open: refused.
    let dir = fx.dir.clone();
    let project = fx.project.clone();
    s.edits.push(Box::new(move |text| {
      let ctx = chook_core::memory::session::context_for(&project);
      let mut m =
        Memory::open(&dir, &ctx, MemoryAccess::main(), "other").unwrap();
      m.remember(RememberInput {
        name: "uses-tokio".into(),
        description: "Changed meanwhile".into(),
        ..RememberInput::default()
      })
      .unwrap();
      Some(text.replace("tokio\"", "tokio, always\""))
    }));
    let err = try_run(&fx, &["edit", "uses-tokio"], &PLAIN, &mut s)
      .unwrap_err()
      .to_string();
    assert!(err.contains("changed elsewhere"), "{err}");
    let kept = err.rsplit("Your text is in ").next().unwrap();
    assert!(std::fs::read_to_string(kept).unwrap().contains("always"));
    // Kept with the memory, for the user alone, not in the shared
    // temporary folder.
    assert!(Path::new(kept).starts_with(fx.dir.join("kept")), "{kept}");
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      let mode =
        |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
      assert_eq!(mode(Path::new(kept)), 0o600);
      assert_eq!(mode(&fx.dir.join("kept")), 0o700);
    }
    let _ = std::fs::remove_file(kept);
    // A broken file says what is wrong.
    s.edits.push(Box::new(|t| {
      Some(t.replace("importance: 3", "importance: 9"))
    }));
    let err = try_run(&fx, &["edit", "short-answers"], &PLAIN, &mut s);
    assert!(err.unwrap_err().to_string().contains("importance must be"));
  }

  #[test]
  fn stats_per_layer() {
    let fx = fx();
    let mut s = script();
    let text = run(&fx, &["stats"], &PLAIN, &mut s);
    let rows: Vec<Vec<&str>> = text
      .lines()
      .filter(|l| l.contains('\t'))
      .map(|l| l.split('\t').collect())
      .collect();
    assert_eq!(rows.len(), 3, "{text}");
    assert_eq!(rows[1][0], "project calc");
    assert_eq!(rows[1][1], "2");
    assert!(rows[1][2].parse::<u64>().unwrap() > 0);
    assert_eq!(rows[1][6], "2", "no vectors yet: {text}");
    assert!(
      text.ends_with("local model not downloaded (chook memory fetch-model)")
    );
    let json = run(&fx, &["stats", "--json"], &JSON, &mut s);
    let v: p::MemoryLayers = serde_json::from_str(&json).unwrap();
    assert_eq!(v.layers.len(), 3);
    assert_eq!(v.meaning.mode, "local");
    assert!(!v.meaning.ready);
    let text = run(&fx, &["stats"], &TERM, &mut s);
    assert!(
      text.contains("project calc  2 facts, 1 open reminders"),
      "{text}"
    );
  }

  #[test]
  fn the_old_form_still_works() {
    let fx = fx();
    // The data folder holds `memory/`; the old form sees every layer.
    let data = fx.dir.parent().unwrap();
    let text = super::run(&["stats".into()], data).unwrap();
    assert!(text.contains("project calc\t2\t"), "{text}");
    assert!(text.contains("project other\t1\t"), "{text}");
    let out = data.join("export");
    let text =
      super::run(&["export".into(), out.display().to_string()], data).unwrap();
    assert!(text.starts_with("exported 4 facts"), "{text}");
    let err = super::run(&["nope".into()], data).unwrap_err();
    assert!(err.to_string().contains("usage"));
  }
}
