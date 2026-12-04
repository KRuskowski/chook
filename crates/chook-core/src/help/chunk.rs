//! Cutting the documentation into sections by Markdown heading.
//!
//! A section is the text under one heading up to the next heading of
//! any level, with the path of headings above it (`Projects of several
//! folders › Folders for one session`) and the heading's anchor as
//! GitHub makes it (`folders-for-one-session`), so a reference leads to
//! the place. Unlike the passages of large documents
//! ([`crate::documents::chunk`]) short sections stay on their own: the
//! answer to a question about chook is often one short section. A long
//! one is cut at paragraphs into parts of at most [`MAX_BYTES`].

/// The most a part of a long section takes, in bytes; a single
/// paragraph or table row may go over.
pub const MAX_BYTES: usize = 2400;

/// One section of a document.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
  /// The document: `projects.md`, `README.md`, or `/help` for the
  /// command catalogue.
  pub doc: String,
  /// The headings down to this section, the document's title first.
  pub path: Vec<String>,
  /// The anchor of its heading; empty for the top of a document.
  pub anchor: String,
  /// Its text, without the heading.
  pub text: String,
  /// Which part of a long section this is (from 1), and of how many.
  pub part: (usize, usize),
}

impl Section {
  /// Where to read it: `docs/projects.md#folders-for-one-session`,
  /// `README.md#install`, `/help model`.
  pub fn reference(&self) -> String {
    if self.doc == super::CATALOGUE {
      return self.anchor.clone();
    }
    let file = if self.doc == "README.md" {
      self.doc.clone()
    } else {
      format!("docs/{}", self.doc)
    };
    if self.anchor.is_empty() {
      file
    } else {
      format!("{file}#{}", self.anchor)
    }
  }

  /// `Projects of several folders › Folders for one session`, with
  /// `(part 2 of 3)` for a part of a long section.
  pub fn title(&self) -> String {
    let mut t = self.path.join(" › ");
    if self.part.1 > 1 {
      t.push_str(&format!(" (part {} of {})", self.part.0, self.part.1));
    }
    t
  }
}

/// A heading line: its level and text, outside code blocks.
fn heading(line: &str) -> Option<(usize, &str)> {
  let level = line.bytes().take_while(|b| *b == b'#').count();
  if !(1..=6).contains(&level) {
    return None;
  }
  let rest = &line[level..];
  if !rest.starts_with(' ') {
    return None;
  }
  Some((level, rest.trim().trim_end_matches('#').trim_end()))
}

/// A heading as it reads: without backticks, emphasis and link targets.
pub fn plain_heading(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  let mut chars = text.chars().peekable();
  while let Some(c) = chars.next() {
    match c {
      '`' | '*' => {}
      // `[text](target)`: the text only.
      ']' if chars.peek() == Some(&'(') => {
        for d in chars.by_ref() {
          if d == ')' {
            break;
          }
        }
      }
      '[' => {}
      c => out.push(c),
    }
  }
  out.trim().to_string()
}

/// The anchor GitHub gives a heading: lower case, letters, digits,
/// `-` and `_` kept, spaces made `-`, everything else left out.
pub fn slug(heading: &str) -> String {
  heading
    .trim()
    .to_lowercase()
    .chars()
    .filter_map(|c| match c {
      ' ' => Some('-'),
      c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
      _ => None,
    })
    .collect()
}

/// What the help shows and searches of a document's text: the `<kbd>`
/// tags of keys left out.
fn clean(text: &str) -> String {
  text.replace("<kbd>", "").replace("</kbd>", "")
}

/// The sections of the Markdown document `doc` with the text `text`,
/// in order; headings without text of their own make no section. The
/// sections under a heading in `skip` (its text, at any level) are left
/// out, with everything below it.
pub fn sections(doc: &str, text: &str, skip: &[&str]) -> Vec<Section> {
  let mut out = Vec::new();
  let mut path: Vec<(usize, String)> = Vec::new();
  let mut anchor = String::new();
  let mut used: Vec<String> = Vec::new();
  let mut body: Vec<&str> = Vec::new();
  let mut fence: Option<&str> = None;
  // The level of a skipped heading while its sections go by.
  let mut skipping: Option<usize> = None;
  let flush = |path: &[(usize, String)],
               anchor: &str,
               body: &mut Vec<&str>,
               out: &mut Vec<Section>,
               skipping: Option<usize>| {
    let text = clean(body.join("\n").trim());
    body.clear();
    if text.is_empty() || skipping.is_some() {
      return;
    }
    let path: Vec<String> = path.iter().map(|(_, h)| h.clone()).collect();
    let parts = split(&text);
    let n = parts.len();
    for (i, part) in parts.into_iter().enumerate() {
      out.push(Section {
        doc: doc.to_string(),
        path: if path.is_empty() {
          vec![doc.to_string()]
        } else {
          path.clone()
        },
        anchor: anchor.to_string(),
        text: part,
        part: (i + 1, n),
      });
    }
  };
  for line in text.lines() {
    let trimmed = line.trim_start();
    if let Some(open) = fence {
      if trimmed.starts_with(open) {
        fence = None;
      }
      body.push(line);
      continue;
    }
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
      fence = Some(&trimmed[..3]);
      body.push(line);
      continue;
    }
    let Some((level, raw)) = heading(line) else {
      body.push(line);
      continue;
    };
    flush(&path, &anchor, &mut body, &mut out, skipping);
    let title = plain_heading(raw);
    if skipping.is_some_and(|l| level <= l) {
      skipping = None;
    }
    if skipping.is_none() && skip.contains(&title.as_str()) {
      skipping = Some(level);
    }
    while path.last().is_some_and(|(l, _)| *l >= level) {
      path.pop();
    }
    // GitHub's anchor, `-1`, `-2` after the first of the same name.
    let base = slug(&title);
    let mut a = base.clone();
    let mut n = 0;
    while used.contains(&a) {
      n += 1;
      a = format!("{base}-{n}");
    }
    used.push(a.clone());
    anchor = if level == 1 { String::new() } else { a };
    path.push((level, title));
  }
  flush(&path, &anchor, &mut body, &mut out, skipping);
  out
}

/// `text` in parts of at most [`MAX_BYTES`], cut between paragraphs
/// (never inside a code block); a paragraph longer than that by lines.
fn split(text: &str) -> Vec<String> {
  if text.len() <= MAX_BYTES {
    return vec![text.to_string()];
  }
  let mut paragraphs: Vec<String> = Vec::new();
  let mut current: Vec<&str> = Vec::new();
  let mut in_fence = false;
  for line in text.lines() {
    let t = line.trim_start();
    if t.starts_with("```") || t.starts_with("~~~") {
      in_fence = !in_fence;
    }
    if line.trim().is_empty() && !in_fence {
      if !current.is_empty() {
        paragraphs.push(current.join("\n"));
        current.clear();
      }
    } else {
      current.push(line);
    }
  }
  if !current.is_empty() {
    paragraphs.push(current.join("\n"));
  }
  let mut units: Vec<String> = Vec::new();
  for p in paragraphs {
    if p.len() <= MAX_BYTES {
      units.push(p);
      continue;
    }
    let mut piece = String::new();
    for line in p.lines() {
      if !piece.is_empty() && piece.len() + line.len() + 1 > MAX_BYTES {
        units.push(std::mem::take(&mut piece));
      }
      if !piece.is_empty() {
        piece.push('\n');
      }
      piece.push_str(line);
    }
    if !piece.is_empty() {
      units.push(piece);
    }
  }
  let mut parts: Vec<String> = Vec::new();
  let mut part = String::new();
  for u in units {
    if !part.is_empty() && part.len() + u.len() + 2 > MAX_BYTES {
      parts.push(std::mem::take(&mut part));
    }
    if !part.is_empty() {
      part.push_str("\n\n");
    }
    part.push_str(&u);
  }
  if !part.is_empty() {
    parts.push(part);
  }
  parts
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sections_follow_the_headings_with_paths_and_anchors() {
    let doc = "# Projects\n\nIntro text.\n\n## Saved projects\n\nSaved.\n\n\
      ### What a folder may be\n\nRules.\n\n## Folders for one `session`\n\n\
      ```sh\n# not a heading\nchook --add-dir x\n```\n\n## Empty\n\n\
      ## Saved projects\n\nAgain.\n";
    let s = sections("projects.md", doc, &[]);
    let got: Vec<(String, &str, &str)> = s
      .iter()
      .map(|s| (s.title(), s.anchor.as_str(), s.text.as_str()))
      .collect();
    assert_eq!(
      got,
      [
        ("Projects".to_string(), "", "Intro text."),
        (
          "Projects › Saved projects".into(),
          "saved-projects",
          "Saved."
        ),
        (
          "Projects › Saved projects › What a folder may be".into(),
          "what-a-folder-may-be",
          "Rules."
        ),
        (
          "Projects › Folders for one session".into(),
          "folders-for-one-session",
          "```sh\n# not a heading\nchook --add-dir x\n```"
        ),
        (
          "Projects › Saved projects".into(),
          "saved-projects-1",
          "Again."
        ),
      ]
    );
    assert_eq!(s[3].reference(), "docs/projects.md#folders-for-one-session");
    assert_eq!(s[0].reference(), "docs/projects.md");
  }

  #[test]
  fn skipped_headings_leave_out_their_sections() {
    let doc = "# U\n\n## Keep\n\nk\n\n## For the maintainer\n\nm\n\n\
      ### Deeper\n\nd\n\n## Next\n\nn\n";
    let s = sections("u.md", doc, &["For the maintainer"]);
    let texts: Vec<&str> = s.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["k", "n"]);
  }

  #[test]
  fn long_sections_are_cut_between_paragraphs() {
    let para = "word ".repeat(100);
    let body: Vec<String> = (0..12).map(|_| para.clone()).collect();
    let doc = format!("# T\n\n## Long\n\n{}\n", body.join("\n\n"));
    let s = sections("t.md", &doc, &[]);
    assert!(s.len() > 1, "{}", s.len());
    for (i, p) in s.iter().enumerate() {
      assert!(p.text.len() <= MAX_BYTES, "{}", p.text.len());
      assert_eq!(p.part, (i + 1, s.len()));
      assert_eq!(p.anchor, "long");
    }
    assert!(s[1].title().ends_with("(part 2 of 3)"), "{}", s[1].title());
  }

  #[test]
  fn headings_read_plainly_and_slugs_match_github() {
    assert_eq!(
      plain_heading("Settings from the shell: `chook config`"),
      "Settings from the shell: chook config"
    );
    assert_eq!(
      plain_heading("See [the docs](x.md) now"),
      "See the docs now"
    );
    assert_eq!(
      slug("Settings from the shell: chook config"),
      "settings-from-the-shell-chook-config"
    );
    assert_eq!(slug("Windows installer (MSI)"), "windows-installer-msi");
  }
}
