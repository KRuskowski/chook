//! `/mcp`: the session's MCP servers in the footer's list, like
//! `/permissions`. A server's line says where it stands; Enter on it
//! shows what can be done: approve a project's server (with the exact
//! command it runs), switch it off or on for this project, start it
//! again, look at its tools and prompts. Everything goes through the
//! engine's `mcp_*` methods, the same ones `chook serve` offers as
//! `mcp/*`.

use anyhow::Result;
use chook_core::engine::Engine;
use chook_protocol::{McpServerInfo, McpState};

use crate::tui::{Item, Picker};
use crate::ui;

/// Shows a picker and returns the id chosen; `None` for Esc.
pub type Pick<'a> = dyn FnMut(Picker) -> Option<Result<Option<String>>> + 'a;

const APPROVE: &str = "approve";
const ON: &str = "on";
const OFF: &str = "off";
const RESTART: &str = "restart";
const TOOLS: &str = "tools";
const BACK: &str = "back";

/// A server's state in a few words.
pub fn state_text(s: &McpServerInfo) -> String {
  let n = s.tools.len();
  match s.state {
    McpState::Ready => {
      let mut t = format!("ready · {n} tool{}", if n == 1 { "" } else { "s" });
      if !s.prompts.is_empty() {
        t.push_str(&format!(" · {} prompts", s.prompts.len()));
      }
      if s.resources > 0 {
        t.push_str(&format!(" · {} resources", s.resources));
      }
      t
    }
    McpState::Starting => "starting".into(),
    McpState::NeedsApproval => "waits for your approval (Enter)".into(),
    McpState::Off => format!("off: {}", s.detail.as_deref().unwrap_or("")),
    McpState::Failed => {
      format!("failed: {}", s.detail.as_deref().unwrap_or("?"))
    }
  }
}

fn origin(s: &McpServerInfo) -> &'static str {
  if s.origin == "project" {
    "project .mcp.json"
  } else {
    "your config"
  }
}

/// `/mcp [NAME]`: the list, or one server's actions. Without an input
/// box (`pick` is `None`) the list is printed.
pub fn run(engine: &Engine, name: Option<String>, pick: Option<&mut Pick>) {
  let Some(pick) = pick else {
    return print_plain(engine, name.as_deref());
  };
  let mut current = name;
  loop {
    let list = engine.mcp_list();
    if list.servers.is_empty() {
      note(list.unavailable.as_deref().unwrap_or("no MCP servers"));
      for p in &list.problems {
        note(&format!("left out: {p}"));
      }
      return;
    }
    let server = match current.take() {
      Some(n) => n,
      None => {
        let mut picker = Picker::new("MCP servers", "servers", None);
        picker.label = Some(
          "Enter: approve, switch off or on, restart, tools · Esc closes"
            .into(),
        );
        let items = list
          .servers
          .iter()
          .map(|s| {
            Item::new(
              &s.name,
              &format!("{} · {} · {}", state_text(s), s.transport, origin(s)),
            )
          })
          .collect();
        picker.set_items(items);
        picker.current = None;
        match pick(picker) {
          Some(Ok(Some(n))) => n,
          Some(Ok(None)) | None => return,
          Some(Err(e)) => return warn(&format!("{e:#}")),
        }
      }
    };
    let Some(s) = list.servers.iter().find(|s| s.name == server) else {
      warn(&format!("there is no MCP server `{server}` (see /mcp)"));
      return;
    };
    match actions(engine, s, pick) {
      Ok(true) => {}
      Ok(false) => return,
      Err(e) => return warn(&format!("{e:#}")),
    }
  }
}

/// One server's actions; true to go back to the list.
fn actions(
  engine: &Engine,
  s: &McpServerInfo,
  pick: &mut Pick,
) -> Result<bool> {
  let mut items = Vec::new();
  if s.state == McpState::NeedsApproval {
    items.push(Item::new(
      APPROVE,
      "run it in this project; asked again when .mcp.json changes it",
    ));
  }
  if s.enabled {
    items.push(Item::new(OFF, "switch it off in this project"));
  } else {
    items.push(Item::new(ON, "switch it on in this project"));
  }
  if matches!(
    s.state,
    McpState::Ready | McpState::Failed | McpState::Starting
  ) {
    items.push(Item::new(RESTART, "start it again"));
  }
  if !s.tools.is_empty() || !s.prompts.is_empty() {
    items.push(Item::new(
      TOOLS,
      &format!(
        "its {} tools and {} prompts",
        s.tools.len(),
        s.prompts.len()
      ),
    ));
  }
  items.push(Item::new(BACK, "the list of servers"));
  let mut label = match &s.approval {
    Some(a) if s.state == McpState::NeedsApproval => a.clone(),
    _ => format!("{}: {}", s.transport, s.command),
  };
  if let Some(c) = &s.confinement {
    label.push_str(&format!("\nfence: {c}"));
  }
  // The list's label is one line.
  let label = label.lines().collect::<Vec<_>>().join(" · ");
  let mut picker = Picker::new(
    &format!("MCP server {} · {}", s.name, state_text(s)),
    "actions",
    None,
  );
  picker.label = Some(label);
  picker.set_items(items);
  picker.current = None;
  let chosen = match pick(picker) {
    Some(Ok(Some(c))) => c,
    Some(Ok(None)) | None => return Ok(false),
    Some(Err(e)) => return Err(e),
  };
  let changed = match chosen.as_str() {
    APPROVE => engine.mcp_approve(&s.name)?,
    ON => engine.mcp_enable(&s.name, true)?,
    OFF => engine.mcp_enable(&s.name, false)?,
    RESTART => engine.mcp_restart(&s.name)?,
    TOOLS => {
      tools(s, pick)?;
      return Ok(true);
    }
    _ => return Ok(true),
  };
  for n in changed.notices {
    note(&n.text);
  }
  Ok(true)
}

/// The tools and prompts of a server, to read.
fn tools(s: &McpServerInfo, pick: &mut Pick) -> Result<()> {
  let mut items: Vec<Item> = s
    .tools
    .iter()
    .map(|t| {
      let mut about = t.description.lines().next().unwrap_or("").to_string();
      if t.read_only {
        about = format!("read-only · {about}");
      }
      Item::new(&t.model_name, &about)
    })
    .collect();
  for p in &s.prompts {
    let args: Vec<String> = p
      .arguments
      .iter()
      .map(|a| {
        if a.required {
          a.name.clone()
        } else {
          format!("[{}]", a.name)
        }
      })
      .collect();
    items.push(Item::new(
      &format!("/mcp:{}:{} {}", s.name, p.name, args.join(" ")),
      &p.description,
    ));
  }
  let mut picker = Picker::new(
    &format!("MCP server {}: tools and prompts", s.name),
    "tools",
    None,
  );
  picker.label = Some("rules: mcp:<server>:<tool> · Esc goes back".into());
  picker.set_items(items);
  picker.current = None;
  let _ = pick(picker);
  Ok(())
}

fn print_plain(engine: &Engine, name: Option<&str>) {
  let list = engine.mcp_list();
  if list.servers.is_empty() {
    note(list.unavailable.as_deref().unwrap_or("no MCP servers"));
  }
  for s in &list.servers {
    if name.is_some_and(|n| n != s.name) {
      continue;
    }
    ui::print_text(
      &format!("  {:<16} {} · {}", s.name, state_text(s), origin(s)),
      "",
    );
    ui::print_text(&format!("  {:<16} {}", "", s.command), "");
    if s.state == McpState::NeedsApproval {
      ui::print_text(
        &format!("  {:<16} approve it in the chat with /mcp {}", "", s.name),
        "",
      );
    }
  }
  for p in &list.problems {
    note(&format!("left out: {p}"));
  }
}

fn note(text: &str) {
  crate::repl::note_line(text);
}

fn warn(text: &str) {
  crate::repl::warn_line(text);
}

/// The text of `/mcp:<server>:<prompt> ARGS`: `key=value` words name
/// the arguments; other words fill the prompt's arguments in order, the
/// last one taking the rest.
pub fn prompt_arguments(
  info: &chook_protocol::McpPromptInfo,
  args: &str,
) -> Result<std::collections::BTreeMap<String, String>, String> {
  let mut out = std::collections::BTreeMap::new();
  let names: Vec<&str> =
    info.arguments.iter().map(|a| a.name.as_str()).collect();
  let mut positional: Vec<String> = Vec::new();
  for word in args.split_whitespace() {
    match word.split_once('=') {
      Some((k, v)) if names.contains(&k) => {
        out.insert(k.to_string(), v.to_string());
      }
      _ => positional.push(word.to_string()),
    }
  }
  let free: Vec<&str> = names
    .iter()
    .copied()
    .filter(|n| !out.contains_key(*n))
    .collect();
  for (i, n) in free.iter().enumerate() {
    if positional.is_empty() {
      break;
    }
    let value = if i + 1 == free.len() {
      std::mem::take(&mut positional).join(" ")
    } else {
      positional.remove(0)
    };
    out.insert(n.to_string(), value);
  }
  if !positional.is_empty() {
    return Err(format!(
      "the prompt {} takes {}; `{}` is too much",
      info.name,
      if names.is_empty() {
        "no arguments".to_string()
      } else {
        names.join(", ")
      },
      positional.join(" ")
    ));
  }
  let missing: Vec<&str> = info
    .arguments
    .iter()
    .filter(|a| a.required && !out.contains_key(&a.name))
    .map(|a| a.name.as_str())
    .collect();
  if !missing.is_empty() {
    return Err(format!(
      "the prompt {} needs {}",
      info.name,
      missing.join(", ")
    ));
  }
  Ok(out)
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_protocol::{McpPromptArg, McpPromptInfo};

  fn prompt() -> McpPromptInfo {
    McpPromptInfo {
      name: "review".into(),
      description: String::new(),
      arguments: vec![
        McpPromptArg {
          name: "file".into(),
          description: String::new(),
          required: true,
        },
        McpPromptArg {
          name: "focus".into(),
          description: String::new(),
          required: false,
        },
      ],
    }
  }

  #[test]
  fn prompt_arguments_by_name_and_in_order() {
    let p = prompt();
    let a = prompt_arguments(&p, "src/a.rs error handling").unwrap();
    assert_eq!(a["file"], "src/a.rs");
    assert_eq!(a["focus"], "error handling");
    let a = prompt_arguments(&p, "focus=speed src/b.rs").unwrap();
    assert_eq!(
      (a["file"].as_str(), a["focus"].as_str()),
      ("src/b.rs", "speed")
    );
    let e = prompt_arguments(&p, "").unwrap_err();
    assert!(e.contains("needs file"), "{e}");
    let none = McpPromptInfo {
      arguments: Vec::new(),
      ..p
    };
    assert!(
      prompt_arguments(&none, "x")
        .unwrap_err()
        .contains("no arguments")
    );
  }
}
