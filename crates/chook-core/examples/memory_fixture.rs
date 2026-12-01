//! Writes a synthetic memory of many notes, to see how the memory view,
//! `chook memory` and `memory/*` behave with thousands of them. Never
//! point it at a real data folder: it only adds to what is there.
//!
//! ```text
//! cargo run --release -p chook-core --example memory_fixture -- OUT [N]
//! ```
//!
//! Lays out `OUT/data` (the data folder, for `CHOOK_DATA_DIR`) and a
//! workspace `OUT/workspaces/calc-fix` with the clone `calc`; a session
//! started in `OUT/workspaces/calc-fix/calc` sees every layer: its agent
//! layer (`main`), the workspace, the project, global and a helper's
//! agent layer (`docs`). `N` notes (default 10,000) are spread over them
//! with every kind, importance 0 to 3, reminders (open and done, by date,
//! session and path), links between notes, files and topics they are
//! about, and dates over two years.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result};
use chook_core::memory::session::context_for;
use chook_core::memory::{
  Kind, Memory, MemoryAccess, RegionKind, RememberInput, Trigger, dir,
};

const DAY: i64 = 86_400;
/// 2026-11-30, 00:00 UTC: the newest note is about this old.
const NEWEST: i64 = 1_796_083_200;

const TOPICS: [&str; 12] = [
  "build",
  "tests",
  "release",
  "sandbox",
  "memory",
  "providers",
  "gui",
  "docs",
  "windows",
  "network",
  "helpers",
  "themes",
];

const FILES: [&str; 10] = [
  "src/agent.rs",
  "src/engine.rs",
  "src/serve.rs",
  "src/memory/recall.rs",
  "gui/src/view.rs",
  "docs/memory.md",
  "Cargo.toml",
  "scripts/release.sh",
  "src/sandbox.rs",
  "README.md",
];

const VERBS: [&str; 8] = [
  "Run", "Check", "Keep", "Avoid", "Prefer", "Remember", "Watch", "Use",
];

/// A small deterministic generator (xorshift), so every run writes the
/// same memory.
struct Rng(u64);

impl Rng {
  fn next(&mut self) -> u64 {
    let mut x = self.0;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    self.0 = x;
    x
  }

  fn below(&mut self, n: u64) -> u64 {
    self.next() % n
  }
}

fn main() -> Result<()> {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let Some(out) = args.first() else {
    anyhow::bail!("usage: memory_fixture OUT [N]");
  };
  let n: usize = match args.get(1) {
    Some(n) => n.parse().context("N is a number")?,
    None => 10_000,
  };
  let out = PathBuf::from(out);
  let data = out.join("data");
  let ws = out.join("workspaces").join("calc-fix");
  let root = ws.join("calc");
  std::fs::create_dir_all(&data)?;
  std::fs::create_dir_all(&root)?;
  std::fs::write(
    ws.join("workspace.json"),
    "{\"name\": \"calc-fix\", \"synthetic\": true}\n",
  )?;
  let root = std::fs::canonicalize(&root)?;
  let started = Instant::now();
  let written = write(&dir(&data), &root, n)?;
  println!(
    "wrote {written} notes in {:.1} s; start chook in {}",
    started.elapsed().as_secs_f64(),
    root.display()
  );
  Ok(())
}

/// The layer of note `i`: mostly the project, then global, the agent's
/// own, the workspace, a few in the helper's.
fn layer_of(i: usize) -> (RegionKind, bool) {
  match i % 20 {
    0..=8 => (RegionKind::Project, false),
    9..=12 => (RegionKind::Global, false),
    13..=15 => (RegionKind::Agent, false),
    16..=18 => (RegionKind::Workspace, false),
    _ => (RegionKind::Agent, true),
  }
}

fn write(memory: &Path, root: &Path, n: usize) -> Result<usize> {
  let ctx = context_for(root);
  let mut main = Memory::open(memory, &ctx, MemoryAccess::main(), "main")?;
  let helper_ctx = ctx.clone().with_agent("docs");
  let mut helper =
    Memory::open(memory, &helper_ctx, MemoryAccess::main(), "docs")?;
  let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
  let kinds = [
    Kind::User,
    Kind::Feedback,
    Kind::Project,
    Kind::Reference,
    Kind::Note,
    Kind::Note,
    Kind::Feedback,
    Kind::Project,
  ];
  let mut written = 0;
  let mut names: Vec<String> = Vec::with_capacity(n);
  for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
    let mut inputs: Vec<(bool, RememberInput)> = Vec::new();
    for &i in chunk {
      {
        let (region, is_helper) = layer_of(i);
        let topic = TOPICS[rng.below(TOPICS.len() as u64) as usize];
        let file = FILES[rng.below(FILES.len() as u64) as usize];
        let verb = VERBS[rng.below(VERBS.len() as u64) as usize];
        let reminder = rng.below(30) == 0;
        let kind = if reminder {
          Kind::Reminder
        } else {
          kinds[rng.below(kinds.len() as u64) as usize]
        };
        let importance = match rng.below(10) {
          0..=1 => 0,
          2..=6 => 1,
          7..=8 => 2,
          _ => 3,
        };
        let age = (rng.below(730) as i64) * DAY + rng.below(DAY as u64) as i64;
        let updated = NEWEST - age;
        let created = updated - (rng.below(120) as i64) * DAY;
        let name = format!("{topic}-{}-{i:05}", verb.to_lowercase());
        let description =
          format!("{verb} the {topic} rules when touching {file} (note {i})");
        let mut body = format!(
          "## {topic}\n\n{verb} the **{topic}** rules when changing \
           `{file}`.\n\n- seen in run {}\n- applies to {}\n",
          rng.below(900),
          TOPICS[rng.below(TOPICS.len() as u64) as usize]
        );
        // Links to earlier notes of the same layer.
        if i >= 40 && rng.below(3) == 0 {
          let j = i - 20 * (1 + rng.below(2) as usize);
          body.push_str(&format!("\nSee also [[{}]].\n", names[j]));
        }
        names.push(name.clone());
        let trigger = reminder.then(|| match rng.below(3) {
          0 => Trigger::Session,
          1 => Trigger::Date(NEWEST + (rng.below(60) as i64 - 30) * DAY),
          _ => Trigger::Path(file.to_string()),
        });
        let done_at = (reminder && rng.below(3) == 0).then_some(updated);
        let input = RememberInput {
          name,
          description,
          body,
          kind: Some(kind),
          importance: Some(importance),
          region: Some(region),
          about: Some(vec![format!("topic:{topic}"), format!("file:{file}")]),
          source: Some(if is_helper { "docs" } else { "main" }.into()),
          created_at: Some(created),
          updated_at: Some(updated),
          trigger,
          done_at,
        };
        inputs.push((is_helper, input));
      }
    }
    let (theirs, ours): (Vec<_>, Vec<_>) =
      inputs.into_iter().partition(|(h, _)| *h);
    main.batch(|m| {
      for (_, input) in ours {
        m.remember(input)?;
      }
      Ok(())
    })?;
    helper.batch(|m| {
      for (_, input) in theirs {
        m.remember(input)?;
      }
      Ok(())
    })?;
    written += chunk.len();
    eprintln!("{written}/{n}");
  }
  Ok(written)
}
