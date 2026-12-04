//! The user's settings one at a time, for `chook config` and the
//! desktop app's Settings: which settings can be changed this way, what
//! the config file sets for them, checking a new value before anything
//! is written, and a report of the providers with where their keys come
//! from (never the keys themselves).
//!
//! Changes go through [`config::edit_config_at`], which keeps the file's
//! comments and layout, refuses to write a file that would not load, and
//! replaces the file in one step.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use chook_protocol::{ConfigReport, KeyReport, ProviderReport, SettingReport};

use crate::config::{self, Auth, FileConfig, Overrides, Protocol};
use crate::keystore;

/// What values a setting takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
  Bool,
  Choice(&'static [&'static str]),
  Int {
    min: i64,
    max: i64,
  },
  Float {
    min: f64,
    max: f64,
  },
  Text,
  /// A list of text: given as a TOML array (`["a", "b"]`) or one entry
  /// per line (or separated by commas).
  List,
}

impl Kind {
  pub fn name(self) -> &'static str {
    match self {
      Kind::Bool => "bool",
      Kind::Choice(_) => "choice",
      Kind::Int { .. } => "int",
      Kind::Float { .. } => "float",
      Kind::Text => "text",
      Kind::List => "list",
    }
  }
}

/// A setting `chook config set` changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Setting {
  /// Dotted for a section: `memory.enabled`.
  pub key: &'static str,
  pub kind: Kind,
  /// What applies when the file does not set it ("" when that depends).
  pub default: &'static str,
}

const fn setting(
  key: &'static str,
  kind: Kind,
  default: &'static str,
) -> Setting {
  Setting { key, kind, default }
}

/// The effort levels (see [`crate::effort`]).
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// The permission modes (see [`crate::permissions::Mode`]).
pub const MODES: &[&str] = &["chat", "plan", "ask", "auto-edit", "yolo"];

/// The settings that can be changed one at a time, besides the
/// providers' (see [`find`]).
pub const SETTINGS: &[Setting] = &[
  setting("default", Kind::Text, ""),
  setting("effort", Kind::Choice(EFFORTS), ""),
  setting("permissions.mode", Kind::Choice(MODES), "auto-edit"),
  setting("helpers.orchestrate", Kind::Bool, "true"),
  setting("helpers.keep_merged", Kind::Bool, "false"),
  setting("helpers.stale_days", Kind::Int { min: 1, max: 3650 }, "14"),
  setting("helpers.stop_with_main", Kind::Bool, "true"),
  setting("max_agents", Kind::Int { min: 1, max: 16 }, "3"),
  setting(
    "agent.max_rounds",
    Kind::Int {
      min: 0,
      max: crate::limits::MAX_ROUNDS_SETTING as i64,
    },
    "200",
  ),
  setting(
    "agent.max_turn_cost",
    Kind::Float {
      min: 0.0,
      max: 10_000.0,
    },
    "0",
  ),
  setting("memory.enabled", Kind::Bool, "true"),
  setting(
    "memory.embeddings",
    Kind::Choice(&["local", "off"]),
    "local",
  ),
  setting("web.enabled", Kind::Bool, "true"),
  setting(
    "web.search",
    Kind::Choice(&["provider", "searxng", "brave", "tavily", "off"]),
    "",
  ),
  setting("web.searxng_url", Kind::Text, ""),
  setting("context.auto_compact", Kind::Bool, "true"),
  setting(
    "context.threshold",
    Kind::Float {
      min: 0.5,
      max: 0.95,
    },
    "0.8",
  ),
  setting(
    "context.history",
    Kind::Choice(&["off", "project", "all"]),
    "off",
  ),
  setting("updates.check", Kind::Bool, "true"),
  setting("updates.apply", Kind::Bool, "true"),
  setting("run.enabled", Kind::Bool, "true"),
  setting(
    "run.network",
    Kind::Choice(&["none", "provider", "any"]),
    "provider",
  ),
  setting(
    "run.network_commands",
    Kind::List,
    "[\"git clone*\", \"git fetch*\", \"git pull*\", \"git ls-remote*\", \
     \"git submodule update*\"]",
  ),
  setting("run.protect_git", Kind::Bool, "true"),
  setting("run.timeout", Kind::Int { min: 1, max: 86400 }, "120"),
  setting("run.max_timeout", Kind::Int { min: 1, max: 86400 }, "600"),
  setting("run.background", Kind::Int { min: 0, max: 32 }, "4"),
];

/// The setting `key` names: one of [`SETTINGS`], or a provider's
/// `providers.NAME.model`, `.url` or `.auth` (`none` for a server
/// without a key, `bearer` for the usual key).
pub fn find(key: &str) -> Option<Setting> {
  if let Some(s) = SETTINGS.iter().find(|s| s.key == key) {
    return Some(*s);
  }
  let rest = key.strip_prefix("providers.")?;
  let (name, field) = rest.rsplit_once('.')?;
  keystore::check_name(name).ok()?;
  let kind = match field {
    "model" | "url" => Kind::Text,
    "auth" => Kind::Choice(&["none", "bearer"]),
    _ => return None,
  };
  let key = match field {
    "model" => "providers.*.model",
    "url" => "providers.*.url",
    _ => "providers.*.auth",
  };
  Some(Setting {
    key,
    kind,
    default: "",
  })
}

/// Checks `value` for `key` and turns it into what goes into the file.
pub fn parse_value(key: &str, value: &str) -> Result<toml_edit::Value> {
  let Some(s) = find(key) else {
    bail!("`{key}` is not a setting chook config can change");
  };
  let value = value.trim();
  Ok(match s.kind {
    Kind::Bool => match value {
      "true" | "on" | "yes" => true.into(),
      "false" | "off" | "no" => false.into(),
      _ => bail!("{key} is true or false, not `{value}`"),
    },
    Kind::Choice(list) => {
      if !list.contains(&value) {
        bail!("{key} is one of {}, not `{value}`", list.join(", "));
      }
      value.into()
    }
    Kind::Int { min, max } => match value.parse::<i64>() {
      Ok(n) if (min..=max).contains(&n) => n.into(),
      _ => bail!("{key} is a whole number from {min} to {max}, not `{value}`"),
    },
    Kind::Float { min, max } => match value.parse::<f64>() {
      Ok(n) if (min..=max).contains(&n) => n.into(),
      _ => bail!("{key} is a number from {min} to {max}, not `{value}`"),
    },
    Kind::List => {
      let entries: Vec<String> = if value.starts_with('[') {
        let doc: toml_edit::DocumentMut = format!("v = {value}")
          .parse()
          .map_err(|_| anyhow!("{key} is a list like [\"a\", \"b\"]"))?;
        let list = doc["v"]
          .as_array()
          .ok_or_else(|| anyhow!("{key} is a list like [\"a\", \"b\"]"))?;
        list
          .iter()
          .map(|v| {
            v.as_str()
              .map(str::to_string)
              .ok_or_else(|| anyhow!("{key} holds text only"))
          })
          .collect::<Result<_>>()?
      } else {
        value
          .split(['\n', ','])
          .map(str::trim)
          .filter(|e| !e.is_empty())
          .map(str::to_string)
          .collect()
      };
      let mut list = toml_edit::Array::new();
      for e in entries {
        let e = crate::run::cmdline::normalize_glob(&e);
        if key == "run.network_commands" {
          crate::run::network_glob(&e)
            .map_err(|why| anyhow!("{key}: {why}"))?;
        }
        if !list.iter().any(|v| v.as_str() == Some(e.as_str())) {
          list.push(e);
        }
      }
      toml_edit::Value::Array(list)
    }
    Kind::Text => {
      if value.is_empty() {
        bail!("{key} cannot be empty; unset it instead");
      }
      if key.starts_with("providers.") && key.ends_with(".url") {
        // A provider's base address, without a request's path.
        return crate::login::provider_url(value)
          .map(Into::into)
          .map_err(|why| anyhow!("{key}: {why}"));
      }
      if (key.ends_with(".url") || key == "web.searxng_url")
        && let Err(why) = crate::login::check_url(value)
      {
        bail!("{key}: {why}");
      }
      if key.ends_with(".url") || key == "web.searxng_url" {
        return Ok(value.trim_end_matches('/').into());
      }
      value.into()
    }
  })
}

/// The key's path in the file: `["memory", "enabled"]`; a provider's
/// name stays one piece even with dots elsewhere.
fn path_of(key: &str) -> Vec<String> {
  if let Some(rest) = key.strip_prefix("providers.")
    && let Some((name, field)) = rest.rsplit_once('.')
  {
    return vec!["providers".into(), name.into(), field.into()];
  }
  key.split('.').map(str::to_string).collect()
}

/// Sets `key` to `value` in `doc` (checked with [`parse_value`]),
/// creating its section when needed.
pub fn set(
  doc: &mut toml_edit::DocumentMut,
  key: &str,
  value: &str,
) -> Result<()> {
  let value = parse_value(key, value)?;
  let path = path_of(key);
  let (last, sections) = path.split_last().context("empty key")?;
  if sections.is_empty() {
    let first_setting = !doc.as_table().iter().any(|(_, item)| item.is_value());
    let new = doc.get(last).is_none();
    config::put_value(doc.as_table_mut(), last, value);
    if first_setting && new {
      config::keep_file_comment_on_top(doc, last);
    }
    return Ok(());
  }
  // `agent = true|false` becomes `[agent] enabled = ...` to take more.
  if sections.first().is_some_and(|s| s == "agent")
    && let Some(on) = doc.get("agent").and_then(|i| i.as_bool())
  {
    let mut t = toml_edit::Table::new();
    t.insert("enabled", toml_edit::value(on));
    doc.insert("agent", toml_edit::Item::Table(t));
  }
  let mut table: &mut dyn toml_edit::TableLike = doc.as_table_mut();
  for (i, name) in sections.iter().enumerate() {
    if table.get(name).is_none() {
      let mut t = toml_edit::Table::new();
      // `[providers.NAME]`, not an empty `[providers]` above it.
      t.set_implicit(i == 0 && name == "providers");
      table.insert(name, toml_edit::Item::Table(t));
    }
    let at = sections[..=i].join(".");
    table = table
      .get_mut(name)
      .and_then(|item| item.as_table_like_mut())
      .with_context(|| format!("`{at}` in the config file is not a table"))?;
  }
  config::put_value(table, last, value);
  Ok(())
}

/// Removes `key` from `doc`; false when the file did not set it. A
/// section left empty goes too.
pub fn unset(doc: &mut toml_edit::DocumentMut, key: &str) -> Result<bool> {
  if find(key).is_none() {
    bail!("`{key}` is not a setting chook config can change");
  }
  let path = path_of(key);
  fn remove(table: &mut dyn toml_edit::TableLike, path: &[String]) -> bool {
    match path {
      [] => false,
      [last] => table.remove(last).is_some(),
      [first, rest @ ..] => {
        let Some(inner) =
          table.get_mut(first).and_then(|i| i.as_table_like_mut())
        else {
          return false;
        };
        let gone = remove(inner, rest);
        if gone && inner.is_empty() {
          table.remove(first);
        }
        gone
      }
    }
  }
  Ok(remove(doc.as_table_mut(), &path))
}

/// What `doc` sets for `key`, as text (a string without its quotes).
pub fn get(doc: &toml_edit::DocumentMut, key: &str) -> Option<String> {
  let mut item = doc.as_item();
  for name in path_of(key) {
    item = item.as_table_like()?.get(&name)?;
  }
  let value = item.as_value()?;
  Some(match value.as_str() {
    Some(s) => s.to_string(),
    None => {
      // Without the comments around it.
      let mut bare = value.clone();
      bare.decor_mut().clear();
      bare.to_string().trim().to_string()
    }
  })
}

/// Applies `changes` (key, value; `None` unsets) to the config file at
/// `path` in one write. Nothing is written when one change is refused or
/// the file would not load afterwards (a default provider chook does not
/// know, say).
pub fn apply(path: &Path, changes: &[(String, Option<String>)]) -> Result<()> {
  config::edit_config_at(path, |doc| {
    for (key, value) in changes {
      match value {
        Some(v) => set(doc, key, v)?,
        None => {
          unset(doc, key)?;
        }
      }
    }
    // The result is checked as a whole (an unknown default provider
    // too) before it is written.
    Ok(())
  })
}

/// Removes the section `[providers.NAME]` from the config file at `path`
/// (a built-in provider is then as chook ships it), and `default` when it
/// names the provider; nothing else changes. Returns whether the file
/// had the section.
pub fn remove_provider(path: &Path, name: &str) -> Result<bool> {
  keystore::check_name(name).map_err(|why| anyhow!("`{name}`: {why}"))?;
  let mut had = false;
  config::edit_config_at(path, |doc| {
    if let Some(list) =
      doc.get_mut("providers").and_then(|i| i.as_table_like_mut())
    {
      had = list.remove(name).is_some();
      if list.is_empty() {
        doc.remove("providers");
      }
    }
    if doc.get("default").and_then(|v| v.as_str()) == Some(name) {
      remove_keeping_comments(doc, "default");
    }
    Ok(())
  })?;
  Ok(had)
}

/// Removes the top-level value `key`; the comments above it (the file's
/// own, often) stay, above what comes next.
fn remove_keeping_comments(doc: &mut toml_edit::DocumentMut, key: &str) {
  let prefix = doc
    .as_table()
    .key(key)
    .and_then(|k| k.leaf_decor().prefix())
    .and_then(|p| p.as_str())
    .unwrap_or("")
    .to_string();
  doc.remove(key);
  if !prefix.contains('#') {
    return;
  }
  // Blank lines only before the next item: the comment's own spacing.
  let join = |old: Option<&str>| match old {
    Some(o) if !o.trim().is_empty() => format!("{prefix}{o}"),
    _ => prefix.clone(),
  };
  // The next value at the top.
  let next = doc
    .as_table()
    .iter()
    .find(|(_, item)| item.is_value())
    .map(|(k, _)| k.to_string());
  if let Some(next) = next
    && let Some(mut k) = doc.as_table_mut().key_mut(&next)
  {
    let old = k
      .leaf_decor()
      .prefix()
      .and_then(|p| p.as_str())
      .map(str::to_string);
    k.leaf_decor_mut().set_prefix(join(old.as_deref()));
    return;
  }
  // Else the first section, as written.
  let mut first: Option<&mut toml_edit::Table> = None;
  let mut stack: Vec<&mut toml_edit::Table> = Vec::new();
  for (_, item) in doc.as_table_mut().iter_mut() {
    if let Some(t) = item.as_table_mut() {
      stack.push(t);
    }
  }
  while let Some(t) = stack.pop() {
    if t.is_implicit() {
      for (_, item) in t.iter_mut() {
        if let Some(inner) = item.as_table_mut() {
          stack.push(inner);
        }
      }
      continue;
    }
    let earlier = first.as_ref().is_none_or(|f| {
      t.position().unwrap_or(isize::MAX) < f.position().unwrap_or(isize::MAX)
    });
    if earlier {
      first = Some(t);
    }
  }
  match first {
    Some(t) => {
      let old = t
        .decor()
        .prefix()
        .and_then(|p| p.as_str())
        .map(str::to_string);
      t.decor_mut().set_prefix(join(old.as_deref()));
    }
    None => {
      let old = doc.trailing().as_str().map(str::to_string);
      doc.set_trailing(join(old.as_deref()));
    }
  }
}

/// The command that gives the key of an `ant auth login` sign-in.
pub const ANT_KEY_CMD: &str = "ant auth print-credentials --access-token";

/// The header the Claude API needs for such a key.
const ANT_BETA: (&str, &str) = ("anthropic-beta", "oauth-2025-04-20");

/// Whether `cmd` (a `key_cmd`) takes the key from an `ant` sign-in:
/// `ant auth print-credentials ...`, wherever that `ant` is
/// (`~/opt/anthropic-cli/ant`, `C:\Tools\ant.exe`).
pub fn is_ant_command(cmd: &str) -> bool {
  let cmd = cmd.trim();
  let (program, rest) = match cmd.chars().next() {
    Some(q @ ('"' | '\'')) => cmd[1..].split_once(q).unwrap_or((&cmd[1..], "")),
    _ => cmd.split_once(char::is_whitespace).unwrap_or((cmd, "")),
  };
  let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
  let name = name.to_ascii_lowercase();
  let name = name
    .strip_suffix(".exe")
    .or_else(|| name.strip_suffix(".cmd"))
    .unwrap_or(&name);
  let mut words = rest.split_whitespace();
  name == "ant"
    && words.next() == Some("auth")
    && words.next() == Some("print-credentials")
}

/// Sets up `provider` (the Claude API, `anthropic` by default) to sign
/// in with Anthropic's `ant` CLI instead of an API key: its key comes
/// from `ant auth print-credentials --access-token` (after `ant auth
/// login`), as the config template shows. Only what is missing is
/// added: a `key_cmd` that runs an `ant` of its own already stays as it
/// is, and other headers stay. False when the file had all of it (and
/// is left untouched).
pub fn use_ant(path: &Path, provider: &str) -> Result<bool> {
  keystore::check_name(provider).map_err(|why| anyhow!(why))?;
  let mut changed = false;
  config::edit_config_at(path, |doc| {
    let before = doc.to_string();
    use_ant_in(doc, provider)?;
    changed = doc.to_string() != before;
    Ok(())
  })?;
  Ok(changed)
}

/// [`use_ant`] in `doc`.
fn use_ant_in(doc: &mut toml_edit::DocumentMut, provider: &str) -> Result<()> {
  config::set_provider_fields(doc, provider, &[("auth", "bearer")])?;
  let section = doc["providers"][provider]
    .as_table_like_mut()
    .context("the provider's section is not a table")?;
  let has_ant = section
    .get("key_cmd")
    .and_then(|i| i.as_str())
    .is_some_and(is_ant_command);
  if !has_ant {
    config::put_value(section, "key_cmd", ANT_KEY_CMD.into());
  }
  let (name, beta) = ANT_BETA;
  let Some(item) = section.get_mut("headers") else {
    let mut headers = toml_edit::InlineTable::new();
    headers.insert(name, beta.into());
    section.insert("headers", toml_edit::value(headers));
    return Ok(());
  };
  let headers = item
    .as_table_like_mut()
    .context("the provider's `headers` is not a table")?;
  // Header names are the same in any case.
  let key = headers
    .iter()
    .map(|(k, _)| k.to_string())
    .find(|k| k.eq_ignore_ascii_case(name));
  let Some(key) = key else {
    headers.insert(name, toml_edit::value(beta));
    return Ok(());
  };
  let now = headers
    .get(&key)
    .and_then(|i| i.as_str())
    .with_context(|| format!("the provider's `{key}` header is not text"))?;
  if now.split(',').any(|b| b.trim() == beta) {
    return Ok(());
  }
  let joined = match now.trim() {
    "" => beta.to_string(),
    _ => format!("{now},{beta}"),
  };
  config::put_value(headers, &key, joined.into());
  Ok(())
}

/// The provider and model a new session starts with because the user
/// chose them last (see [`crate::choice`]), as far as the settings `file`
/// leave them standing; never written here.
fn last_choice(file: &FileConfig) -> Option<chook_protocol::LastChoice> {
  let root = config::data_dir()?;
  let mut choice = crate::choice::Choice::load(&root);
  choice.reconcile(file);
  let provider = choice.provider.clone()?;
  let known = config::all_providers(file)
    .iter()
    .any(|d| d.name == provider);
  known.then(|| chook_protocol::LastChoice {
    model: choice.models.get(&provider).map(|k| k.model.clone()),
    provider,
  })
}

/// The report of `chook config show`: the file at `path` (its text, or
/// why it could not be read), the providers and the settings.
pub fn report(path: Option<&Path>) -> ConfigReport {
  let mut out = ConfigReport {
    file: path.map(|p| p.display().to_string()),
    exists: path.is_some_and(Path::is_file),
    ..ConfigReport::default()
  };
  let text = match path {
    Some(p) if out.exists => match std::fs::read_to_string(p) {
      Ok(t) => t,
      Err(e) => {
        out.error = Some(format!("cannot read {}: {e}", p.display()));
        String::new()
      }
    },
    _ => String::new(),
  };
  let file = match config::parse_file_config(&text) {
    Ok(f) => f,
    Err(e) => {
      out.error = Some(format!("{e:#}"));
      FileConfig::default()
    }
  };
  let doc: toml_edit::DocumentMut = text.parse().unwrap_or_default();
  match config::choose_provider(&file, &Overrides::default()) {
    Ok(sel) => out.selected = Some(sel.def.name),
    Err(e) => out.selection_error = Some(format!("{e:#}")),
  }
  out.last_choice = last_choice(&file);
  let builtin: Vec<String> = crate::presets::presets()
    .into_iter()
    .map(|d| d.name)
    .collect();
  for def in config::all_providers(&file) {
    let needed = def.auth != Auth::None;
    let status = def.key.status();
    out.providers.push(ProviderReport {
      builtin: builtin.contains(&def.name),
      configured: file.providers.contains_key(&def.name),
      default: file.default.as_deref() == Some(def.name.as_str()),
      protocol: match def.protocol {
        Protocol::OpenAi => "openai".into(),
        Protocol::Anthropic => "anthropic".into(),
      },
      key: KeyReport {
        needed,
        available: !needed || status.available,
        kind: if needed { def.key.kind() } else { "none" }.into(),
        source: if needed {
          status.source
        } else {
          "no key needed".into()
        },
        note: if needed {
          status.note.map(str::to_string)
        } else {
          None
        },
      },
      name: def.name,
      url: def.url,
      model: def.model,
    });
  }
  for s in SETTINGS {
    let (choices, min, max) = match s.kind {
      Kind::Choice(list) => {
        (list.iter().map(|c| c.to_string()).collect(), None, None)
      }
      Kind::Int { min, max } => {
        (Vec::new(), Some(min as f64), Some(max as f64))
      }
      Kind::Float { min, max } => (Vec::new(), Some(min), Some(max)),
      _ => (Vec::new(), None, None),
    };
    out.settings.push(SettingReport {
      key: s.key.into(),
      kind: s.kind.name().into(),
      value: get(&doc, s.key),
      default: s.default.into(),
      choices,
      min,
      max,
    });
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  const FILE: &str = "\
# My settings. Keep them short.

# The provider I use.
default = \"openai\"

[memory]
# Facts, yes.
enabled = true   # trailing note

[providers.work]
url = \"https://llm.example.com/v1\"
key_env = \"WORK_KEY\"
# settings this command does not manage stay as they are
system = \"Be brief.\"

[models.\"my-model\"]
tier = \"frontier\"   # mine
";

  fn edited(text: &str, changes: &[(&str, Option<&str>)]) -> Result<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    if !text.is_empty() {
      std::fs::write(&path, text).unwrap();
    }
    let changes: Vec<(String, Option<String>)> = changes
      .iter()
      .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
      .collect();
    apply(&path, &changes)?;
    Ok(std::fs::read_to_string(&path).unwrap())
  }

  #[test]
  fn a_provider_is_removed_with_its_section_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = FILE.replace("default = \"openai\"", "default = \"work\"");
    std::fs::write(&path, &text).unwrap();
    assert!(remove_provider(&path, "work").unwrap());
    let out = std::fs::read_to_string(&path).unwrap();
    // The section and the default naming it are gone, nothing else.
    assert!(!out.contains("work") && !out.contains("Be brief"), "{out}");
    assert!(out.contains("# Facts, yes.\nenabled = true   # trailing note"));
    assert!(out.contains("[models.\"my-model\"]\ntier = \"frontier\""));
    assert!(out.starts_with("# My settings. Keep them short."), "{out}");
    assert!(!remove_provider(&path, "work").unwrap());
    assert!(remove_provider(&path, "bad name").is_err());
    // The file's comment above the default stays when nothing else is
    // left, or when only sections are.
    for (text, want) in [
      (
        "# Mine.\n\ndefault = \"gw\"\n\n[providers.gw]\nurl = \"http://h/v1\"\n",
        "# Mine.\n",
      ),
      (
        "# Mine.\n\ndefault = \"gw\"\n\n[providers.gw]\nurl = \"http://h/v1\"\n\n\
         [memory]\nenabled = false\n",
        "# Mine.\n\n[memory]\nenabled = false\n",
      ),
    ] {
      std::fs::write(&path, text).unwrap();
      assert!(remove_provider(&path, "gw").unwrap());
      let out = std::fs::read_to_string(&path).unwrap();
      assert_eq!(out.trim_end(), want.trim_end());
    }
  }

  #[test]
  fn a_provider_url_loses_a_pasted_request_path() {
    let out = edited(
      FILE,
      &[(
        "providers.work.url",
        Some("https://llm.example.com/v1/chat/completions"),
      )],
    )
    .unwrap();
    assert_eq!(out, FILE);
    let out = edited(
      FILE,
      &[("providers.work.url", Some("https://other.example/v1/"))],
    )
    .unwrap();
    assert_eq!(
      out,
      FILE.replace("llm.example.com/v1", "other.example/v1"),
      "only that line changes"
    );
  }

  #[test]
  fn changes_keep_comments_and_what_chook_does_not_know() {
    let out = edited(
      FILE,
      &[
        ("memory.enabled", Some("false")),
        ("effort", Some("high")),
        ("web.enabled", Some("off")),
        ("context.threshold", Some("0.7")),
        ("providers.work.model", Some("big-model")),
      ],
    )
    .unwrap();
    for kept in [
      "# My settings. Keep them short.",
      "# The provider I use.",
      "# Facts, yes.",
      "# settings this command does not manage stay as they are",
      "system = \"Be brief.\"",
      "tier = \"frontier\"   # mine",
      "key_env = \"WORK_KEY\"",
    ] {
      assert!(out.contains(kept), "{kept} lost:\n{out}");
    }
    assert!(
      out.contains("# Facts, yes.\nenabled = false   # trailing note"),
      "{out}"
    );
    assert!(out.contains("effort = \"high\""), "{out}");
    assert!(out.contains("[web]\nenabled = false"), "{out}");
    assert!(out.contains("threshold = 0.7"), "{out}");
    assert!(out.contains("model = \"big-model\""), "{out}");
    // The file's heading stays at the top.
    assert!(out.starts_with("# My settings."), "{out}");
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(get(&doc, "memory.enabled").as_deref(), Some("false"));
    assert_eq!(get(&doc, "effort").as_deref(), Some("high"));
    assert_eq!(
      get(&doc, "providers.work.model").as_deref(),
      Some("big-model")
    );
    // Unsetting takes it out again, with a section left empty.
    let back =
      edited(&out, &[("web.enabled", None), ("effort", None)]).unwrap();
    assert!(!back.contains("[web]"), "{back}");
    assert!(!back.contains("effort ="), "{back}");
    assert!(back.contains("# Facts, yes."), "{back}");
  }

  #[test]
  fn bad_values_are_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, FILE).unwrap();
    for (key, value, why) in [
      ("effort", "huge", "one of low, medium"),
      ("memory.enabled", "maybe", "true or false"),
      ("max_agents", "99", "from 1 to 16"),
      ("context.threshold", "1.5", "from 0.5 to 0.95"),
      ("providers.work.url", "ftp://x", "http:// or https://"),
      ("default", "nobody", "unknown provider `nobody`"),
      ("colour", "red", "not a setting"),
      ("providers.work.key", "sk-1", "not a setting"),
    ] {
      let change = vec![(key.to_string(), Some(value.to_string()))];
      let err = apply(&path, &change).unwrap_err();
      assert!(format!("{err:#}").contains(why), "{key}: {err:#}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), FILE);
    // A default the file itself adds is fine.
    let out = edited(
      FILE,
      &[
        ("providers.local.url", Some("http://localhost:8080/v1/")),
        ("providers.local.auth", Some("none")),
        ("default", Some("local")),
      ],
    )
    .unwrap();
    assert!(out.contains("[providers.local]"), "{out}");
    assert!(out.contains("url = \"http://localhost:8080/v1\""), "{out}");
    assert!(!out.contains("\n[providers]\n"), "{out}");
  }

  #[test]
  fn the_limits_of_a_question_go_under_agent() {
    let out = edited(
      FILE,
      &[
        ("agent.max_rounds", Some("500")),
        ("agent.max_turn_cost", Some("2.5")),
      ],
    )
    .unwrap();
    assert!(out.contains("[agent]\nmax_rounds = 500"), "{out}");
    let file = config::parse_file_config(&out).unwrap();
    let agent = file.agent.unwrap();
    assert_eq!(
      (agent.max_rounds, agent.max_turn_cost),
      (Some(500), Some(2.5))
    );
    // `agent = false` becomes a table that keeps it.
    let out = edited(
      "agent = false\ntheme = \"ocean\"\n",
      &[("agent.max_rounds", Some("0"))],
    )
    .unwrap();
    let file = config::parse_file_config(&out).unwrap();
    assert!(file.agent_off(), "{out}");
    assert_eq!(file.agent.unwrap().max_rounds, Some(0));
    assert_eq!(file.theme.as_deref(), Some("ocean"));
    for (key, value) in
      [("agent.max_rounds", "-1"), ("agent.max_turn_cost", "x")]
    {
      assert!(edited(FILE, &[(key, Some(value))]).is_err(), "{key}");
    }
  }

  #[test]
  fn the_commands_settings_are_written_and_read_back() {
    let out = edited(
      "",
      &[
        ("run.network", Some("none")),
        (
          "run.network_commands",
          Some("[\"git clone*\", \"npm   install*\"]"),
        ),
        ("run.timeout", Some("300")),
        ("run.protect_git", Some("false")),
      ],
    )
    .unwrap();
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(get(&doc, "run.network").as_deref(), Some("none"));
    assert_eq!(
      get(&doc, "run.network_commands").as_deref(),
      Some("[\"git clone*\", \"npm install*\"]")
    );
    assert_eq!(get(&doc, "run.timeout").as_deref(), Some("300"));
    // The file loads with them, as chook reads it.
    let file: crate::config::FileConfig = toml::from_str(&out).unwrap();
    let run = file.run.unwrap();
    assert_eq!(run.network, Some(crate::run::Network::None));
    assert_eq!(run.network_commands.unwrap().len(), 2);
    // One per line works too; an empty list is a list.
    let v =
      parse_value("run.network_commands", "cargo fetch\ngit pull*").unwrap();
    assert_eq!(v.to_string(), "[\"cargo fetch\", \"git pull*\"]");
    let v = parse_value("run.network_commands", "[]").unwrap();
    assert_eq!(v.to_string(), "[]");
    assert!(parse_value("run.network", "some").is_err());
    assert!(parse_value("run.network_commands", "[\"[x\"]").is_err());
  }

  #[test]
  fn a_network_command_is_added_to_the_defaults() {
    let mut doc: toml_edit::DocumentMut = "# mine\n".parse().unwrap();
    assert!(
      crate::config::add_network_command_to_doc(&mut doc, "npm install*")
        .unwrap()
    );
    assert!(
      !crate::config::add_network_command_to_doc(&mut doc, "npm  install*")
        .unwrap()
    );
    let list = get(&doc, "run.network_commands").unwrap();
    assert!(list.contains("git clone*") && list.contains("npm install*"));
    assert!(doc.to_string().contains("# mine"));
  }

  #[test]
  fn a_new_file_starts_from_the_template() {
    let out = edited("", &[("permissions.mode", Some("ask"))]).unwrap();
    assert!(out.contains("# Any OpenAI-compatible server"), "{out}");
    assert!(out.contains("[permissions]\nmode = \"ask\""), "{out}");
  }

  /// A file that signs in to Claude with `ant` from a folder of its own,
  /// with the header's key quoted: as a person writes it by hand.
  const ANT_FILE: &str = "\
# My settings.

default = \"work\"

[providers.work]
url = \"https://llm.example.com/v1\"
model = \"big\"

[providers.anthropic]
auth = \"bearer\"
key_cmd = \"~/opt/anthropic-cli/ant auth print-credentials --access-token\"
headers = { \"anthropic-beta\" = \"oauth-2025-04-20\" }
";

  /// The `[providers.anthropic]` section of `text`, as written (without
  /// the blank lines before the next section).
  fn anthropic_section(text: &str) -> String {
    let start = text.find("[providers.anthropic]").unwrap();
    let rest = &text[start..];
    let end = rest[1..].find("\n[").map_or(rest.len(), |i| i + 2);
    format!("{}\n", rest[..end].trim_end())
  }

  #[test]
  fn setting_the_default_provider_changes_that_line_only() {
    let out = edited(ANT_FILE, &[("default", Some("anthropic"))]).unwrap();
    assert_eq!(
      out,
      ANT_FILE.replace("default = \"work\"", "default = \"anthropic\"")
    );
  }

  #[test]
  fn no_setting_rewrites_how_a_provider_gets_its_key() {
    // Each change the desktop app's Settings and popovers send.
    let changes: &[&[(&str, Option<&str>)]] = &[
      &[("default", Some("anthropic"))],
      &[("effort", Some("high"))],
      &[("effort", None)],
      &[("permissions.mode", Some("ask"))],
      &[("memory.enabled", Some("false"))],
      &[("max_agents", Some("4"))],
      &[("context.threshold", Some("0.85"))],
      &[("helpers.orchestrate", Some("false"))],
      &[
        ("run.network", Some("none")),
        ("run.network_commands", Some("[\"npm ci\"]")),
        ("run.protect_git", Some("true")),
      ],
      &[("providers.work.model", Some("bigger"))],
      &[
        ("providers.local.url", Some("http://localhost:8080/v1")),
        ("providers.local.auth", Some("none")),
        ("default", Some("local")),
      ],
    ];
    let before = anthropic_section(ANT_FILE);
    for change in changes {
      let out = edited(ANT_FILE, change).unwrap();
      assert_eq!(anthropic_section(&out), before, "{change:?}:\n{out}");
    }
    // Its own model is added below what is there.
    let out =
      edited(ANT_FILE, &[("providers.anthropic.model", Some("claude-x"))])
        .unwrap();
    assert_eq!(
      anthropic_section(&out),
      format!("{before}model = \"claude-x\"\n")
    );
  }

  #[test]
  fn the_ant_sign_in_keeps_a_command_that_signs_in_with_ant_already() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, ANT_FILE).unwrap();
    assert!(!use_ant(&path, "anthropic").unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), ANT_FILE);
    // The same with ant on the PATH, a .exe, or the header's key bare.
    for (key_cmd, headers) in [
      (
        "ant auth print-credentials --access-token",
        "{ anthropic-beta = \"oauth-2025-04-20\" }",
      ),
      (
        "C:\\\\Tools\\\\ant.exe auth print-credentials --access-token",
        "{ \"anthropic-beta\" = \"beta-1, oauth-2025-04-20\" }",
      ),
    ] {
      let text = format!(
        "[providers.anthropic]\nauth = \"bearer\"  # mine\n\
         key_cmd = \"{key_cmd}\"\nheaders = {headers}\n"
      );
      std::fs::write(&path, &text).unwrap();
      assert!(!use_ant(&path, "anthropic").unwrap(), "{text}");
      assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
  }

  #[test]
  fn the_ant_sign_in_adds_to_what_the_section_has() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = r#"[providers.anthropic]
auth = "bearer"   # always
# from my password store
key_cmd = "pass show claude"   # old
headers = { "x-t" = "blue", "anthropic-beta" = "beta-1" }
model = "claude-x"
"#;
    std::fs::write(&path, text).unwrap();
    assert!(use_ant(&path, "anthropic").unwrap());
    let out = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
      out,
      r#"[providers.anthropic]
auth = "bearer"   # always
# from my password store
key_cmd = "ant auth print-credentials --access-token"   # old
headers = { "x-t" = "blue", "anthropic-beta" = "beta-1,oauth-2025-04-20" }
model = "claude-x"
"#
    );
    let file = config::parse_file_config(&out).unwrap();
    let headers = file.providers["anthropic"].headers.clone().unwrap();
    assert_eq!(headers["x-t"], "blue");
    // A headers section of its own takes the entry too.
    let text = "[providers.anthropic]\nauth = \"none\"\n\
       [providers.anthropic.headers]\n\"x-team\" = \"blue\"\n";
    std::fs::write(&path, text).unwrap();
    assert!(use_ant(&path, "anthropic").unwrap());
    let out = std::fs::read_to_string(&path).unwrap();
    assert!(out.contains("auth = \"bearer\""), "{out}");
    assert!(
      out.ends_with(
        "[providers.anthropic.headers]\n\"x-team\" = \"blue\"\n\
         anthropic-beta = \"oauth-2025-04-20\"\n"
      ),
      "{out}"
    );
  }

  #[test]
  fn an_ant_sign_in_is_known_wherever_its_ant_is() {
    for cmd in [
      "ant auth print-credentials --access-token",
      "~/opt/anthropic-cli/ant auth print-credentials --access-token",
      "C:\\Tools\\ANT.EXE auth print-credentials",
      "\"C:\\Program Files\\ant.exe\" auth print-credentials",
    ] {
      assert!(is_ant_command(cmd), "{cmd}");
    }
    for cmd in [
      "pass show claude",
      "ant -version",
      "antx auth print-credentials",
      "/usr/bin/ant auth login",
      "",
    ] {
      assert!(!is_ant_command(cmd), "{cmd}");
    }
  }

  #[test]
  fn the_ant_sign_in_is_written_as_the_template_shows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, FILE).unwrap();
    assert!(use_ant(&path, "anthropic").unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    let file = config::parse_file_config(&text).unwrap();
    let p = &file.providers["anthropic"];
    assert_eq!(
      p.key_cmd.as_deref(),
      Some("ant auth print-credentials --access-token")
    );
    assert_eq!(p.auth, Some(Auth::Bearer));
    let headers = p.headers.as_ref().unwrap();
    assert_eq!(headers["anthropic-beta"], "oauth-2025-04-20");
    assert!(text.contains("# My settings."), "{text}");
  }

  #[test]
  fn the_report_names_key_sources_but_never_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = "default = \"work\"\neffort = \"low\"\nkey_store = \"file\"\n\
       [providers.work]\nurl = \"https://llm.example.com/v1\"\n\
       key = \"sk-secret-in-file\"\nmodel = \"m1\"\n\
       [providers.local]\nurl = \"http://localhost:8080/v1\"\n\
       auth = \"none\"\n";
    std::fs::write(&path, text).unwrap();
    let r = report(Some(&path));
    assert!(r.exists);
    assert_eq!(r.error, None);
    let json = serde_json::to_string(&r).unwrap();
    assert!(!json.contains("sk-secret"), "{json}");
    let work = r.providers.iter().find(|p| p.name == "work").unwrap();
    assert!(work.default && work.configured && !work.builtin);
    assert_eq!(work.key.kind, "config");
    assert!(work.key.available);
    assert_eq!(work.model.as_deref(), Some("m1"));
    let local = r.providers.iter().find(|p| p.name == "local").unwrap();
    assert!(!local.key.needed && local.key.available);
    let anthropic = r.providers.iter().find(|p| p.name == "anthropic");
    let anthropic = anthropic.unwrap();
    assert!(anthropic.builtin);
    assert_eq!(anthropic.protocol, "anthropic");
    let effort = r.settings.iter().find(|s| s.key == "effort").unwrap();
    assert_eq!(effort.value.as_deref(), Some("low"));
    assert_eq!(effort.kind, "choice");
    let mode = r.settings.iter().find(|s| s.key == "permissions.mode");
    let mode = mode.unwrap();
    assert_eq!(
      (mode.value.as_deref(), mode.default.as_str()),
      (None, "auto-edit")
    );
    assert_eq!(r.selected.as_deref(), Some("work"));
    // A broken file is reported, with the defaults.
    std::fs::write(&path, "effort = [").unwrap();
    let r = report(Some(&path));
    assert!(r.error.is_some());
    assert!(!r.providers.is_empty());
  }
}
