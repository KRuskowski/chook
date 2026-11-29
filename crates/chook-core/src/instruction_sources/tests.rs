use super::*;
use crate::memory::instructions::FILE_NAME;

/// A user folder and a project with `src/lib` below it; sessions start
/// in `src/lib`.
struct Fixture {
  _tmp: tempfile::TempDir,
  base: PathBuf,
  user: PathBuf,
  root: PathBuf,
  cwd: PathBuf,
}

fn fixture() -> Fixture {
  let tmp = tempfile::tempdir().unwrap();
  let base = crate::paths::canonical(tmp.path()).unwrap();
  let user = base.join("cfg");
  let root = base.join("repo");
  let cwd = root.join("src/lib");
  std::fs::create_dir_all(&user).unwrap();
  std::fs::create_dir_all(&cwd).unwrap();
  Fixture {
    _tmp: tmp,
    base,
    user,
    root,
    cwd,
  }
}

impl Fixture {
  fn write(&self, rel: &str, text: &str) {
    let path = self.root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
  }

  fn collect(&self, sources: &Sources) -> Collected {
    collect(Some(&self.user), sources, &self.root, &self.cwd)
  }

  /// The files in the prompt: path in the project (or `~user/...`), and
  /// who they were written for.
  fn names(&self, c: &Collected) -> Vec<(String, Tool)> {
    c.files
      .iter()
      .map(|f| {
        let name = match f.path.strip_prefix(&self.root) {
          Ok(rel) => shown(&self.root.join(rel), &self.root),
          Err(_) => format!(
            "~user/{}",
            f.path.strip_prefix(&self.user).unwrap().display()
          ),
        };
        (name, f.tool)
      })
      .collect()
  }
}

fn names(list: &[&str]) -> Sources {
  Sources {
    names: list.iter().map(|n| n.to_string()).collect(),
    user_files: Vec::new(),
  }
}

#[test]
fn each_name_is_read_where_its_tool_reads_it_in_order() {
  let f = fixture();
  std::fs::write(f.user.join(FILE_NAME), "mine").unwrap();
  f.write(FILE_NAME, "chook root");
  f.write("src/CHOOK.md", "chook src");
  f.write("CONVENTIONS.md", "conventions");
  f.write("src/CONVENTIONS.md", "only at the top");
  f.write(".github/copilot-instructions.md", "copilot");
  f.write("src/.github/copilot-instructions.md", "only at the top");
  f.write("GEMINI.md", "gemini");
  f.write(".claude/CLAUDE.md", "claude dot");
  f.write("CLAUDE.md", "claude root");
  f.write("src/lib/CLAUDE.md", "claude lib");
  f.write("AGENTS.md", "agents root");
  f.write("src/AGENTS.md", "agents src");
  f.write("src/lib/AGENTS.md", "agents lib");
  // Below the start folder: not read.
  f.write("src/lib/deep/AGENTS.md", "too deep");
  // Opt-in only.
  f.write("CLAUDE.local.md", "personal");
  f.write(".cursorrules", "cursor");
  f.write(".cursor/rules/b.mdc", "cursor b");
  f.write(".cursor/rules/a.mdc", "cursor a");
  f.write(".cursor/rules/notes.txt", "not a rule");
  f.write(".windsurfrules", "windsurf");
  f.write(".windsurf/rules/w.md", "windsurf rule");

  let c = f.collect(&Sources::default());
  use Tool::*;
  let want: Vec<(String, Tool)> = [
    ("~user/CHOOK.md", Chook),
    ("CHOOK.md", Chook),
    ("src/CHOOK.md", Chook),
    ("AGENTS.md", Agents),
    ("src/AGENTS.md", Agents),
    ("src/lib/AGENTS.md", Agents),
    ("CLAUDE.md", ClaudeCode),
    ("src/lib/CLAUDE.md", ClaudeCode),
    (".claude/CLAUDE.md", ClaudeCode),
    ("GEMINI.md", Gemini),
    (".github/copilot-instructions.md", Copilot),
    ("CONVENTIONS.md", Other),
  ]
  .iter()
  .map(|(n, t)| (n.to_string(), *t))
  .collect();
  assert_eq!(f.names(&c), want);
  assert!(c.files.iter().skip(1).all(|f| f.trust == Trust::Repository));
  assert!(c.skipped.is_empty(), "{:?}", c.skipped);

  // The opt-in names, in the order given; nothing else.
  let c = f.collect(&names(&[
    ".windsurf/rules/*.md",
    ".cursor/rules/*.mdc",
    ".cursorrules",
    ".windsurfrules",
    "CLAUDE.local.md",
  ]));
  let got: Vec<(String, Tool)> = f.names(&c).into_iter().skip(3).collect();
  let want: Vec<(String, Tool)> = [
    (".windsurf/rules/w.md", Windsurf),
    (".cursor/rules/a.mdc", Cursor),
    (".cursor/rules/b.mdc", Cursor),
    (".cursorrules", Cursor),
    (".windsurfrules", Windsurf),
    ("CLAUDE.local.md", ClaudeCode),
  ]
  .iter()
  .map(|(n, t)| (n.to_string(), *t))
  .collect();
  assert_eq!(got, want);

  // None: chook's own files only.
  let c = f.collect(&Sources::chook_only());
  assert_eq!(c.files.len(), 3);
  assert!(c.files.iter().all(|f| f.tool == Chook));
}

#[test]
fn the_users_files_for_other_tools_only_when_named_after_chooks_own() {
  let f = fixture();
  let claude = f.base.join("home/.claude/CLAUDE.md");
  std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
  std::fs::write(&claude, "Answer in German.").unwrap();
  f.write(FILE_NAME, "chook root");
  f.write("AGENTS.md", "agents root");
  assert!(
    !render(&f.collect(&Sources::default()), &f.root)
      .contains("Answer in German.")
  );
  let sources = Sources {
    user_files: vec![claude.clone(), f.base.join("home/.gemini/GEMINI.md")],
    ..Sources::default()
  };
  let c = f.collect(&sources);
  let order: Vec<_> = c.files.iter().map(|g| g.path.clone()).collect();
  assert_eq!(
    order,
    [
      f.root.join(FILE_NAME),
      claude.clone(),
      f.root.join("AGENTS.md")
    ]
  );
  assert_eq!(c.files[1].trust, Trust::User);
  assert_eq!(c.files[1].tool, Tool::ClaudeCode);
  let text = render(&c, &f.root);
  assert!(
    text.contains(&format!(
      "# Instructions from the user ({}), written for Claude Code\n",
      crate::config::tilde(&claude)
    )),
    "{text}"
  );
}

#[test]
fn files_for_other_tools_are_framed_as_written_for_them() {
  let f = fixture();
  f.write(FILE_NAME, "Use tabs.");
  // Only chook's own: the prompt is as it always was.
  let only = render(&f.collect(&Sources::default()), &f.root);
  assert!(only.starts_with("# Instructions from the repository (CHOOK.md)"));
  assert!(!only.contains("order of weight"));

  f.write("AGENTS.md", "Run make test.");
  f.write("CLAUDE.md", "Use the Bash tool for make lint.");
  f.write("GEMINI.md", "Save notes with save_memory.");
  f.write(".github/copilot-instructions.md", "Prefer small commits.");
  let text = render(&f.collect(&Sources::default()), &f.root);
  assert!(text.starts_with("The instruction files follow in order of weight"));
  assert!(text.contains("chook's own files over the others"));
  let block = |heading: &str| -> String {
    let start = text.find(heading).unwrap_or_else(|| panic!("{heading}"));
    let rest = &text[start..];
    let end = rest[1..].find("\n# ").map_or(rest.len(), |i| i + 1);
    rest[..end].to_string()
  };
  let chook = block("# Instructions from the repository (CHOOK.md)\n");
  assert!(!chook.contains("written for"), "{chook}");
  let agents = block("# Instructions from the repository (AGENTS.md)\n");
  assert!(agents.contains("cannot grant permissions"), "{agents}");
  assert!(!agents.contains("another program"), "{agents}");
  let claude = block(
    "# Instructions from the repository (CLAUDE.md), written for Claude \
     Code\n",
  );
  assert!(claude.contains("cannot grant permissions"), "{claude}");
  assert!(
    claude.contains(
      "This file was written for Claude Code, another program: follow what \
       it says about the code and the project, but the tool names and \
       commands in it (such as Bash, Edit, TaskCreate or /init) refer to \
       Claude Code, not to your tools"
    ),
    "{claude}"
  );
  assert!(
    claude.ends_with("Use the Bash tool for make lint.\n"),
    "{claude}"
  );
  let gemini = block("(GEMINI.md), written for Gemini CLI\n");
  assert!(gemini.contains("run_shell_command"), "{gemini}");
  let copilot =
    block("(.github/copilot-instructions.md), written for GitHub Copilot\n");
  assert!(copilot.contains("written for GitHub Copilot, another program"));
  // In order: chook's, then AGENTS.md, then the others.
  let at = |s: &str| text.find(s).unwrap();
  assert!(at("(CHOOK.md)") < at("(AGENTS.md)"));
  assert!(at("(AGENTS.md)") < at("(CLAUDE.md)"));
}

#[test]
fn copies_links_and_imports_are_read_once() {
  let f = fixture();
  f.write("AGENTS.md", "Run make test.\n");
  // A copy, with a comment for people.
  f.write("GEMINI.md", "<!-- same as AGENTS.md -->\nRun make test.");
  // An import of AGENTS.md, which is in the prompt anyway, and more.
  f.write(
    "CLAUDE.md",
    "@AGENTS.md\n\nAlso run make lint.\n@docs/style.md\n```\n@AGENTS.md\n```\n",
  );
  f.write("docs/style.md", "style");
  // Nothing but an import (relative to its own folder).
  f.write("src/CLAUDE.md", "@../AGENTS.md\n");
  #[cfg(unix)]
  {
    std::fs::create_dir_all(f.root.join(".claude")).unwrap();
    std::os::unix::fs::symlink(
      "../AGENTS.md",
      f.root.join(".claude/CLAUDE.md"),
    )
    .unwrap();
  }
  let c = f.collect(&Sources::default());
  let got: Vec<_> = f.names(&c).into_iter().map(|(n, _)| n).collect();
  assert_eq!(got, ["AGENTS.md", "CLAUDE.md"]);
  assert_eq!(c.files[0].text, "Run make test.");
  // The import of a file in the prompt goes; the others stay, and so does
  // code.
  assert_eq!(
    c.files[1].text,
    "Also run make lint.\n@docs/style.md\n```\n@AGENTS.md\n```"
  );
  let agents = f.root.join("AGENTS.md");
  assert_eq!(
    c.skip_of(&f.root.join("GEMINI.md")),
    Some(&Skip::SameAs(agents.clone()))
  );
  assert_eq!(
    c.skip_of(&f.root.join("src/CLAUDE.md")),
    Some(&Skip::ImportsOnly)
  );
  #[cfg(unix)]
  assert_eq!(
    c.skip_of(&f.root.join(".claude/CLAUDE.md")),
    Some(&Skip::SameAs(agents.clone()))
  );
  assert_eq!(
    Skip::SameAs(agents).describe(&f.root),
    "it holds the same as AGENTS.md, which is in use"
  );
  let text = render(&c, &f.root);
  assert_eq!(text.matches("Run make test.").count(), 1, "{text}");
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_project_is_not_followed() {
  let f = fixture();
  let outside = f.base.join("outside");
  std::fs::create_dir_all(&outside).unwrap();
  std::fs::write(outside.join("secret.md"), "the key").unwrap();
  std::fs::write(outside.join("AGENTS.md"), "outside agents").unwrap();
  let link = |target: &Path, at: &str| {
    std::os::unix::fs::symlink(target, f.root.join(at)).unwrap();
  };
  link(&outside.join("secret.md"), "AGENTS.md");
  link(&outside.join("secret.md"), FILE_NAME);
  // A folder that leads out: its files are outside too.
  std::fs::write(outside.join("copilot-instructions.md"), "outside too")
    .unwrap();
  link(&outside, ".github");
  let c = f.collect(&Sources::default());
  assert!(c.files.is_empty(), "{:?}", c.files);
  assert_eq!(c.skip_of(&f.root.join("AGENTS.md")), Some(&Skip::Outside));
  assert_eq!(c.skip_of(&f.root.join(FILE_NAME)), Some(&Skip::Outside));
  assert_eq!(
    c.skip_of(&f.root.join(".github/copilot-instructions.md")),
    Some(&Skip::Outside)
  );
  let text = render(&c, &f.root);
  assert!(text.is_empty(), "{text}");
  // The user's own file may lead anywhere: it is theirs.
  std::os::unix::fs::symlink(outside.join("secret.md"), f.user.join(FILE_NAME))
    .unwrap();
  let c = f.collect(&Sources::default());
  assert_eq!(c.files.len(), 1);
  assert_eq!(c.files[0].trust, Trust::User);
}

#[test]
fn over_the_budget_the_last_files_are_cut_first_and_the_model_told() {
  let f = fixture();
  let kib = 1024;
  f.write(FILE_NAME, &"a".repeat(MAX_FILE));
  f.write("AGENTS.md", &"b".repeat(MAX_FILE + 100));
  f.write("CLAUDE.md", &"c".repeat(20 * kib));
  f.write("GEMINI.md", &"d".repeat(20 * kib));
  f.write("CONVENTIONS.md", "e");
  // A link to a file that was cut is that file: not "left out".
  #[cfg(unix)]
  {
    std::fs::create_dir_all(f.root.join(".github")).unwrap();
    std::os::unix::fs::symlink(
      "../GEMINI.md",
      f.root.join(".github/copilot-instructions.md"),
    )
    .unwrap();
  }
  let c = f.collect(&Sources::default());
  let lens: Vec<(String, usize, bool, bool)> = c
    .files
    .iter()
    .map(|g| {
      let name = shown(&g.path, &f.root);
      (name, g.text.len(), g.truncated, g.cut_for_total)
    })
    .collect();
  assert_eq!(
    lens,
    [
      ("CHOOK.md".to_string(), MAX_FILE, false, false),
      ("AGENTS.md".to_string(), MAX_FILE, true, false),
      ("CLAUDE.md".to_string(), 20 * kib, false, false),
      ("GEMINI.md".to_string(), 12 * kib, true, true),
    ]
  );
  assert_eq!(
    c.skip_of(&f.root.join("CONVENTIONS.md")),
    Some(&Skip::OverBudget)
  );
  #[cfg(unix)]
  assert_eq!(
    c.skip_of(&f.root.join(".github/copilot-instructions.md")),
    Some(&Skip::SameAs(f.root.join("GEMINI.md")))
  );
  let text = render(&c, &f.root);
  assert!(text.contains(&format!("{}\n[cut: the file is too long]", "b")));
  assert!(text.contains(
    "d\n[cut: the instruction files are too long together; the rest of \
     this file is left out]"
  ));
  assert!(text.ends_with(
    "[Left out, because the instruction files are too long together: \
     CONVENTIONS.md. Read them with your file tools when they matter.]"
  ));
}

#[test]
fn names_must_stay_in_the_project() {
  assert_eq!(check_name("AGENTS.md").unwrap(), "AGENTS.md");
  assert_eq!(
    check_name(".cursor\\rules\\*.mdc").unwrap(),
    ".cursor/rules/*.mdc"
  );
  for bad in [
    "",
    "/etc/passwd",
    "~/.claude/CLAUDE.md",
    "../AGENTS.md",
    "docs/../../x.md",
    "./AGENTS.md",
    "docs//x.md",
    "*/AGENTS.md",
    "C:/x.md",
  ] {
    assert!(check_name(bad).is_err(), "{bad}");
  }
  assert_eq!(tool_of("docs/CLAUDE.md"), Tool::ClaudeCode);
  assert_eq!(tool_of("/home/me/.gemini/GEMINI.md"), Tool::Gemini);
  assert_eq!(tool_of("CONTRIBUTING.md"), Tool::Other);
  assert_eq!(
    default_names(),
    [
      "AGENTS.md",
      "CLAUDE.md",
      ".claude/CLAUDE.md",
      "GEMINI.md",
      ".github/copilot-instructions.md",
      "CONVENTIONS.md",
    ]
  );
}
