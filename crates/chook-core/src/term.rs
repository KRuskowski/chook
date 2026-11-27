//! Whether chook's output may be coloured.

use std::io::IsTerminal;

pub fn colors_enabled() -> bool {
  std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Colors on stdout: a terminal, and NO_COLOR not set.
pub fn stdout_colors() -> bool {
  colors_enabled() && std::io::stdout().is_terminal()
}

/// Colors on stderr: a terminal, and NO_COLOR not set.
pub fn stderr_colors() -> bool {
  colors_enabled() && std::io::stderr().is_terminal()
}
