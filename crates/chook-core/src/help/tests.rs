use super::*;

#[test]
fn the_user_documents_are_packed_and_the_developer_ones_not() {
  let names: Vec<String> = documents().into_iter().map(|(n, _)| n).collect();
  for want in [
    "usage.md",
    "projects.md",
    "providers.md",
    "permissions.md",
    "memory.md",
    "desktop-app.md",
    "README.md",
  ] {
    assert!(names.iter().any(|n| n == want), "{want} in {names:?}");
  }
  for left_out in ["architecture.md", "evals.md", "protocol.md"] {
    assert!(!names.iter().any(|n| n == left_out), "{left_out}");
  }
  let usage = documents()
    .into_iter()
    .find(|(n, _)| n == "usage.md")
    .unwrap()
    .1;
  assert!(usage.starts_with("# Using chook"), "{}", &usage[..40]);
}

#[test]
fn the_maintainers_sections_are_left_out() {
  let help = help();
  for s in help.sections() {
    assert!(
      !s.path.iter().any(|h| h.contains("for the maintainer")),
      "{}",
      s.title()
    );
    assert!(
      !s.path.iter().any(|h| h.contains("Velopack")),
      "{}",
      s.title()
    );
  }
}

#[test]
fn slash_commands_and_topics_are_sections_too() {
  let help = help();
  let add_dir = help
    .sections()
    .iter()
    .find(|s| s.reference() == "/help add-dir")
    .expect("/add-dir");
  assert!(add_dir.text.starts_with("/add-dir "), "{}", add_dir.text);
  assert!(
    help
      .sections()
      .iter()
      .any(|s| s.reference() == "/help modes" && s.text.contains("yolo"))
  );
  // Hidden commands stay hidden.
  assert!(!help.sections().iter().any(|s| s.reference() == "/help egg"));
}

/// The questions of [`quality::CASES`] find a section that answers them
/// among the first three, by words alone (no model in the tests).
#[test]
fn real_questions_find_their_section_among_the_first_three() {
  let help = help();
  let mut missed = Vec::new();
  for (q, answers) in quality::CASES {
    let found: Vec<String> = help
      .search(q, None, 3, None)
      .iter()
      .map(|f| f.section.reference())
      .collect();
    if quality::rank(&found, answers).is_none() {
      missed.push(format!("{q:?}: got {found:?}, want one of {answers:?}"));
    }
  }
  assert!(missed.is_empty(), "{}", missed.join("\n"));
}

#[test]
fn the_answers_of_the_questions_exist() {
  let refs: Vec<String> =
    help().sections().iter().map(Section::reference).collect();
  for (q, answers) in quality::CASES.iter().chain(quality::MORE_CASES) {
    for a in *answers {
      assert!(refs.iter().any(|r| r == a), "{q:?}: no section {a}");
    }
  }
}

#[test]
fn a_query_over_all_documents_is_fast() {
  let help = help();
  let started = std::time::Instant::now();
  for (q, _) in quality::CASES {
    help.search(q, None, 4, None);
  }
  let each = started.elapsed() / quality::CASES.len() as u32;
  // Well under a millisecond in a release build; a debug build on a
  // busy machine gets room.
  assert!(each < std::time::Duration::from_millis(50), "{each:?}");
}

#[test]
fn a_topic_keeps_to_its_document() {
  let help = help();
  assert_eq!(help.topic_docs("projects"), ["projects.md"]);
  assert_eq!(help.topic_docs("docs/projects.md"), ["projects.md"]);
  assert_eq!(help.topic_docs("app"), ["desktop-app.md"]);
  assert_eq!(help.topic_docs("slash commands"), [CATALOGUE]);
  assert!(help.topic_docs("nothing-like-it").is_empty());
  let found = help.search("add a folder", Some("desktop-app"), 4, None);
  assert!(!found.is_empty());
  assert!(found.iter().all(|f| f.section.doc == "desktop-app.md"));
  // An unknown topic searches everything.
  assert!(!help.search("add a folder", Some("zzz"), 4, None).is_empty());
}

#[test]
fn one_part_of_a_long_section_is_enough() {
  let help = help();
  let found = help.search("helper agents workspaces merge", None, 10, None);
  let mut keys: Vec<(String, String)> = found
    .iter()
    .map(|f| (f.section.doc.clone(), f.section.anchor.clone()))
    .collect();
  let n = keys.len();
  keys.dedup();
  keys.sort();
  keys.dedup();
  assert_eq!(keys.len(), n);
}

#[test]
fn nothing_found_for_words_the_documents_lack() {
  assert!(help().search("xylophone zebra", None, 4, None).is_empty());
  assert!(help().search("   ", None, 4, None).is_empty());
}

#[test]
fn synonyms_add_the_documents_words() {
  assert_eq!(synonyms("how do I switch provider"), "choose change");
  assert_eq!(synonyms("change the font size"), "text zoom");
  assert_eq!(synonyms("nothing here"), "");
}

#[test]
fn rendering_cuts_long_text_and_names_the_place() {
  let s = Section {
    doc: "projects.md".into(),
    path: vec!["Projects".into(), "Folders for one session".into()],
    anchor: "folders-for-one-session".into(),
    text: format!("{}first.\n\n{}", "word ".repeat(30), "more ".repeat(400)),
    part: (1, 1),
  };
  let found = [Found {
    section: &s,
    score: 1.0,
    meaning: false,
  }];
  let text = render(&found, 200).unwrap();
  assert!(
    text.starts_with(
      "[1] Projects › Folders for one session \
       (docs/projects.md#folders-for-one-session)\nword word"
    ),
    "{text}"
  );
  // Cut at the end of the first paragraph.
  assert!(text.ends_with("word first. …"), "{text}");
  // Without a late paragraph, line or sentence end: at the limit.
  let cut = trimmed(&"more ".repeat(100), 200);
  assert!(cut.ends_with(" …") && cut.len() < 210, "{cut}");
  assert!(render(&[], 200).is_none());
  assert_eq!(trimmed("short", 200), "short");
}

#[test]
fn the_installation_block_names_the_session_but_no_secrets() {
  use crate::projects::{Folder, FolderAccess};
  let session = install::Session {
    provider: "work".into(),
    model: "big-model".into(),
    mode: Some("auto-edit".into()),
    project: Some("shop".into()),
    folders: vec![
      Folder {
        name: "api".into(),
        path: std::path::PathBuf::from("/srv/api"),
        access: FolderAccess::Write,
      },
      Folder {
        name: "notes".into(),
        path: std::path::PathBuf::from("/srv/notes"),
        access: FolderAccess::Read,
      },
    ],
    sandbox: Some("Landlock fully enforced (ABI 7)".into()),
  };
  let text = install::render(Some(&session));
  for want in [
    concat!("chook ", env!("CARGO_PKG_VERSION")),
    "provider `work`, model `big-model`, mode auto-edit",
    "Project `shop`",
    "`notes` = /srv/notes (read only)",
    "`api` = /srv/api (read and write)",
    "Sandbox: Landlock fully enforced (ABI 7)",
    "config.toml",
  ] {
    assert!(text.contains(want), "{want:?} in\n{text}");
  }
  let sep = std::path::MAIN_SEPARATOR;
  assert!(
    text.contains(&format!("/srv/api{sep}.chook{sep}config.toml")),
    "{text}"
  );
  assert!(!text.contains("http"), "{text}");
  // Without a session: the installation alone.
  let plain = install::render(None);
  assert!(plain.contains("Data folder"), "{plain}");
  assert!(!plain.contains("This session"), "{plain}");
}

#[test]
fn the_tool_answers_with_sections_and_the_installation() {
  let done = tool::run(
    r#"{"query": "how do I add a folder to the project"}"#,
    None,
    None,
  );
  assert!(!done.failed, "{}", done.result);
  assert!(
    done
      .result
      .contains("docs/projects.md#folders-for-one-session"),
    "{}",
    done.result
  );
  assert!(done.result.contains("This installation"), "{}", done.result);
  assert!(done.title.contains("add a folder"), "{}", done.title);
  let topic =
    tool::run(r#"{"query": "add a folder", "topic": "zzz"}"#, None, None);
  assert!(
    topic.result.contains("No document is called"),
    "{}",
    topic.result
  );
  let bad = tool::run(r#"{"topic": "x"}"#, None, None);
  assert!(bad.failed);
  assert!(
    bad.result.starts_with("Error: chook_help needs"),
    "{}",
    bad.result
  );
}

/// A model that knows two meanings: cats and cars.
struct Meanings {
  ready: bool,
  passages: std::sync::atomic::AtomicUsize,
}

fn meaning_of(text: &str) -> Vec<f32> {
  let t = text.to_lowercase();
  let mut v = vec![0.1f32; 8];
  if ["cat", "feline", "kitten"].iter().any(|w| t.contains(w)) {
    v[0] = 1.0;
  }
  if ["car", "engine", "vehicle"].iter().any(|w| t.contains(w)) {
    v[1] = 1.0;
  }
  v
}

impl crate::memory::embed::Embedder for Meanings {
  fn model(&self) -> Option<crate::memory::store::VectorModel> {
    Some(crate::memory::store::VectorModel {
      key: "local:test".into(),
      dims: 8,
    })
  }
  fn ready(&self) -> bool {
    self.ready
  }
  fn query(&self, text: &str) -> crate::memory::embed::QueryVector {
    crate::memory::embed::QueryVector {
      vector: self.ready.then(|| meaning_of(text)),
      note: None,
    }
  }
  fn passages(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
    self
      .passages
      .fetch_add(texts.len(), std::sync::atomic::Ordering::SeqCst);
    Ok(texts.iter().map(|t| meaning_of(t)).collect())
  }
  fn min_similarity(&self) -> Option<f64> {
    Some(0.5)
  }
}

#[test]
fn meaning_finds_a_section_without_its_words_once_the_model_is_ready() {
  let section = |h: &str, text: &str| Section {
    doc: "pets.md".into(),
    path: vec!["Pets".into(), h.into()],
    anchor: chunk::slug(h),
    text: text.into(),
    part: (1, 1),
  };
  let help = Help::new(vec![
    section("Sleeping", "The feline sleeps sixteen hours a day."),
    section("Oil", "The engine needs oil every year."),
    section("Rain", "Rain falls in November."),
    section("Money", "Invoices are paid within thirty days."),
    section("Snow", "Snow falls in January."),
    section("Tea", "Tea is drunk at five."),
  ]);
  let off = Meanings {
    ready: false,
    passages: Default::default(),
  };
  assert!(help.search("kitten", None, 3, Some(&off)).is_empty());
  // A model that is not ready is never asked.
  assert_eq!(off.passages.load(std::sync::atomic::Ordering::SeqCst), 0);
  let on = Meanings {
    ready: true,
    passages: Default::default(),
  };
  let found = help.search("kitten", None, 3, Some(&on));
  assert_eq!(found[0].section.anchor, "sleeping", "{found:?}");
  assert!(found[0].meaning);
  // The sections got their vectors once.
  help.search("vehicle", None, 3, Some(&on));
  assert_eq!(on.passages.load(std::sync::atomic::Ordering::SeqCst), 6);
  assert!(help.has_vectors(&on));
}
