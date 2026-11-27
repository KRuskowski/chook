//! `chook --memory <export DIR | import DIR | stats>`: the memory from the
//! shell, without starting a chat. Hidden from `--help` until the memory
//! is part of the chat.

use std::path::Path;

use anyhow::{Result, bail};

use chook_core::memory::engine::{Memory, dir};
use chook_core::memory::export;

pub const USAGE: &str = "usage: chook --memory export DIR | import DIR | stats";

/// Runs `--memory` with its arguments, using the memory in `data_dir`.
pub fn run(args: &[String], data_dir: &Path) -> Result<String> {
  let dir = dir(data_dir);
  match args {
    [cmd, path] if cmd == "export" => {
      let memory = Memory::open_admin(&dir)?;
      let report = export::export(&memory, Path::new(path))?;
      Ok(format!("{report} to {path}"))
    }
    [cmd, path] if cmd == "import" => {
      let mut memory = Memory::open_admin(&dir)?;
      let report = export::import(&mut memory, Path::new(path))?;
      Ok(report.to_string())
    }
    [cmd] if cmd == "stats" => {
      let memory = Memory::open_admin(&dir)?;
      Ok(memory.stats()?.to_string())
    }
    _ => bail!("{USAGE}"),
  }
}
