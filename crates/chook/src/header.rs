//! The header at the start of the chat, and the longer form `/status`
//! prints: what chook runs with, in a few aligned rows instead of one
//! long line.
//!
//! ```text
//!  (•> chook 0.2.10  work · gemini-2.5-flash · ~/src/app
//!      mode      yolo · no questions
//!      sandbox   Landlock fully enforced (ABI 7)
//!      network   TCP only to ports 443, 53
//!      commands  Landlock ABI 7, network not restricted
//!      helpers   off · they need a git repository
//!      helpers: run git init, or start chook in the repository's top …
//! ```
//!
//! The first line has the name and the version, then the provider, the
//! model and the folder (on a line of their own when the window is too
//! narrow for both). The rows come from the engine's summary
//! ([`chook_protocol::StatusRow`]): a short label and a terse value,
//! wrapped under the value's column on a narrow window (the labels never
//! wrap). The last line is a dim hint: how to turn on what is off, or the
//! keys to start with. What each value means is in `/status`, which
//! prints the same rows with their explanations.
//!
//! Nothing here moves: the logo is the mascot's still face, and without
//! colour (`NO_COLOR`, not a terminal) the lines are plain text.

use anstyle::Style;
use chook_protocol::StatusRow;

use crate::theme;
use crate::ui::paint;
use crate::wrap;

/// Where the rows start: under the name, past the logo and the margin.
const INDENT: usize = 5;
/// Space between the labels and the values.
const GAP: usize = 2;
/// Rows that name the place chook works in; they go to the first line.
const PLACE: &[&str] = &["project", "folder", "folders"];

/// What the header shows.
#[derive(Debug, Clone, Default)]
pub struct Header {
  pub version: String,
  pub provider: String,
  pub model: String,
  /// The engine's summary of the session (see
  /// [`chook_protocol::SandboxReport::summary`]); empty in a chat
  /// without file tools.
  pub rows: Vec<StatusRow>,
}

impl Header {
  /// `project shop · ~/src/shop`, `folders: api (rw) · docs (ro)`.
  fn place(&self) -> Option<String> {
    let parts: Vec<String> = self
      .rows
      .iter()
      .filter(|r| PLACE.contains(&r.label.as_str()))
      .map(|r| match r.label.as_str() {
        "folder" => r.value.clone(),
        label => format!("{label}: {}", r.value),
      })
      .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
  }

  /// The rows of the table: all but the place.
  fn table(&self) -> Vec<&StatusRow> {
    self
      .rows
      .iter()
      .filter(|r| !PLACE.contains(&r.label.as_str()))
      .collect()
  }

  /// The hint under the rows: how to turn on what is off (the first row
  /// that says), else the keys to start with.
  fn hint(&self) -> String {
    let fix = self.rows.iter().find_map(|r| {
      r.detail
        .as_ref()
        .filter(|_| r.fix)
        .map(|d| format!("{}: {d}", r.label))
    });
    match fix {
      Some(fix) => format!("{fix} · /status for details"),
      None if self.rows.is_empty() => {
        "/help for commands · Ctrl+D to leave".to_string()
      }
      None => {
        "/help for commands · /status for details · Ctrl+D to leave".to_string()
      }
    }
  }
}

/// `text` broken at spaces into lines of at most `width` columns; a word
/// longer than that is cut.
fn fill(text: &str, width: usize) -> Vec<String> {
  let width = width.max(1);
  let mut lines = Vec::new();
  let mut line = String::new();
  for word in text.split(' ') {
    let w = wrap::width(word);
    let used = wrap::width(&line);
    if !line.is_empty() && used + 1 + w <= width {
      line.push(' ');
      line.push_str(word);
      continue;
    }
    if !line.is_empty() {
      lines.push(std::mem::take(&mut line));
    }
    let mut word = word.to_string();
    while wrap::width(&word) > width {
      let mut head = String::new();
      let mut rest = String::new();
      for c in word.chars() {
        let fits = wrap::width(&head) + wrap::width(&c.to_string()) <= width;
        // At least one character a line, however narrow.
        if rest.is_empty() && (fits || head.is_empty()) {
          head.push(c);
        } else {
          rest.push(c);
        }
      }
      lines.push(head);
      word = rest;
    }
    line = word;
  }
  if !line.is_empty() || lines.is_empty() {
    lines.push(line);
  }
  lines
}

/// How the header is drawn.
#[derive(Debug, Clone, Copy)]
pub struct Look<'a> {
  pub columns: usize,
  pub colors: bool,
  /// The mascot's face in front of the name (with the poultry on).
  pub logo: Option<&'a str>,
}

impl Look<'_> {
  /// Columns a line may take: the terminal's, without the margins.
  fn room(&self) -> usize {
    self.columns.max(wrap::MIN_COLUMNS) - 2 * wrap::MARGIN
  }

  fn paint(&self, style: Style, text: &str) -> String {
    paint(style, text, self.colors)
  }
}

/// The first line(s): name and version, then provider, model and place.
fn top(h: &Header, look: &Look) -> Vec<String> {
  let t = theme::current();
  let room = look.room();
  let mut first = String::from(" ");
  let mut used = 0;
  if let Some(logo) = look.logo {
    first.push_str(&look.paint(t.inline_code, logo));
    first.push(' ');
    used += wrap::width(logo) + 1;
  }
  let name = if look.logo.is_some() {
    crate::fun::gradient("chook", 0.0, look.colors)
  } else {
    look.paint(t.heading, "chook")
  };
  first.push_str(&name);
  first.push(' ');
  first.push_str(&look.paint(t.dim, &h.version));
  used += 6 + wrap::width(&h.version);
  let mut parts = vec![h.provider.clone(), h.model.clone()];
  parts.extend(h.place());
  parts.retain(|p| !p.is_empty());
  let rest = parts.join(" · ");
  let sep = look.paint(t.dim, " · ");
  let styled = |text: &str| {
    text
      .split(" · ")
      .map(|p| look.paint(Style::new(), p))
      .collect::<Vec<_>>()
      .join(&sep)
  };
  if rest.is_empty() {
    return vec![first];
  }
  if used + 2 + wrap::width(&rest) <= room {
    first.push_str("  ");
    first.push_str(&styled(&rest));
    return vec![first];
  }
  let pad = " ".repeat(INDENT);
  let mut out = vec![first];
  for line in fill_parts(&parts, room + 1 - INDENT) {
    out.push(format!("{pad}{}", styled(&line)));
  }
  out
}

/// `parts` joined by ` · ` into lines of at most `width` columns, broken
/// between parts (a part too long for a line is broken at its spaces).
fn fill_parts(parts: &[String], width: usize) -> Vec<String> {
  let mut lines: Vec<String> = Vec::new();
  let mut line = String::new();
  for part in parts {
    if line.is_empty() {
      line = part.clone();
    } else if wrap::width(&line) + 3 + wrap::width(part) <= width {
      line = format!("{line} · {part}");
    } else {
      lines.push(std::mem::replace(&mut line, part.clone()));
    }
    if wrap::width(&line) > width {
      let mut filled = fill(&line, width);
      line = filled.pop().unwrap_or_default();
      lines.extend(filled);
    }
  }
  if !line.is_empty() {
    lines.push(line);
  }
  lines
}

/// The rows, label and value; with `details`, each row's explanation
/// under its value, dim.
fn table(h: &Header, look: &Look, details: bool) -> Vec<String> {
  let t = theme::current();
  let rows = h.table();
  let label_w = rows.iter().map(|r| wrap::width(&r.label)).max();
  let Some(label_w) = label_w else {
    return Vec::new();
  };
  let value_col = INDENT + label_w + GAP;
  let value_w = (look.room() + 1).saturating_sub(value_col).max(8);
  let pad = " ".repeat(value_col);
  let mut out = Vec::new();
  for r in rows {
    let label = format!("{:<label_w$}", r.label);
    for (i, line) in fill(&r.value, value_w).into_iter().enumerate() {
      let lead = if i == 0 {
        format!(
          "{}{}{}",
          " ".repeat(INDENT),
          look.paint(t.dim, &label),
          " ".repeat(GAP)
        )
      } else {
        pad.clone()
      };
      out.push(format!("{lead}{}", look.paint(Style::new(), &line)));
    }
    if let Some(detail) = r.detail.as_ref().filter(|_| details) {
      for line in fill(detail, value_w) {
        out.push(format!("{pad}{}", look.paint(t.dim, &line)));
      }
    }
  }
  out
}

/// The header at the start: the first line(s), the rows, and one hint.
pub fn lines(h: &Header, look: &Look) -> Vec<String> {
  let t = theme::current();
  let mut out = top(h, look);
  out.extend(table(h, look, false));
  let pad = " ".repeat(INDENT);
  for line in fill(&h.hint(), look.room() + 1 - INDENT) {
    out.push(format!("{pad}{}", look.paint(t.dim, &line)));
  }
  out
}

/// `/status`: the first line(s) and every row with its explanation.
pub fn details(h: &Header, look: &Look) -> Vec<String> {
  let mut out = top(h, look);
  out.extend(table(h, look, true));
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn row(label: &str, value: &str, detail: Option<&str>) -> StatusRow {
    StatusRow {
      label: label.into(),
      value: value.into(),
      detail: detail.map(str::to_string),
      fix: false,
    }
  }

  /// The session of the feedback: yolo, Landlock, a network rule, the
  /// commands' sandbox, and no helpers outside a git repository.
  fn header() -> Header {
    Header {
      version: "0.2.10".into(),
      provider: "work".into(),
      model: "gemini-2.5-flash".into(),
      rows: vec![
        row("folder", "~/src/app", None),
        row(
          "mode",
          "yolo · no questions",
          Some(
            "no questions for changes, commands, helpers, merges and \
             network retries; asks after 1000 rounds and for your ask rules",
          ),
        ),
        row("sandbox", "Landlock fully enforced (ABI 7)", None),
        row("network", "TCP only to ports 443, 53", None),
        row("commands", "Landlock ABI 7, network not restricted", None),
        StatusRow {
          fix: true,
          ..row(
            "helpers",
            "off · they need a git repository",
            Some("run git init, or start chook in the repository's top folder"),
          )
        },
      ],
    }
  }

  fn plain(columns: usize, logo: bool) -> Look<'static> {
    Look {
      columns,
      colors: false,
      logo: logo.then_some("(o>"),
    }
  }

  #[test]
  fn the_header_is_a_few_aligned_rows_on_a_wide_window() {
    let l = lines(&header(), &plain(100, true));
    assert_eq!(
      l,
      [
        " (o> chook 0.2.10  work · gemini-2.5-flash · ~/src/app",
        "     mode      yolo · no questions",
        "     sandbox   Landlock fully enforced (ABI 7)",
        "     network   TCP only to ports 443, 53",
        "     commands  Landlock ABI 7, network not restricted",
        "     helpers   off · they need a git repository",
        "     helpers: run git init, or start chook in the repository's top \
         folder · /status for details",
      ]
    );
    // The long explanations are not in the header, only in /status.
    let text = l.join("\n");
    assert!(!text.contains("no questions for changes"), "{text}");
    let d = details(&header(), &plain(100, true)).join("\n");
    assert!(d.contains("no questions for changes, commands"), "{d}");
    assert!(d.contains("run git init"), "{d}");
  }

  #[test]
  fn on_a_narrow_window_values_wrap_under_their_column_never_the_labels() {
    let l = lines(&header(), &plain(40, true));
    assert_eq!(
      l,
      [
        " (o> chook 0.2.10",
        "     work · gemini-2.5-flash",
        "     ~/src/app",
        "     mode      yolo · no questions",
        "     sandbox   Landlock fully enforced",
        "               (ABI 7)",
        "     network   TCP only to ports 443,",
        "               53",
        "     commands  Landlock ABI 7, network",
        "               not restricted",
        "     helpers   off · they need a git",
        "               repository",
        "     helpers: run git init, or start",
        "     chook in the repository's top",
        "     folder · /status for details",
      ]
    );
    for line in &l {
      assert!(wrap::width(line) < 40, "{line:?}");
      assert!(line.starts_with(' '), "{line:?}");
    }
    // Every label starts its own line at the same column.
    for label in ["mode", "sandbox", "network", "commands", "helpers"] {
      let hit = l
        .iter()
        .find(|line| line[5..].starts_with(&format!("{label} ")))
        .unwrap_or_else(|| panic!("{label}: {l:#?}"));
      assert!(hit.starts_with("     "), "{hit:?}");
    }
  }

  #[test]
  fn without_the_poultry_and_without_colour_it_is_plain_text() {
    let l = lines(&header(), &plain(100, false));
    assert_eq!(l[0], " chook 0.2.10  work · gemini-2.5-flash · ~/src/app");
    assert!(l.iter().all(|line| !line.contains('\x1b')));
    let colored = Look {
      columns: 100,
      colors: true,
      logo: Some("(•>"),
    };
    let c = lines(&header(), &colored);
    assert!(c[0].contains('\x1b'));
    let stripped: Vec<String> = c.iter().map(|l| wrap::strip_ansi(l)).collect();
    assert_eq!(stripped[1], l[1]);
  }

  #[test]
  fn a_plain_chat_has_the_name_and_the_keys() {
    let h = Header {
      version: "0.2.10".into(),
      provider: "work".into(),
      model: "m".into(),
      rows: Vec::new(),
    };
    assert_eq!(
      lines(&h, &plain(80, true)),
      [
        " (o> chook 0.2.10  work · m",
        "     /help for commands · Ctrl+D to leave",
      ]
    );
  }

  #[test]
  fn several_folders_and_a_project_go_to_the_first_line() {
    let mut h = header();
    h.rows[0] = row("folders", "api (rw) · docs (ro)", None);
    h.rows.insert(0, row("project", "shop", None));
    let l = lines(&h, &plain(120, true));
    assert_eq!(
      l[0],
      " (o> chook 0.2.10  work · gemini-2.5-flash · project: shop · \
       folders: api (rw) · docs (ro)"
    );
    assert!(l[1].starts_with("     mode "), "{l:#?}");
  }
}
