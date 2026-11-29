//! Web pages cut down to their content, as Markdown.
//!
//! A page as a browser gets it is mostly not its content: navigation,
//! the site's header and footer, sidebars, cookie banners, share buttons,
//! scripts and styles, forms. [`html`] parses the page (html5ever, the
//! parser of Servo, through `scraper`), takes all of that out, finds the
//! part that holds the text (the `main` element, the one large `article`,
//! or the smallest element that holds nearly all of the remaining text),
//! and writes it as Markdown: headings, paragraphs, lists, tables, code
//! blocks, quotes and links.
//!
//! What goes, in order:
//!
//! 1. elements that never hold content: scripts, styles, `svg`, `iframe`,
//!    forms' controls, `nav`, `aside`, `footer`, a `header` outside an
//!    `article`, `dialog`, and anything hidden (`hidden`, `aria-hidden`,
//!    `display: none`) or with a role such as `navigation` or `banner`;
//! 2. elements whose class or id says what they are (`cookie-banner`,
//!    `sidebar`, `share`, `newsletter`, `comments`, `breadcrumb`, ...),
//!    as long as they hold less than a quarter of the page's text and
//!    contain no `main` or `article` (a wrapper named `page-sidebar-layout`
//!    around everything stays);
//! 3. outside the content root: everything.
//!
//! Links keep their address, shortened to the path for links within the
//! same site (the page's address is given with it), and links to a place
//! on the same page keep only their text. Images go (their file names
//! say little); a figure's caption stays. Citation marks such as `[12]`
//! go too.
//!
//! The walk over the tree is iterative, so a page nested a hundred
//! thousand levels deep cannot exhaust the stack.

use std::collections::{HashMap, HashSet};

use ego_tree::NodeId;
use ego_tree::iter::Edge;
use reqwest::Url;
use scraper::{Html, Node};

/// What is left of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
  /// The page's title (`<title>`, else `og:title`, else its first `h1`).
  pub title: Option<String>,
  /// The content as Markdown.
  pub markdown: String,
}

/// Elements that never hold content.
const DROP_TAGS: &[&str] = &[
  "script", "style", "noscript", "template", "svg", "canvas", "iframe",
  "object", "embed", "video", "audio", "map", "head", "link", "meta", "input",
  "button", "select", "textarea", "option", "datalist", "output", "progress",
  "meter", "dialog", "nav", "aside", "footer", "menu", "img", "picture",
  "source", "track", "label", "frame", "frameset",
];

/// Roles of elements that are not content.
const DROP_ROLES: &[&str] = &[
  "navigation",
  "banner",
  "contentinfo",
  "complementary",
  "search",
  "dialog",
  "alertdialog",
  "menu",
  "menubar",
  "toolbar",
  "tooltip",
  "button",
];

/// Words in a class or id that mark an element that is not content.
const JUNK_WORDS: &[&str] = &[
  "nav",
  "navbar",
  "navigation",
  "navbox",
  "menu",
  "menubar",
  "breadcrumb",
  "breadcrumbs",
  "sidebar",
  "footer",
  "masthead",
  "banner",
  "cookie",
  "cookies",
  "consent",
  "gdpr",
  "advert",
  "advertisement",
  "ads",
  "ad",
  "adsbygoogle",
  "sponsor",
  "sponsored",
  "promo",
  "promotion",
  "newsletter",
  "subscribe",
  "subscription",
  "share",
  "sharing",
  "social",
  "related",
  "recommended",
  "popup",
  "modal",
  "overlay",
  "toc",
  "comments",
  "disqus",
  "editsection",
  "noprint",
  "catlinks",
  "printfooter",
  "skiplink",
];

/// Parts of a class or id that mark text for screen readers only, skip
/// links and banners.
const JUNK_PHRASES: &[&str] = &[
  "sr-only",
  "visually-hidden",
  "visuallyhidden",
  "screen-reader",
  "skip-link",
  "skip-to",
  "cookie-banner",
];

/// Elements that end a paragraph.
const BLOCK_TAGS: &[&str] = &[
  "address",
  "article",
  "blockquote",
  "body",
  "center",
  "dd",
  "details",
  "dl",
  "dt",
  "div",
  "fieldset",
  "figcaption",
  "figure",
  "form",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "header",
  "hr",
  "html",
  "li",
  "main",
  "ol",
  "p",
  "pre",
  "section",
  "summary",
  "table",
  "tbody",
  "td",
  "tfoot",
  "th",
  "thead",
  "tr",
  "ul",
];

/// Share of the page's text a named element may hold and still be
/// dropped for its name.
const JUNK_SHARE: f64 = 0.25;
/// Longest link address kept; longer ones keep only their text.
const URL_MAX: usize = 300;

/// Cuts the page `source`, fetched from `url`, down to its content.
pub fn html(source: &str, url: &Url) -> Page {
  let mut doc = Html::parse_document(source);
  let base = base_url(&doc, url);
  let title = title(&doc);
  // 1. What never holds content.
  let always = always_junk(&doc);
  detach(&mut doc, &always);
  // 2. What its name says is not content, unless it holds most text.
  let lengths = text_lengths(&doc);
  let body = body_id(&doc);
  let total = body.and_then(|b| lengths.get(&b)).map_or(0, |l| l.0);
  let named = named_junk(&doc, &lengths, total);
  detach(&mut doc, &named);
  // 3. The content root.
  let lengths = text_lengths(&doc);
  let root = content_root(&doc, &lengths);
  let mut markdown = match root {
    Some(id) => render(&doc, id, &base),
    None => String::new(),
  };
  let title = title.or_else(|| first_h1(&markdown));
  if let Some(t) = &title
    && !markdown.lines().any(|l| l.starts_with("# "))
  {
    markdown = format!("# {t}\n\n{markdown}");
  }
  Page {
    title,
    markdown: markdown.trim().to_string(),
  }
}

/// The address relative links are resolved against: `<base href>`, else
/// the page's own.
fn base_url(doc: &Html, url: &Url) -> Url {
  for node in doc.tree.root().descendants() {
    if let Some(el) = node.value().as_element()
      && el.name() == "base"
      && let Some(href) = el.attr("href")
      && let Ok(u) = url.join(href.trim())
      && matches!(u.scheme(), "http" | "https")
    {
      return u;
    }
  }
  url.clone()
}

/// `<title>`, else `og:title`.
fn title(doc: &Html) -> Option<String> {
  let mut og = None;
  for node in doc.tree.root().descendants() {
    let Some(el) = node.value().as_element() else {
      continue;
    };
    match el.name() {
      "title" => {
        let text: String = node
          .descendants()
          .filter_map(|n| n.value().as_text().map(|t| t.to_string()))
          .collect();
        let text = collapse(&text);
        if !text.is_empty() {
          return Some(clip(&text, 300));
        }
      }
      "meta" if el.attr("property") == Some("og:title") => {
        og = el.attr("content").map(collapse).filter(|t| !t.is_empty());
      }
      _ => {}
    }
  }
  og.map(|t| clip(&t, 300))
}

fn first_h1(markdown: &str) -> Option<String> {
  markdown
    .lines()
    .find_map(|l| l.strip_prefix("# "))
    .map(|t| t.trim().to_string())
}

fn body_id(doc: &Html) -> Option<NodeId> {
  doc
    .tree
    .root()
    .descendants()
    .find(|n| n.value().as_element().is_some_and(|e| e.name() == "body"))
    .map(|n| n.id())
}

fn detach(doc: &mut Html, ids: &[NodeId]) {
  for id in ids {
    if let Some(mut node) = doc.tree.get_mut(*id) {
      node.detach();
    }
  }
}

/// Elements of kind 1 (see the module docs), outermost only.
fn always_junk(doc: &Html) -> Vec<NodeId> {
  let mut out = Vec::new();
  let mut inside_article = 0usize;
  let mut skip_until: Option<NodeId> = None;
  for edge in doc.tree.root().traverse() {
    match edge {
      Edge::Open(node) => {
        if skip_until.is_some() {
          continue;
        }
        let Some(el) = node.value().as_element() else {
          continue;
        };
        let name = el.name();
        if name == "article" {
          inside_article += 1;
        }
        let hidden = el.attr("hidden").is_some()
          || el.attr("aria-hidden") == Some("true")
          || el.attr("style").is_some_and(hidden_style);
        let role = el
          .attr("role")
          .is_some_and(|r| DROP_ROLES.contains(&r.trim()));
        let drop = DROP_TAGS.contains(&name)
          || (name == "header" && inside_article == 0)
          || hidden
          || role;
        // `math` keeps its text form, if it has one (see `render`).
        if drop && name != "math" {
          out.push(node.id());
          skip_until = Some(node.id());
        }
      }
      Edge::Close(node) => {
        if skip_until == Some(node.id()) {
          skip_until = None;
          continue;
        }
        if skip_until.is_none()
          && node
            .value()
            .as_element()
            .is_some_and(|e| e.name() == "article")
        {
          inside_article = inside_article.saturating_sub(1);
        }
      }
    }
  }
  out
}

fn hidden_style(style: &str) -> bool {
  let s: String = style
    .chars()
    .filter(|c| !c.is_whitespace())
    .collect::<String>()
    .to_ascii_lowercase();
  s.contains("display:none") || s.contains("visibility:hidden")
}

/// Whether a class or id names something that is not content.
fn junk_name(text: &str) -> bool {
  let lower = text.to_ascii_lowercase();
  if JUNK_PHRASES.iter().any(|p| lower.contains(p)) {
    return true;
  }
  lower
    .split(|c: char| !c.is_ascii_alphanumeric())
    .any(|w| JUNK_WORDS.contains(&w))
}

/// Elements of kind 2 (see the module docs), outermost only.
fn named_junk(
  doc: &Html,
  lengths: &HashMap<NodeId, (usize, usize)>,
  total: usize,
) -> Vec<NodeId> {
  // Elements that contain a `main` or an `article` stay.
  let mut holds_content: HashSet<NodeId> = HashSet::new();
  for node in doc.tree.root().descendants() {
    let is_content = node.value().as_element().is_some_and(|e| {
      matches!(e.name(), "main" | "article") || e.attr("role") == Some("main")
    });
    if is_content {
      let mut up = node.parent();
      while let Some(p) = up {
        if !holds_content.insert(p.id()) {
          break;
        }
        up = p.parent();
      }
    }
  }
  let mut out = Vec::new();
  let mut skip_until: Option<NodeId> = None;
  for edge in doc.tree.root().traverse() {
    match edge {
      Edge::Open(node) => {
        if skip_until.is_some() {
          continue;
        }
        let Some(el) = node.value().as_element() else {
          continue;
        };
        if matches!(el.name(), "html" | "body" | "main" | "article")
          || holds_content.contains(&node.id())
        {
          continue;
        }
        let named = el.attr("class").is_some_and(junk_name)
          || el.attr("id").is_some_and(junk_name)
          || (el.name() == "form");
        if !named {
          continue;
        }
        let len = lengths.get(&node.id()).map_or(0, |l| l.0);
        if total == 0 || (len as f64) < JUNK_SHARE * total as f64 {
          out.push(node.id());
          skip_until = Some(node.id());
        }
      }
      Edge::Close(node) => {
        if skip_until == Some(node.id()) {
          skip_until = None;
        }
      }
    }
  }
  out
}

/// For every node: characters of text in it (not counting whitespace),
/// and of those, characters inside links.
fn text_lengths(doc: &Html) -> HashMap<NodeId, (usize, usize)> {
  let mut out: HashMap<NodeId, (usize, usize)> = HashMap::new();
  let mut stack: Vec<(NodeId, usize, usize)> = Vec::new();
  let mut in_link = 0usize;
  for edge in doc.tree.root().traverse() {
    match edge {
      Edge::Open(node) => {
        if node.value().as_element().is_some_and(|e| e.name() == "a") {
          in_link += 1;
        }
        let own = match node.value() {
          Node::Text(t) => t.chars().filter(|c| !c.is_whitespace()).count(),
          _ => 0,
        };
        stack.push((node.id(), own, if in_link > 0 { own } else { 0 }));
      }
      Edge::Close(node) => {
        if node.value().as_element().is_some_and(|e| e.name() == "a") {
          in_link = in_link.saturating_sub(1);
        }
        let Some((id, len, link)) = stack.pop() else {
          continue;
        };
        out.insert(id, (len, link));
        if let Some(parent) = stack.last_mut() {
          parent.1 += len;
          parent.2 += link;
        }
      }
    }
  }
  out
}

/// The element the content is in: the `main` (or `role="main"`) that
/// holds a fair share of the text, else the one large `article`, else the
/// smallest element, from the body down, that holds nearly all of the
/// text outside links.
fn content_root(
  doc: &Html,
  lengths: &HashMap<NodeId, (usize, usize)>,
) -> Option<NodeId> {
  let body = body_id(doc)?;
  let len = |id: NodeId| lengths.get(&id).map_or(0, |l| l.0);
  let good = |id: NodeId| {
    lengths
      .get(&id)
      .map_or(0, |(all, link)| all.saturating_sub(*link))
  };
  let total = len(body);
  if total == 0 {
    return Some(body);
  }
  let elements = || {
    doc
      .tree
      .get(body)
      .into_iter()
      .flat_map(|b| b.descendants())
      .filter_map(|n| n.value().as_element().map(|e| (n.id(), e)))
  };
  if let Some((id, _)) = elements().find(|(id, e)| {
    (e.name() == "main" || e.attr("role") == Some("main"))
      && len(*id) as f64 >= 0.3 * total as f64
  }) {
    return Some(id);
  }
  let articles: Vec<NodeId> = elements()
    .filter(|(_, e)| e.name() == "article")
    .map(|(id, _)| id)
    .collect();
  if let Some(&best) = articles.iter().max_by_key(|id| len(**id))
    && len(best) as f64 >= 0.5 * total as f64
  {
    return Some(best);
  }
  // Down from the body while one child holds nearly all of the text.
  let mut at = body;
  loop {
    let node = doc.tree.get(at)?;
    let here = good(at).max(1);
    let next = node
      .children()
      .filter(|c| c.value().is_element())
      .find(|c| good(c.id()) as f64 >= 0.85 * here as f64);
    match next {
      Some(c) => at = c.id(),
      None => return Some(at),
    }
  }
}

/// Collapses runs of whitespace to one space and trims.
fn collapse(text: &str) -> String {
  text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(text: &str, max: usize) -> String {
  if text.chars().count() <= max {
    return text.to_string();
  }
  let mut out: String = text.chars().take(max).collect();
  out.push('…');
  out
}

// Writing Markdown.

/// An open element and what its end does.
enum Frame {
  /// Nothing to do at the end.
  Plain,
  /// A block: ends the paragraph.
  Block,
  /// `h1` to `h6`.
  Heading(usize),
  /// `ul` or `ol` (with its next number).
  List { ordered: bool, next: usize },
  /// `li`: its prefix is on the prefix stack.
  Item,
  /// `blockquote`: its prefix is on the prefix stack.
  Quote,
  /// `pre`: collected as is.
  Pre { lang: String, start: usize },
  /// Inline: `**`, `*`, `~~`, `` ` ``, with where its text starts.
  Wrap { mark: &'static str, start: usize },
  /// A link, with where its text starts.
  Link { href: Option<String>, start: usize },
  /// `sup` (citation marks go), with where its text starts.
  Sup { start: usize },
  /// The outermost table being collected.
  Table,
  /// A row of it.
  Row,
  /// A cell of it, with where its text starts.
  Cell { start: usize, header: bool },
  /// A `dt`.
  Term,
  /// Skipped with everything in it.
  Skip,
}

/// A prefix for the lines of a block: the first line gets `first`, the
/// rest `rest` (list items), or every line the same (quotes).
struct Prefix {
  first: String,
  rest: String,
  used: bool,
}

#[derive(Default)]
struct Writer {
  out: String,
  /// The paragraph being written, whitespace collapsed; `\n` marks a
  /// line break.
  para: String,
  /// The last character added to `para` was whitespace.
  space: bool,
  prefixes: Vec<Prefix>,
  /// Inside `pre`: text is taken as it is.
  raw: usize,
  /// Inside a list: blocks are separated by one line, not two.
  lists: usize,
  /// The rows of the table being collected.
  rows: Vec<(Vec<String>, bool)>,
  /// Depth of tables inside the outermost one (their text is flattened).
  inner_tables: usize,
  in_table: bool,
  /// Where the last link written ends in `para`.
  links_end: Option<usize>,
  /// A list just started: its first item is a block apart.
  list_start: bool,
}

impl Writer {
  fn text(&mut self, text: &str) {
    if self.raw > 0 {
      self.para.push_str(text);
      return;
    }
    for c in text.chars() {
      if c.is_whitespace() {
        if !self.space && !self.para.is_empty() {
          self.para.push(' ');
        }
        self.space = true;
      } else {
        self.para.push(c);
        self.space = false;
      }
    }
  }

  fn line_break(&mut self) {
    if self.raw > 0 {
      self.para.push('\n');
    } else if self.in_table {
      self.text(" ");
    } else if !self.para.trim().is_empty() {
      while self.para.ends_with(' ') {
        self.para.pop();
      }
      self.para.push('\n');
      self.space = true;
    }
  }

  /// The prefix of the next line.
  fn prefix(&mut self) -> String {
    let mut p = String::new();
    for item in &mut self.prefixes {
      if item.used {
        p.push_str(&item.rest);
      } else {
        p.push_str(&item.first);
        item.used = true;
      }
    }
    p
  }

  /// Writes `block` (lines) as a block of its own.
  fn block(&mut self, block: &str) {
    if block.trim().is_empty() {
      return;
    }
    if !self.out.is_empty() {
      let gap = if self.lists > 0 && !self.list_start {
        "\n"
      } else {
        "\n\n"
      };
      while self.out.ends_with('\n') {
        self.out.pop();
      }
      self.out.push_str(gap);
    }
    let mut first = true;
    for line in block.lines() {
      if !first {
        self.out.push('\n');
      }
      first = false;
      let prefix = self.prefix();
      let line = format!("{prefix}{line}");
      self.out.push_str(line.trim_end());
    }
    self.out.push('\n');
    self.list_start = false;
  }

  /// Ends the paragraph being written.
  fn flush(&mut self) {
    if self.in_table {
      self.text(" ");
      return;
    }
    let para = std::mem::take(&mut self.para);
    self.space = false;
    self.links_end = None;
    let lines: Vec<&str> = para
      .lines()
      .map(str::trim)
      .filter(|l| !l.is_empty())
      .collect();
    if !lines.is_empty() {
      self.block(&lines.join("\n"));
    }
  }

  /// Takes the text written since `start` out of the paragraph.
  fn take_since(&mut self, start: usize) -> String {
    if start >= self.para.len() {
      return String::new();
    }
    self.para.split_off(start)
  }

  /// Puts `inner` back as `mark inner mark`, with the spaces around it
  /// outside the marks.
  fn wrap(&mut self, start: usize, mark: &str) {
    let inner = self.take_since(start);
    let trimmed = inner.trim();
    if trimmed.is_empty() {
      self.para.push_str(&inner);
      return;
    }
    let lead = inner.starts_with(' ');
    let trail = inner.ends_with(' ');
    if lead && !self.para.ends_with(' ') && !self.para.is_empty() {
      self.para.push(' ');
    }
    if mark == "`" {
      let ticks = longest_run(trimmed, '`') + 1;
      let fence = "`".repeat(ticks);
      let pad = if trimmed.starts_with('`') || trimmed.ends_with('`') {
        " "
      } else {
        ""
      };
      self
        .para
        .push_str(&format!("{fence}{pad}{trimmed}{pad}{fence}"));
    } else {
      self.para.push_str(&format!("{mark}{trimmed}{mark}"));
    }
    if trail {
      self.para.push(' ');
    }
    self.space = trail;
  }
}

fn longest_run(text: &str, c: char) -> usize {
  let (mut best, mut now) = (0, 0);
  for ch in text.chars() {
    if ch == c {
      now += 1;
      best = best.max(now);
    } else {
      now = 0;
    }
  }
  best
}

/// The language of a code block from its class (`language-rust`,
/// `lang-py`, `highlight-source-js`, `rust`).
fn code_lang(class: Option<&str>) -> String {
  let Some(class) = class else {
    return String::new();
  };
  for c in class.split_whitespace() {
    for prefix in ["language-", "lang-", "highlight-source-", "sourceCode-"] {
      if let Some(l) = c.strip_prefix(prefix) {
        return l.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
      }
    }
  }
  String::new()
}

/// A link's address for the text: the path for one within the same
/// site, none for one to a place on this page or one that is not the web.
fn link_target(href: &str, base: &Url) -> Option<String> {
  let href = href.trim();
  if href.is_empty() || href.starts_with('#') {
    return None;
  }
  let mut u = base.join(href).ok()?;
  if !matches!(u.scheme(), "http" | "https") {
    return None;
  }
  // Tracking parameters say nothing.
  if u.query().is_some() {
    let kept: Vec<(String, String)> = u
      .query_pairs()
      .filter(|(k, _)| {
        !(k.starts_with("utm_") || matches!(k.as_ref(), "fbclid" | "gclid"))
      })
      .map(|(k, v)| (k.into_owned(), v.into_owned()))
      .collect();
    if kept.is_empty() {
      u.set_query(None);
    } else {
      u.query_pairs_mut().clear().extend_pairs(kept);
    }
  }
  let same_page = u.host_str() == base.host_str()
    && u.path() == base.path()
    && u.query() == base.query();
  if same_page && u.fragment().is_some() {
    return None;
  }
  let text = if u.host_str() == base.host_str()
    && u.scheme() == base.scheme()
    && u.port() == base.port()
  {
    let mut t = u.path().to_string();
    if let Some(q) = u.query() {
      t.push('?');
      t.push_str(q);
    }
    if let Some(f) = u.fragment() {
      t.push('#');
      t.push_str(f);
    }
    t
  } else {
    u.to_string()
  };
  (text.len() <= URL_MAX).then_some(text)
}

/// A link address as Markdown takes it: spaces escaped, and
/// parentheses when they are not balanced.
fn link_text(href: &str) -> String {
  let h = href.replace(' ', "%20");
  let mut depth = 0i32;
  let mut balanced = true;
  for c in h.chars() {
    match c {
      '(' => depth += 1,
      ')' => {
        depth -= 1;
        if depth < 0 {
          balanced = false;
        }
      }
      _ => {}
    }
  }
  if balanced && depth == 0 {
    h
  } else {
    h.replace('(', "%28").replace(')', "%29")
  }
}

/// A table as Markdown: a pipe table when it has columns, its cells as
/// lines when it has one.
fn table_text(rows: &[(Vec<String>, bool)]) -> String {
  let rows: Vec<&Vec<String>> = rows
    .iter()
    .map(|(r, _)| r)
    .filter(|r| r.iter().any(|c| !c.is_empty()))
    .collect();
  let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
  if cols == 0 {
    return String::new();
  }
  if cols == 1 {
    return rows
      .iter()
      .map(|r| r[0].clone())
      .filter(|c| !c.is_empty())
      .collect::<Vec<_>>()
      .join("\n");
  }
  let cell = |r: &Vec<String>, i: usize| {
    r.get(i).map(|c| c.replace('|', "\\|")).unwrap_or_default()
  };
  let line = |r: &Vec<String>| {
    let cells: Vec<String> = (0..cols).map(|i| cell(r, i)).collect();
    format!("| {} |", cells.join(" | "))
  };
  let mut out = vec![line(rows[0])];
  out.push(format!("|{}", " --- |".repeat(cols)));
  for r in &rows[1..] {
    out.push(line(r));
  }
  out.join("\n")
}

/// Whether a `sup` holds a citation mark (`[12]`, `[a]`, `[citation
/// needed]`).
fn citation(text: &str) -> bool {
  let t = text.trim();
  t.starts_with('[') && t.ends_with(']') && t.chars().count() <= 24
}

/// The content under `root` as Markdown.
fn render(doc: &Html, root: NodeId, base: &Url) -> String {
  let Some(root) = doc.tree.get(root) else {
    return String::new();
  };
  let mut w = Writer::default();
  let mut frames: Vec<Frame> = Vec::new();
  let mut skipping: Option<NodeId> = None;
  for edge in root.traverse() {
    match edge {
      Edge::Open(node) => {
        if skipping.is_some() {
          continue;
        }
        match node.value() {
          Node::Text(t) => {
            w.text(t);
            continue;
          }
          Node::Element(_) => {}
          _ => continue,
        }
        let el = node.value().as_element().expect("an element");
        let name = el.name();
        let frame = if name == "li" && !w.in_table && w.raw == 0 {
          w.flush();
          // The marker goes on the item's first line.
          let marker = match frames
            .iter_mut()
            .rev()
            .find(|f| matches!(f, Frame::List { .. }))
          {
            Some(Frame::List {
              ordered: true,
              next,
            }) => {
              let m = format!("{next}. ");
              *next += 1;
              m
            }
            _ => "- ".to_string(),
          };
          let rest = " ".repeat(marker.len());
          w.prefixes.push(Prefix {
            first: marker,
            rest,
            used: false,
          });
          Frame::Item
        } else if name == "code" && w.raw > 0 {
          // `<pre><code class="language-rust">`: the language is here.
          if let Some(Frame::Pre { lang, .. }) = frames
            .iter_mut()
            .rev()
            .find(|f| matches!(f, Frame::Pre { .. }))
            && lang.is_empty()
          {
            *lang = code_lang(el.attr("class"));
          }
          Frame::Plain
        } else {
          open(&mut w, el, name, base)
        };
        if matches!(frame, Frame::Skip) {
          skipping = Some(node.id());
        }
        frames.push(frame);
      }
      Edge::Close(node) => {
        if !node.value().is_element() {
          continue;
        }
        if let Some(id) = skipping {
          if id != node.id() {
            continue;
          }
          skipping = None;
        }
        if let Some(frame) = frames.pop() {
          close(&mut w, frame);
        }
      }
    }
  }
  w.flush();
  tidy(&w.out)
}

/// What an element's start does; the frame for its end.
fn open(
  w: &mut Writer,
  el: &scraper::node::Element,
  name: &str,
  base: &Url,
) -> Frame {
  if w.raw > 0 {
    if name == "br" {
      w.line_break();
    }
    return Frame::Plain;
  }
  if w.in_table && name == "table" {
    w.inner_tables += 1;
  }
  if w.in_table && w.inner_tables > 0 {
    // A table inside the table: its text, flattened.
    return match name {
      "td" | "th" | "tr" | "p" | "div" | "li" | "br" => {
        w.text(" ");
        Frame::Plain
      }
      "table" => Frame::Block,
      _ => Frame::Plain,
    };
  }
  match name {
    "br" => {
      w.line_break();
      Frame::Plain
    }
    "hr" => {
      w.flush();
      if !w.in_table {
        w.block("---");
      }
      Frame::Plain
    }
    "math" => {
      let alt = el.attr("alttext").map(collapse).unwrap_or_default();
      if !alt.is_empty() {
        w.text(" ");
        w.para.push_str(&format!("`{}`", alt.replace('`', "'")));
        w.text(" ");
      }
      Frame::Skip
    }
    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !w.in_table => {
      w.flush();
      Frame::Heading(name[1..].parse().unwrap_or(2))
    }
    "ul" | "ol" if !w.in_table => {
      w.flush();
      w.lists += 1;
      w.list_start = true;
      let next = el.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
      Frame::List {
        ordered: name == "ol",
        next,
      }
    }
    "blockquote" if !w.in_table => {
      w.flush();
      w.prefixes.push(Prefix {
        first: "> ".into(),
        rest: "> ".into(),
        used: false,
      });
      Frame::Quote
    }
    "pre" => {
      w.flush();
      let class = el.attr("class");
      let mut lang = code_lang(class);
      if lang.is_empty() {
        lang = el.attr("data-lang").map(str::to_string).unwrap_or_default();
      }
      w.raw += 1;
      Frame::Pre {
        lang,
        start: w.para.len(),
      }
    }
    "code" | "kbd" | "samp" | "tt" => Frame::Wrap {
      mark: "`",
      start: w.para.len(),
    },
    "strong" | "b" => Frame::Wrap {
      mark: "**",
      start: w.para.len(),
    },
    "em" | "i" | "cite" => Frame::Wrap {
      mark: "*",
      start: w.para.len(),
    },
    "del" | "s" | "strike" => Frame::Wrap {
      mark: "~~",
      start: w.para.len(),
    },
    "a" => Frame::Link {
      href: el.attr("href").and_then(|h| link_target(h, base)),
      start: w.para.len(),
    },
    "sup" => Frame::Sup {
      start: w.para.len(),
    },
    "table" if !w.in_table => {
      w.flush();
      w.in_table = true;
      w.inner_tables = 0;
      w.rows.clear();
      Frame::Table
    }
    "tr" if w.in_table => {
      w.rows.push((Vec::new(), false));
      Frame::Row
    }
    "td" | "th" if w.in_table => {
      w.para.clear();
      w.links_end = None;
      w.space = false;
      Frame::Cell {
        start: 0,
        header: name == "th",
      }
    }
    "dt" if !w.in_table => {
      w.flush();
      Frame::Term
    }
    "dd" if !w.in_table => {
      w.flush();
      w.prefixes.push(Prefix {
        first: ": ".into(),
        rest: "  ".into(),
        used: false,
      });
      Frame::Quote
    }
    "caption" if w.in_table => Frame::Skip,
    _ if BLOCK_TAGS.contains(&name) => {
      w.flush();
      Frame::Block
    }
    _ => Frame::Plain,
  }
}

/// What an element's end does.
fn close(w: &mut Writer, frame: Frame) {
  match frame {
    Frame::Plain | Frame::Skip => {}
    Frame::Block => {
      if w.in_table && w.inner_tables > 0 {
        w.inner_tables -= 1;
        w.text(" ");
      } else {
        w.flush();
      }
    }
    Frame::Heading(level) => {
      let text = collapse(&std::mem::take(&mut w.para));
      w.space = false;
      let text = text
        .trim_end_matches(['¶', '§', '#'])
        .trim_start_matches(['¶', '§'])
        .trim()
        .to_string();
      if !text.is_empty() {
        let level = level.clamp(1, 6);
        w.block(&format!("{} {text}", "#".repeat(level)));
      }
    }
    Frame::List { .. } => {
      w.flush();
      w.lists = w.lists.saturating_sub(1);
    }
    Frame::Item => {
      w.flush();
      w.prefixes.pop();
    }
    Frame::Quote => {
      w.flush();
      w.prefixes.pop();
    }
    Frame::Pre { lang, start } => {
      w.raw = w.raw.saturating_sub(1);
      if w.raw > 0 {
        return;
      }
      let code = w.take_since(start);
      let code = code.trim_matches('\n').trim_end();
      w.para.clear();
      w.links_end = None;
      w.space = false;
      if code.trim().is_empty() {
        return;
      }
      if w.in_table {
        w.text(code);
        return;
      }
      let ticks = (longest_run(code, '`') + 1).max(3);
      let fence = "`".repeat(ticks);
      w.block(&format!("{fence}{lang}\n{code}\n{fence}"));
    }
    Frame::Wrap { mark, start } => {
      if w.raw == 0 {
        w.wrap(start, mark);
      }
    }
    Frame::Link { href, start } => {
      let inner = w.take_since(start);
      let text = inner.trim();
      if text.is_empty() {
        w.para.push_str(&inner);
        return;
      }
      let lead = inner.starts_with(' ');
      let trail = inner.ends_with(' ');
      if lead && !w.para.ends_with(' ') && !w.para.is_empty() {
        w.para.push(' ');
      }
      // Links side by side (labels, tags) are apart.
      if !lead && w.links_end == Some(w.para.len()) {
        w.para.push(' ');
      }
      match href {
        Some(h) if h == text => w.para.push_str(&format!("<{h}>")),
        Some(h) => {
          let h = link_text(&h);
          w.para.push_str(&format!("[{text}]({h})"))
        }
        None => w.para.push_str(text),
      }
      w.links_end = Some(w.para.len());
      if trail {
        w.para.push(' ');
      }
      w.space = trail;
    }
    Frame::Sup { start } => {
      let inner = w.take_since(start);
      let plain = inner.replace(['*', '`'], "");
      if citation(&plain) {
        // The space after the mark stays.
        if inner.ends_with(' ') && !w.para.ends_with(' ') {
          w.para.push(' ');
        }
        w.space = w.para.is_empty() || w.para.ends_with(' ');
      } else {
        w.para.push_str(&inner);
      }
    }
    Frame::Table => {
      w.in_table = false;
      w.para.clear();
      w.links_end = None;
      w.space = false;
      let rows = std::mem::take(&mut w.rows);
      let text = table_text(&rows);
      w.block(&text);
    }
    Frame::Row => {}
    Frame::Cell { start, header } => {
      let text = collapse(&w.take_since(start));
      w.para.clear();
      w.links_end = None;
      w.space = false;
      if let Some((row, h)) = w.rows.last_mut() {
        row.push(text);
        *h |= header;
      }
    }
    Frame::Term => {
      let text = collapse(&std::mem::take(&mut w.para));
      w.space = false;
      if !text.is_empty() {
        let text = if text.starts_with("**") {
          text
        } else {
          format!("**{text}**")
        };
        w.block(&text);
      }
    }
  }
}

/// Blank lines at most two in a row, no trailing spaces.
fn tidy(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  let mut blank = 0;
  for line in text.lines() {
    let line = line.trim_end();
    if line.is_empty() {
      blank += 1;
      if blank > 1 {
        continue;
      }
    } else {
      blank = 0;
    }
    out.push_str(line);
    out.push('\n');
  }
  out
}
