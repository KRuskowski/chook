//! A small tree of an XML part, for the Word, PowerPoint and OpenDocument
//! readers, which walk their documents' structure.
//!
//! Elements and attributes keep their local names only (`w:p` is `p`):
//! the parts use fixed prefixes, and no reader here needs to tell two
//! namespaces' elements of the same name apart.
//!
//! Safe with hostile input: a document type declaration is skipped and
//! never read, so no entity is defined, no external entity or file is
//! loaded and nothing expands (quick-xml resolves no DTD); only the five
//! predefined entities and character references are replaced, unknown
//! references are dropped. The tree is limited in depth ([`MAX_DEPTH`])
//! and size ([`MAX_NODES`]), so a part cannot exhaust the stack or the
//! memory beyond what its (already limited) text takes.

use anyhow::{Result, bail};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

/// The deepest nesting of elements read.
pub const MAX_DEPTH: usize = 400;
/// The most elements and texts of one part.
pub const MAX_NODES: usize = 8_000_000;

/// An element.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
  /// The local name (`p` of `w:p`).
  pub name: String,
  /// Attributes by local name, values unescaped.
  pub attrs: Vec<(String, String)>,
  pub kids: Vec<Kid>,
}

/// What an element holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Kid {
  Node(Node),
  Text(String),
}

impl Node {
  pub fn is(&self, local: &str) -> bool {
    self.name == local
  }

  /// The value of attribute `local`.
  pub fn attr(&self, local: &str) -> Option<&str> {
    self
      .attrs
      .iter()
      .find(|(k, _)| k == local)
      .map(|(_, v)| v.as_str())
  }

  /// The child elements.
  pub fn nodes(&self) -> impl Iterator<Item = &Node> {
    self.kids.iter().filter_map(|k| match k {
      Kid::Node(n) => Some(n),
      Kid::Text(_) => None,
    })
  }

  /// The first child element called `local`.
  pub fn child(&self, local: &str) -> Option<&Node> {
    self.nodes().find(|n| n.name == local)
  }

  /// The child elements called `local`.
  pub fn children<'a>(
    &'a self,
    local: &'a str,
  ) -> impl Iterator<Item = &'a Node> + 'a {
    self.nodes().filter(move |n| n.name == local)
  }

  /// The first element called `local` below this one, depth first.
  pub fn find(&self, local: &str) -> Option<&Node> {
    let mut stack: Vec<&Node> = self.nodes().collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
      if n.name == local {
        return Some(n);
      }
      let before = stack.len();
      stack.extend(n.nodes());
      stack[before..].reverse();
    }
    None
  }

  /// Every element called `local` below this one, in document order
  /// (not those inside a match).
  pub fn find_all(&self, local: &str) -> Vec<&Node> {
    let mut out = Vec::new();
    let mut stack: Vec<&Node> = self.nodes().collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
      if n.name == local {
        out.push(n);
        continue;
      }
      let before = stack.len();
      stack.extend(n.nodes());
      stack[before..].reverse();
    }
    out
  }

  /// All text below this element, in order.
  pub fn text(&self) -> String {
    let mut out = String::new();
    let mut stack: Vec<&Kid> = self.kids.iter().rev().collect();
    while let Some(k) = stack.pop() {
      match k {
        Kid::Text(t) => out.push_str(t),
        Kid::Node(n) => stack.extend(n.kids.iter().rev()),
      }
    }
    out
  }
}

/// The local part of a qualified name.
fn local(name: &str) -> &str {
  name.rsplit_once(':').map_or(name, |(_, l)| l)
}

fn element(e: &BytesStart) -> Result<Node> {
  let name = local(e.name().as_ref()).to_string();
  let mut attrs = Vec::new();
  for a in e.attributes().with_checks(false) {
    let a = a?;
    let key = local(a.key.as_ref()).to_string();
    let value = a
      .normalized_value(quick_xml::XmlVersion::Implicit1_0)
      .map(|v| v.into_owned())
      .unwrap_or_else(|_| a.value.clone().into_owned());
    attrs.push((key, value));
  }
  Ok(Node {
    name,
    attrs,
    kids: Vec::new(),
  })
}

/// The root element of `xml`; see the module docs.
pub fn parse(xml: &str) -> Result<Node> {
  let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
  let mut reader = Reader::from_str(xml);
  reader.config_mut().check_end_names = false;
  // A document node holding the root.
  let mut stack: Vec<Node> = vec![Node::default()];
  let mut count = 0usize;
  let push_text = |stack: &mut Vec<Node>, t: &str| {
    let Some(top) = stack.last_mut() else {
      return;
    };
    if let Some(Kid::Text(last)) = top.kids.last_mut() {
      last.push_str(t);
    } else {
      top.kids.push(Kid::Text(t.to_string()));
    }
  };
  loop {
    let event = match reader.read_event() {
      Ok(e) => e,
      Err(e) => bail!("the XML is damaged: {e}"),
    };
    match event {
      Event::Start(e) => {
        count += 1;
        if stack.len() > MAX_DEPTH {
          bail!("the XML is nested too deeply");
        }
        stack.push(element(&e)?);
      }
      Event::Empty(e) => {
        count += 1;
        let node = element(&e)?;
        if let Some(top) = stack.last_mut() {
          top.kids.push(Kid::Node(node));
        }
      }
      Event::End(_) => {
        if stack.len() > 1 {
          let node = stack.pop().unwrap_or_default();
          if let Some(top) = stack.last_mut() {
            top.kids.push(Kid::Node(node));
          }
        }
      }
      Event::Text(t) => {
        if stack.len() > 1 {
          count += 1;
          push_text(&mut stack, &t.xml10_content());
        }
      }
      Event::CData(t) => {
        if stack.len() > 1 {
          count += 1;
          push_text(&mut stack, &t.xml10_content());
        }
      }
      Event::GeneralRef(r) => {
        if stack.len() > 1 {
          let resolved = match r.resolve_char_ref() {
            Ok(Some(c)) => Some(c.to_string()),
            Ok(None) => quick_xml::escape::resolve_predefined_entity(&r)
              .map(str::to_string),
            Err(_) => None,
          };
          // Anything else would be defined in a DTD: never expanded.
          if let Some(s) = resolved {
            push_text(&mut stack, &s);
          }
        }
      }
      Event::Eof => break,
      // Declarations, the DTD, comments, processing instructions.
      _ => {}
    }
    if count > MAX_NODES {
      bail!("the XML is too large");
    }
  }
  // Close what an unfinished document left open.
  while stack.len() > 1 {
    let node = stack.pop().unwrap_or_default();
    if let Some(top) = stack.last_mut() {
      top.kids.push(Kid::Node(node));
    }
  }
  let doc = stack.pop().unwrap_or_default();
  match doc.kids.into_iter().find_map(|k| match k {
    Kid::Node(n) => Some(n),
    Kid::Text(_) => None,
  }) {
    Some(root) => Ok(root),
    None => bail!("the XML has no element"),
  }
}
