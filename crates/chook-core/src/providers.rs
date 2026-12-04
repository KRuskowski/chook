//! `chook --providers`: what is configured, which keys exist, and which
//! provider a plain `chook` would use and why.

use std::path::PathBuf;

use anstyle::{AnsiColor, Effects, Style};
use anyhow::Result;

use crate::config::{self, Auth, Overrides, Reason};

/// Output stays within this many columns.
const WIDTH: usize = 80;
/// Longer model names are shortened in the table.
const MODEL_MAX: usize = 24;

#[derive(Debug, Clone, PartialEq)]
enum KeyCell {
  /// A key can be obtained from `source`.
  Ready {
    source: String,
    note: Option<String>,
  },
  /// The configured source does not deliver a key.
  Missing { source: String, note: String },
  /// The provider takes no key.
  NotNeeded,
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
  selected: bool,
  name: String,
  model: Option<String>,
  key: KeyCell,
}

#[derive(Debug, Clone, PartialEq)]
struct Report {
  rows: Vec<Row>,
  /// Name, reason and URL of the provider `chook` would use, or why none.
  selection: Result<(String, Reason, String), String>,
  /// The config file and whether it exists.
  config: Option<(PathBuf, bool)>,
  /// When none is chosen: the config file's providers and why each
  /// cannot be used.
  unusable: Vec<(String, String)>,
}

/// Prints the provider table. `provider` and `url` are -p and --url.
pub fn print(
  provider: Option<&str>,
  url: Option<&str>,
  colors: bool,
) -> Result<()> {
  let file = config::load_file_config()?;
  let overrides = Overrides {
    provider: provider.map(str::to_string),
    url: url.map(str::to_string),
    ..Overrides::default()
  };
  let selection = config::choose_provider(&file, &overrides);
  let mut defs = config::all_providers(&file);
  if let Ok(sel) = &selection
    && sel.reason == Reason::Url
  {
    defs.push(sel.def.clone());
  }
  let chosen = selection.as_ref().ok().map(|s| s.def.name.clone());
  let unusable = if selection.is_err() {
    defs
      .iter()
      .filter(|d| file.providers.contains_key(&d.name))
      .map(|d| (d.name.clone(), config::unusable_why(d)))
      .collect()
  } else {
    Vec::new()
  };
  let rows = defs
    .iter()
    .map(|def| Row {
      selected: chosen.as_deref() == Some(def.name.as_str()),
      name: def.name.clone(),
      model: def.model.clone(),
      key: if def.auth == Auth::None {
        KeyCell::NotNeeded
      } else {
        let st = def.key.status();
        if st.available {
          KeyCell::Ready {
            source: st.source,
            note: st.note.map(str::to_string),
          }
        } else {
          KeyCell::Missing {
            source: st.source,
            note: st.note.unwrap_or("missing").to_string(),
          }
        }
      },
    })
    .collect();
  let report = Report {
    rows,
    selection: selection
      .map(|s| {
        // The protocol, when it is not the usual OpenAI one.
        let url = match s.def.protocol {
          config::Protocol::OpenAi => s.def.url,
          p => format!("{} ({} protocol)", s.def.url, p.name()),
        };
        (s.def.name, s.reason, url)
      })
      .map_err(|e| format!("{e:#}")),
    config: config::config_path().map(|p| {
      let exists = p.is_file();
      (p, exists)
    }),
    unusable,
  };
  print!("{}", render(&report, colors));
  Ok(())
}

/// Shortens `s` to at most `max` characters, ending in "…" if cut.
fn fit(s: &str, max: usize) -> String {
  if s.chars().count() <= max {
    s.to_string()
  } else {
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
  }
}

/// Like `fit`, but for key sources: a file path keeps its end (the file
/// name), a command or variable keeps its start.
fn fit_source(s: &str, max: usize) -> String {
  let n = s.chars().count();
  if n <= max || s.starts_with('`') || s.starts_with('$') {
    return fit(s, max);
  }
  let tail: String = s.chars().skip(n + 1 - max.max(1)).collect();
  format!("…{tail}")
}

fn pad(s: &str, width: usize) -> String {
  let n = s.chars().count();
  format!("{s}{}", " ".repeat(width.saturating_sub(n)))
}

struct Palette {
  ok: Style,
  bad: Style,
  dim: Style,
  bold: Style,
}

impl Palette {
  fn new(colors: bool) -> Palette {
    if !colors {
      let s = Style::new();
      return Palette {
        ok: s,
        bad: s,
        dim: s,
        bold: s,
      };
    }
    let fg = |c| Style::new().fg_color(Some(anstyle::Color::Ansi(c)));
    Palette {
      ok: fg(AnsiColor::Green),
      bad: fg(AnsiColor::Red),
      dim: Style::new().effects(Effects::DIMMED),
      bold: Style::new().effects(Effects::BOLD),
    }
  }
}

fn paint(style: Style, text: &str) -> String {
  if style == Style::new() {
    text.to_string()
  } else {
    format!("{}{text}{}", style.render(), style.render_reset())
  }
}

fn render(report: &Report, colors: bool) -> String {
  let p = Palette::new(colors);
  let name_w = report
    .rows
    .iter()
    .map(|r| r.name.chars().count())
    .chain([8])
    .max()
    .unwrap_or(8)
    .min(16);
  let model_w = report
    .rows
    .iter()
    .map(|r| r.model.as_deref().unwrap_or("-").chars().count())
    .chain([5])
    .max()
    .unwrap_or(5)
    .min(MODEL_MAX);
  // "* " + name + 2 spaces + model + 2 spaces, then the key column.
  let key_w = WIDTH.saturating_sub(2 + name_w + 2 + model_w + 2).max(12);
  let mut out = String::new();
  out.push_str(&paint(
    p.dim,
    &format!(
      "  {}  {}  KEY",
      pad("PROVIDER", name_w),
      pad("MODEL", model_w)
    ),
  ));
  out.push('\n');
  for row in &report.rows {
    let mark = if row.selected { "* " } else { "  " };
    let name = pad(&fit(&row.name, name_w), name_w);
    let name = if row.selected {
      paint(p.bold, &name)
    } else {
      name
    };
    let model =
      pad(&fit(row.model.as_deref().unwrap_or("-"), model_w), model_w);
    let key = match &row.key {
      KeyCell::Ready { source, note } => {
        let note = note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default();
        let room = key_w.saturating_sub(2 + note.chars().count());
        format!(
          "{} {}{}",
          paint(p.ok, "✓"),
          fit_source(source, room),
          paint(p.dim, &note)
        )
      }
      KeyCell::Missing { source, note } => {
        let note = format!(" ({note})");
        let room = key_w.saturating_sub(2 + note.chars().count());
        format!(
          "{} {}{}",
          paint(p.bad, "✗"),
          fit_source(source, room),
          paint(p.dim, &note)
        )
      }
      KeyCell::NotNeeded => format!("{} no key needed", paint(p.ok, "✓")),
    };
    out.push_str(&format!("{mark}{name}  {model}  {key}\n"));
  }
  out.push('\n');
  match &report.selection {
    Ok((name, reason, url)) => {
      out.push_str(&format!(
        "* {} is used ({})\n",
        paint(p.bold, name),
        reason.describe()
      ));
      out.push_str(&format!("  {}\n", paint(p.dim, url)));
    }
    Err(e) if e.starts_with("no provider is set up") => {
      if report.unusable.is_empty() {
        out.push_str(&nothing_set_up_hint());
      } else {
        out.push_str(&unusable_hint(&report.unusable));
      }
    }
    Err(e) => {
      out.push_str(&format!("{} {e}\n", paint(p.bad, "!")));
    }
  }
  match &report.config {
    Some((path, true)) => {
      out.push_str(&format!("config: {}\n", path.display()));
    }
    Some((path, false)) => {
      out.push_str(&format!(
        "config: {}\n        {}\n",
        path.display(),
        paint(p.dim, "not created yet; `chook --init-config` writes one")
      ));
    }
    None => out.push_str("config: no config directory on this system\n"),
  }
  out
}

/// The config file has providers, but none can be used: why, and what
/// to do.
fn unusable_hint(unusable: &[(String, String)]) -> String {
  let mut out = String::from(
    "No provider can be used yet. The config file has these, but:\n",
  );
  for (name, why) in unusable {
    out.push_str(&format!("  {name}: {why}\n"));
  }
  let first = &unusable[0].0;
  out.push_str(&format!(
    "Run `chook --login {first}` to store its key, or choose one with\n\
     `chook config set default {first}`.\n"
  ));
  out
}

fn nothing_set_up_hint() -> String {
  let vars = config::preset_key_vars();
  let mut out = String::from(
    "No provider is ready yet. Run `chook --login` to enter a key for one of\n\
     the providers above (or for another server), or set its key variable,\n\
     for example:\n",
  );
  out.push_str(&format!(
    "  export {}=...\n",
    vars.first().map(String::as_str).unwrap_or("OPENAI_API_KEY")
  ));
  out.push_str(
    "For a key in a file or a password manager, or for another server, \
     add a\n[providers.<name>] section to the config file; \
     `chook --init-config` writes a\ncommented example.\n",
  );
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn row(name: &str, model: Option<&str>, key: KeyCell) -> Row {
    Row {
      selected: false,
      name: name.into(),
      model: model.map(Into::into),
      key,
    }
  }

  fn sample() -> Report {
    let mut rows = vec![
      row(
        "openai",
        Some("gpt-6-luna"),
        KeyCell::Ready {
          source: "$OPENAI_API_KEY".into(),
          note: None,
        },
      ),
      row(
        "anthropic",
        Some("claude-haiku-5-5"),
        KeyCell::Missing {
          source: "$ANTHROPIC_API_KEY".into(),
          note: "not set".into(),
        },
      ),
      row(
        "work",
        Some("a-model-name-that-is-much-too-long-for-the-column"),
        KeyCell::Ready {
          source: "`pass show some/very/long/path/to/the/key/entry`".into(),
          note: Some("not run".into()),
        },
      ),
      row("ollama", None, KeyCell::NotNeeded),
      row(
        "mistral",
        Some("mistral-small-latest"),
        KeyCell::Ready {
          source: "stored (keyring)".into(),
          note: None,
        },
      ),
    ];
    rows[0].selected = true;
    Report {
      rows,
      selection: Ok((
        "openai".into(),
        Reason::Env,
        "https://api.openai.com/v1".into(),
      )),
      config: Some((PathBuf::from("/home/u/.config/chook/config.toml"), true)),
      unusable: Vec::new(),
    }
  }

  #[test]
  fn plain_output_has_no_escape_codes_and_fits_80_columns() {
    let text = render(&sample(), false);
    assert!(!text.contains('\x1b'), "{text}");
    for line in text.lines() {
      assert!(line.chars().count() <= WIDTH, "too wide: {line:?}");
    }
  }

  #[test]
  fn columns_line_up() {
    let text = render(&sample(), false);
    let key_col: Vec<usize> = text
      .lines()
      .skip(1)
      .take(4)
      .map(|l| {
        let chars: Vec<char> = l.chars().collect();
        chars
          .iter()
          .position(|&c| c == '✓' || c == '✗')
          .expect("key mark")
      })
      .collect();
    assert!(key_col.windows(2).all(|w| w[0] == w[1]), "{text}");
  }

  #[test]
  fn selected_provider_is_marked_with_the_reason() {
    let text = render(&sample(), false);
    assert!(text.lines().nth(1).unwrap().starts_with("* openai"));
    assert!(
      text.contains("* openai is used ($CHOOK_PROVIDER)"),
      "{text}"
    );
    assert!(text.contains("https://api.openai.com/v1"));
  }

  #[test]
  fn key_status_is_shown() {
    let text = render(&sample(), false);
    assert!(text.contains("✓ $OPENAI_API_KEY"));
    assert!(text.contains("✗ $ANTHROPIC_API_KEY (not set)"));
    assert!(text.contains("(not run)"), "key_cmd note kept: {text}");
    assert!(text.contains("✓ no key needed"));
    assert!(text.contains("✓ stored (keyring)"), "{text}");
    assert!(text.contains("…"), "long values are shortened");
  }

  #[test]
  fn long_paths_keep_the_file_name() {
    assert_eq!(fit_source("/a/very/long/path/key", 10), "…/path/key");
    assert_eq!(fit_source("`pass show x/y/z`", 8), "`pass s…");
    assert_eq!(fit_source("~/k", 10), "~/k");
  }

  #[test]
  fn colors_only_when_asked() {
    assert!(render(&sample(), true).contains('\x1b'));
  }

  #[test]
  fn nothing_set_up_gives_a_hint() {
    let mut report = sample();
    report.rows.iter_mut().for_each(|r| r.selected = false);
    report.selection = Err("no provider is set up. ...".into());
    report.config = Some((PathBuf::from("/c/config.toml"), false));
    let text = render(&report, false);
    assert!(text.contains("No provider is ready yet"), "{text}");
    assert!(text.contains("chook --login"), "{text}");
    assert!(text.contains("export OPENAI_API_KEY=..."));
    assert!(text.contains("chook --init-config"));
    assert!(text.contains("\n        not created yet;"));
    for line in text.lines() {
      assert!(line.chars().count() <= WIDTH, "too wide: {line:?}");
    }
  }

  #[test]
  fn providers_that_cannot_be_used_say_why() {
    let mut report = sample();
    report.rows.iter_mut().for_each(|r| r.selected = false);
    report.selection = Err("no provider is set up. ...".into());
    report.unusable = vec![
      ("home".into(), "key_file ~/keys/home not found".into()),
      (
        "work".into(),
        "no key; `chook --login work` stores one".into(),
      ),
    ];
    let text = render(&report, false);
    assert!(text.contains("No provider can be used yet"), "{text}");
    assert!(text.contains("  home: key_file ~/keys/home not found\n"));
    assert!(text.contains("  work: no key; `chook --login work`"));
    assert!(text.contains("`chook --login home` to store its key"));
    assert!(text.contains("`chook config set default home`"), "{text}");
    for line in text.lines() {
      assert!(line.chars().count() <= WIDTH, "too wide: {line:?}");
    }
  }

  #[test]
  fn selection_error_is_reported() {
    let mut report = sample();
    report.selection = Err("unknown provider `opeani`".into());
    let text = render(&report, false);
    assert!(text.contains("! unknown provider `opeani`"), "{text}");
  }
}
