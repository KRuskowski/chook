//! Documents in the terminal: `/documents` lists the indexed documents of
//! the conversation, the project and global ones; `/documents keep NAME
//! [project|global]` keeps one for later conversations, `/documents
//! forget NAME` deletes one. While a large file is indexed, its line
//! shows the progress (see docs/documents.md).

use chook_protocol as p;

use chook_core::attach::size_label;

/// What `/documents` was asked to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
  List,
  Keep(String, p::DocumentScope),
  Forget(String),
}

/// `/documents`, `/documents keep NAME [project|global]`, `/documents
/// forget NAME`; the error says how to use it. A name may have spaces.
pub fn parse(arg: Option<&str>) -> Result<Arg, String> {
  let usage = "use /documents, /documents keep NAME [project|global] or \
               /documents forget NAME";
  let Some(arg) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
    return Ok(Arg::List);
  };
  let (verb, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
  let rest = rest.trim();
  match verb {
    "list" if rest.is_empty() => Ok(Arg::List),
    "keep" if !rest.is_empty() => {
      let (name, to) = match rest.rsplit_once(char::is_whitespace) {
        Some((name, "project")) => (name, p::DocumentScope::Project),
        Some((name, "global")) => (name, p::DocumentScope::Global),
        _ => (rest, p::DocumentScope::Project),
      };
      Ok(Arg::Keep(name.trim().to_string(), to))
    }
    "forget" if !rest.is_empty() => Ok(Arg::Forget(rest.to_string())),
    _ => Err(usage.to_string()),
  }
}

/// `312 pages`, `2,400 lines`.
fn extent(pages: Option<u32>, lines: Option<u64>) -> String {
  match (pages, lines) {
    (Some(1), _) => "1 page".into(),
    (Some(n), _) => format!("{n} pages"),
    (None, Some(1)) => "1 line".into(),
    (None, Some(n)) => format!("{n} lines"),
    _ => String::new(),
  }
}

/// Where a document is kept, for the list.
fn scope(d: &p::DocumentInfo) -> String {
  match d.scope {
    p::DocumentScope::Conversation => "this conversation".into(),
    p::DocumentScope::Project => match &d.scope_label {
      Some(name) => format!("project {name}"),
      None => "the project".into(),
    },
    p::DocumentScope::Global => "every project".into(),
  }
}

/// The lines `/documents` prints.
pub fn list_lines(list: &p::DocumentList) -> Vec<String> {
  if !list.enabled {
    return vec![format!(
      "documents are off: {}",
      list
        .off
        .as_deref()
        .unwrap_or("this session cannot index files")
    )];
  }
  if list.documents.is_empty() {
    return vec![
      "no documents yet: a large text file or PDF you attach is indexed \
       here, and the model searches it"
        .into(),
    ];
  }
  let mut out = Vec::new();
  for d in &list.documents {
    let vectors = if d.vectors {
      "words and meaning"
    } else if list.meaning {
      "words (meaning: soon)"
    } else {
      "words only"
    };
    out.push(format!(
      "{} · {} · {} · {} passages · search by {vectors} · {}",
      d.name,
      extent(d.pages, d.lines),
      size_label(d.size),
      d.chunks,
      scope(d)
    ));
  }
  out.push(
    "/documents keep NAME [project|global] keeps one for later \
     conversations · /documents forget NAME deletes one"
      .into(),
  );
  out
}

/// The animated line while a file is indexed: `indexing manual.pdf ·
/// pages 120/312`.
pub fn indexing_label(
  name: &str,
  stage: &str,
  done: u64,
  total: u64,
) -> String {
  let what = match stage {
    "reading" => "reading".to_string(),
    "chunking" => format!("cutting into passages · {done}/{total}"),
    "vectors" => format!("meaning search · {done}/{total} passages"),
    "indexing" => format!("indexing · {done}/{total} passages"),
    other => other.to_string(),
  };
  format!("indexing {name} · {what}")
}

/// The final line of an indexing: title and detail.
pub fn indexed_lines(d: &p::DocumentInfo) -> (String, String) {
  let search = if d.vectors {
    "searched by words and meaning"
  } else {
    "searched by words (meaning once the local model is ready)"
  };
  (
    format!("indexed {}", d.name),
    format!(
      "{} · {} passages · {search}; the model gets an outline instead of \
       ~{} tokens",
      extent(d.pages, d.lines),
      d.chunks,
      tokens_label(d.text_tokens)
    ),
  )
}

/// The line after `/documents keep`.
pub fn kept_line(d: &p::DocumentInfo) -> String {
  match d.scope {
    p::DocumentScope::Conversation => {
      format!("{} belongs to this conversation again", d.name)
    }
    _ => format!(
      "kept {} for {}: later conversations there can search it",
      d.name,
      scope(d)
    ),
  }
}

/// `1.2k`, `640`.
pub fn tokens_label(n: u64) -> String {
  if n >= 10_000 {
    format!("{}k", n / 1000)
  } else if n >= 1000 {
    format!("{:.1}k", n as f64 / 1000.0)
  } else {
    n.to_string()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn doc(
    name: &str,
    scope: p::DocumentScope,
    vectors: bool,
  ) -> p::DocumentInfo {
    p::DocumentInfo {
      id: "d0000abcd".into(),
      name: name.into(),
      format: p::DocumentFormat::Pdf,
      size: 4_100_000,
      pages: Some(312),
      lines: None,
      chunks: 610,
      text_tokens: 251_000,
      headings: 40,
      scope,
      scope_label: Some("chook".into()),
      vectors,
      added: "2026-11-29T12:00:00+01:00".into(),
      in_conversation: scope == p::DocumentScope::Conversation,
      url: None,
    }
  }

  #[test]
  fn the_command_takes_keep_and_forget() {
    assert_eq!(parse(None), Ok(Arg::List));
    assert_eq!(parse(Some(" ")), Ok(Arg::List));
    assert_eq!(
      parse(Some("keep manual.pdf")),
      Ok(Arg::Keep("manual.pdf".into(), p::DocumentScope::Project))
    );
    assert_eq!(
      parse(Some("keep my notes.md global")),
      Ok(Arg::Keep("my notes.md".into(), p::DocumentScope::Global))
    );
    assert_eq!(
      parse(Some("forget d12ab34cd")),
      Ok(Arg::Forget("d12ab34cd".into()))
    );
    assert!(
      parse(Some("keep"))
        .unwrap_err()
        .starts_with("use /documents")
    );
    assert!(parse(Some("delete x")).is_err());
  }

  #[test]
  fn the_list_says_where_and_how_each_is_searched() {
    let list = p::DocumentList {
      documents: vec![
        doc("manual.pdf", p::DocumentScope::Conversation, false),
        doc("spec.pdf", p::DocumentScope::Project, true),
      ],
      enabled: true,
      off: None,
      meaning: true,
    };
    let lines = list_lines(&list);
    assert_eq!(
      lines[0],
      "manual.pdf · 312 pages · 4.1 MB · 610 passages · search by words \
       (meaning: soon) · this conversation"
    );
    assert_eq!(
      lines[1],
      "spec.pdf · 312 pages · 4.1 MB · 610 passages · search by words and \
       meaning · project chook"
    );
    assert!(lines[2].starts_with("/documents keep NAME"));
    let empty = p::DocumentList {
      enabled: true,
      ..p::DocumentList::default()
    };
    assert!(list_lines(&empty)[0].starts_with("no documents yet"));
    let off = p::DocumentList::default();
    assert!(list_lines(&off)[0].starts_with("documents are off"));
  }

  #[test]
  fn indexing_shows_its_progress_and_what_it_saved() {
    assert_eq!(
      indexing_label("m.pdf", "chunking", 120, 312),
      "indexing m.pdf · cutting into passages · 120/312"
    );
    let (title, detail) =
      indexed_lines(&doc("m.pdf", p::DocumentScope::Conversation, true));
    assert_eq!(title, "indexed m.pdf");
    assert_eq!(
      detail,
      "312 pages · 610 passages · searched by words and meaning; the model \
       gets an outline instead of ~251k tokens"
    );
    assert_eq!(
      kept_line(&doc("m.pdf", p::DocumentScope::Project, true)),
      "kept m.pdf for project chook: later conversations there can search it"
    );
  }
}
