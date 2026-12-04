//! `chook help [NAME|QUESTION]`: chook's help in the shell, the same as
//! `/help` in the chat. A command or topic gets its help; other words are
//! looked up in the documentation packed into chook (see
//! `chook_core::help`), offline and without the model. A question for
//! the model that starts with the word goes in quotes as a whole:
//! `chook "help me with this"`.

use std::ffi::OsString;
use std::process::ExitCode;

/// The command word.
pub const ARG: &str = "help";

/// `chook help ...`.
pub fn wanted(args: &[OsString]) -> bool {
  args.get(1).is_some_and(|a| a == ARG)
}

/// `chook help ...`; `args` are the arguments after `help`.
pub fn main(args: Vec<OsString>) -> ExitCode {
  let words: Vec<String> = args
    .iter()
    .map(|a| a.to_string_lossy().into_owned())
    .collect();
  if matches!(words.as_slice(), [one] if one == "--help" || one == "-h") {
    println!(
      "chook's help: the slash commands, their topics, and chook's \
       documentation.\n\n\
       Usage: chook help [NAME|QUESTION]\n\n  \
       chook help                    the commands, by group\n  \
       chook help model              one command or topic\n  \
       chook help \"add a folder\"     the documentation's best sections\n\n\
       To ask the model a question that starts with \"help\", quote all of \
       it: chook \"help me with this\"."
    );
    return ExitCode::SUCCESS;
  }
  let text = words.join(" ");
  let arg = (!text.trim().is_empty()).then_some(text.as_str());
  match crate::slash::help(arg, &[], &|t: &str| t.to_string()) {
    Ok(lines) => {
      for (line, hang) in lines {
        crate::ui::print_text(&line, &" ".repeat(hang));
      }
      ExitCode::SUCCESS
    }
    Err(e) => {
      eprintln!("{e}");
      ExitCode::from(1)
    }
  }
}
