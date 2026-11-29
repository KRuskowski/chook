//! `chook --memory <stats | export DIR | import DIR | fetch-model>`: the
//! memory from the shell, without starting a chat.

use std::io::Write;
use std::path::Path;

use anyhow::{Result, bail};

use chook_core::memory::embed::{self, LOCAL_MODEL};
use chook_core::memory::engine::{Memory, dir};
use chook_core::memory::export;

pub const USAGE: &str =
  "usage: chook --memory stats | export DIR | import DIR | fetch-model";

/// Runs `--memory` with its arguments, using the memory in `data_dir`.
pub fn run(args: &[String], data_dir: &Path) -> Result<String> {
  let dir = dir(data_dir);
  let vectors = Some(LOCAL_MODEL.vector_model());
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
      let memory = Memory::open_admin_with(&dir, vectors)?;
      let stats = memory.stats()?;
      let model = if embed::model_present(&dir, &LOCAL_MODEL) {
        format!(
          "local model {} ({} dimensions): {} of {} facts have a vector",
          LOCAL_MODEL.repo,
          LOCAL_MODEL.dims,
          stats.store.vectors,
          stats.store.facts
        )
      } else {
        "local model not downloaded (chook --memory fetch-model)".to_string()
      };
      let mut out = String::new();
      if let Some(m) = memory.migrated() {
        out.push_str(&format!("{m}\n"));
      }
      out.push_str(&format!("{stats}\nmeaning search: {model}"));
      Ok(out)
    }
    [cmd] if cmd == "fetch-model" => {
      let total = LOCAL_MODEL.total_bytes();
      let mut last = 0;
      let path = embed::fetch_model(&dir, &LOCAL_MODEL, &mut |done, _| {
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
    _ => bail!("{USAGE}"),
  }
}
