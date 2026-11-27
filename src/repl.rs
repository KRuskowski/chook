//! Interactive chat. Placeholder until the chook-repl workspace lands.

use std::process::ExitCode;

use anyhow::{Result, bail};

use crate::chat::Session;

/// Runs the interactive chat. `first` is a question to answer before the
/// first prompt (may be empty). With `continue_last`, the most recent saved
/// conversation is loaded first. With `interactive` false, answer `first`
/// in the loaded conversation and exit.
pub async fn run(
  _session: Session,
  _first: String,
  _interactive: bool,
  _continue_last: bool,
) -> Result<ExitCode> {
  bail!("interactive chat and --continue are not implemented yet")
}
