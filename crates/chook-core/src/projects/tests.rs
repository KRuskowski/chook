use super::*;

struct Dirs {
  _tmp: tempfile::TempDir,
  base: PathBuf,
  projects: PathBuf,
  guard: Guard,
}

/// A home folder with `dev/api`, `dev/web` and `notes`, and chook's
/// config folder in it.
fn dirs() -> Dirs {
  let tmp = tempfile::tempdir().unwrap();
  let base = crate::paths::canonical(tmp.path()).unwrap();
  for d in [
    "home/dev/api/src",
    "home/dev/web",
    "home/notes",
    "home/.cfg/projects",
  ] {
    std::fs::create_dir_all(base.join(d)).unwrap();
  }
  std::fs::write(base.join("home/.cfg/config.toml"), "").unwrap();
  let cfg = base.join("home/.cfg");
  let guard = Guard {
    home: Some(base.join("home")),
    own: vec![cfg.join("config.toml"), cfg.join("keys"), cfg.join(DIR)],
  };
  Dirs {
    projects: cfg.join(DIR),
    base,
    _tmp: tmp,
    guard,
  }
}

/// `set` with `path` added in a chat: the folders after it, and what
/// the user is told.
fn added(
  set: &Folders,
  path: &Path,
  access: FolderAccess,
) -> (Folders, Vec<String>) {
  match set.adding(path, access, None, Via::Chat).unwrap() {
    Addition::Changed { folders, notes } => (folders, notes),
    Addition::Reachable(note) => panic!("nothing added: {note}"),
  }
}

/// What adding `path` to `set` in a chat says, when it changes nothing.
fn reachable(set: &Folders, path: &Path, access: FolderAccess) -> String {
  match set.adding(path, access, None, Via::Chat).unwrap() {
    Addition::Reachable(note) => note,
    Addition::Changed { folders, .. } => {
      panic!("changed to {}", folders.summary())
    }
  }
}

fn folder(name: &str, path: &Path, access: FolderAccess) -> Folder {
  Folder {
    name: name.into(),
    path: path.to_path_buf(),
    access,
  }
}

#[test]
fn a_project_file_names_its_folders() {
  let d = dirs();
  let api = d.base.join("home/dev/api");
  let notes = d.base.join("home/notes");
  // Literal TOML strings ('...'): Windows paths have backslashes.
  let text = format!(
    "folders = [\n  {{ path = '{}', name = \"backend\" }},\n  {{ path = \
     '{}', access = \"read\" }},\n]\nmodel = \"m-1\"\nmode = \"ask\"\n\
     order = [\"backend\"]\n",
    api.display(),
    notes.display()
  );
  let p = parse("stack", Path::new("stack.toml"), &text).unwrap();
  assert_eq!(p.folders.project.as_deref(), Some("stack"));
  assert_eq!(
    p.folders.list,
    [
      folder("backend", &api, FolderAccess::Write),
      folder("notes", &notes, FolderAccess::Read),
    ]
  );
  assert_eq!(p.model.as_deref(), Some("m-1"));
  assert_eq!(p.mode, Some(Mode::Ask));
  assert_eq!(p.order, ["backend"]);
  assert_eq!(p.folders.summary(), "backend (rw) · notes (ro)");
  // Also as an array of tables.
  let text = format!("[[folders]]\npath = '{}'\n", api.display());
  let p = parse("one", Path::new("one.toml"), &text).unwrap();
  assert_eq!(p.folders.list[0].name, "api");
}

#[test]
fn bad_project_files_say_what_is_wrong() {
  // The paths below are absolute on Unix; on Windows they need a drive.
  let e = |text: &str| {
    let text = if cfg!(windows) {
      text.replace("\"/", "\"C:/")
    } else {
      text.to_string()
    };
    parse("p", Path::new("p.toml"), &text)
      .unwrap_err()
      .to_string()
  };
  assert!(e("").contains("names no folder"), "{}", e(""));
  assert!(e("folders = [{ path = \"rel/x\" }]").contains("absolute path"));
  let two = "folders = [{ path = \"/a/x\" }, { path = \"/b/x\" }]";
  assert!(e(two).contains("give one a `name`"), "{}", e(two));
  let named = "folders = [{ path = \"/a/x\", name = \"y\" }, { path = \
               \"/b/x\", name = \"Y\" }]";
  assert!(e(named).contains("two folders are called"), "{}", e(named));
  let slash = "folders = [{ path = \"/a/x\", name = \"a/b\" }]";
  assert!(e(slash).contains("not a valid folder name"), "{}", e(slash));
  let dots = "folders = [{ path = \"/a/x\", name = \"..\" }]";
  assert!(e(dots).contains("not a valid folder name"), "{}", e(dots));
  let order = "folders = [{ path = \"/a/x\" }]\norder = [\"web\"]";
  assert!(e(order).contains("not one of the folders"), "{}", e(order));
  let unknown = "folders = [{ path = \"/a/x\" }]\nextra_write = [\"/\"]";
  assert!(e(unknown).contains("line 2"), "{}", e(unknown));
  let access = "folders = [{ path = \"/a/x\", access = \"all\" }]";
  assert!(e(access).contains("line 1"), "{}", e(access));
}

#[test]
fn folders_are_checked_like_extra_folders() {
  let d = dirs();
  let home = d.base.join("home");
  let api = home.join("dev/api");
  let check = |list: Vec<Folder>| {
    Folders {
      project: Some("p".into()),
      list,
    }
    .checked(&d.guard, false)
  };
  let err = |list: Vec<Folder>| check(list).unwrap_err().to_string();
  let w = FolderAccess::Write;
  assert!(
    err(vec![folder("x", &home.join("nope"), w)]).contains("cannot be used")
  );
  assert!(err(vec![folder("x", Path::new("/"), w)]).contains("file system"));
  assert!(err(vec![folder("x", &home, w)]).contains("whole home folder"));
  let e = err(vec![folder("x", &home.join(".cfg"), w)]);
  assert!(e.contains("chook's own config"), "{e}");
  let e = err(vec![folder("x", &home.join(".cfg/projects"), w)]);
  assert!(e.contains("chook's own config"), "{e}");
  let e = err(vec![folder("a", &api, w), folder("s", &api.join("src"), w)]);
  assert!(e.contains("overlap"), "{e}");
  let e = err(vec![folder("a", &api, w), folder("b", &api, w)]);
  assert!(e.contains("overlap"), "{e}");
  let e = err(vec![
    folder("a", &api, w),
    folder("A", &home.join("dev/web"), w),
  ]);
  assert!(e.contains("two folders are called"), "{e}");
  // A link to a folder counts as that folder.
  #[cfg(unix)]
  {
    std::os::unix::fs::symlink(&api, home.join("api-link")).unwrap();
    let e = err(vec![
      folder("a", &api, w),
      folder("b", &home.join("api-link"), w),
    ]);
    assert!(e.contains("overlap"), "{e}");
  }
  let ok = check(vec![
    folder("api", &api, w),
    folder("notes", &home.join("notes"), FolderAccess::Read),
  ])
  .unwrap();
  assert!(ok.multi());
  // The folder an ad hoc session started in only has to exist, as
  // without other folders.
  let adhoc = Folders {
    project: None,
    list: vec![
      folder("home", &home, w),
      folder("api", &d.base.join("x"), w),
    ],
  };
  assert!(adhoc.checked(&d.guard, true).is_err());
  let adhoc = Folders::single(&home);
  assert!(adhoc.checked(&d.guard, true).is_ok());
  assert!(adhoc.checked(&d.guard, false).is_err());
}

#[test]
fn folders_added_for_a_session_get_unique_names() {
  let d = dirs();
  let api = d.base.join("home/dev/api");
  let set = Folders::single(&api);
  let other_api = d.base.join("home/other/api");
  let (next, _) = added(&set, &other_api, FolderAccess::Read);
  let (next, notes) =
    added(&next, &d.base.join("home/x/../notes"), FolderAccess::Write);
  assert!(notes.is_empty(), "{notes:?}");
  assert_eq!(next.names(), ["api", "api-2", "notes"]);
  assert_eq!(next.list[2].path, d.base.join("home/notes"));
  assert!(
    next
      .adding(Path::new("rel"), FolderAccess::Write, None, Via::Chat)
      .is_err()
  );
  let e = next
    .adding(
      &d.base.join("q"),
      FolderAccess::Write,
      Some("NOTES"),
      Via::Chat,
    )
    .unwrap_err()
    .to_string();
  assert!(e.contains("already"), "{e}");
  // The folder chook started in stays; the others can go.
  assert!(next.without("api").is_err());
  assert_eq!(next.without("api-2").unwrap().names(), ["api", "notes"]);
  assert!(
    next
      .without("nope")
      .unwrap_err()
      .to_string()
      .contains("api-2")
  );
  // A named project may leave out any folder but its last.
  let mut named = next.clone();
  named.project = Some("p".into());
  assert_eq!(named.without("api").unwrap().names(), ["api-2", "notes"]);
}

#[test]
fn a_folder_inside_a_folder_of_the_session_is_there_already() {
  let d = dirs();
  let home = d.base.join("home");
  let api = home.join("dev/api");
  let (w, r) = (FolderAccess::Write, FolderAccess::Read);
  let set = Folders::single(&api);
  let n = reachable(&set, &api.join("src"), w);
  assert!(n.contains("is already inside"), "{n}");
  assert!(n.contains("`api`") && n.contains("read and change"), "{n}");
  assert!(reachable(&set, &api.join("src"), r).contains("already inside"));
  // Written another way, or through a link.
  let n = reachable(&set, &home.join("dev/web/../api/src"), w);
  assert!(n.contains("already inside"), "{n}");
  #[cfg(unix)]
  {
    std::os::unix::fs::symlink(api.join("src"), home.join("src-link")).unwrap();
    let n = reachable(&set, &home.join("src-link"), w);
    assert!(n.contains("already inside"), "{n}");
  }
  // The same folder again: nothing to add; asked read-only, it stays
  // writable.
  let n = reachable(&set, &api, w);
  assert!(n.contains("already a folder of this session"), "{n}");
  assert!(reachable(&set, &api, r).contains("stays writable"));
  // In a read-only folder: reading is there already; writing is not,
  // and the hint says how to make the whole folder writable.
  let (set, _) = added(&set, &home.join("notes"), r);
  std::fs::create_dir_all(home.join("notes/todo")).unwrap();
  let n = reachable(&set, &home.join("notes/todo"), r);
  assert!(n.contains("can only read"), "{n}");
  let refused = |via: Via| {
    set
      .adding(&home.join("notes/todo"), w, None, via)
      .unwrap_err()
      .to_string()
  };
  let e = refused(Via::Chat);
  assert!(e.contains("cannot be made writable on its own"), "{e}");
  let notes = crate::config::tilde(&home.join("notes"));
  assert!(e.contains(&format!("/add-dir {notes}")), "{e}");
  let e = refused(Via::CommandLine);
  assert!(e.contains(&format!("--add-dir {notes}")), "{e}");
  let e = refused(Via::Project("stack"));
  assert!(
    e.contains(&format!("chook project add stack {notes}")),
    "{e}"
  );
  // Which works: the same folder asked writable becomes writable.
  let (up, said) = added(&set, &home.join("notes"), w);
  assert_eq!(up.summary(), "api (rw) · notes (rw)");
  assert!(said[0].contains("can now change files in it"), "{said:?}");
}

#[test]
fn a_folder_that_holds_folders_of_the_session_takes_their_place() {
  let d = dirs();
  let home = d.base.join("home");
  let dev = home.join("dev");
  let api = dev.join("api");
  let (w, r) = (FolderAccess::Write, FolderAccess::Read);
  let project = Folders {
    project: Some("p".into()),
    list: vec![
      folder("api", &api, w),
      folder("notes", &home.join("notes"), r),
      folder("web", &dev.join("web"), r),
    ],
  };
  let (next, said) = added(&project, &dev, w);
  // In the place of the first, with the stronger access.
  assert_eq!(next.summary(), "dev (rw) · notes (ro)");
  assert_eq!(next.list[0].path, dev);
  assert_eq!(said.len(), 2, "{said:?}");
  let at = Path::new("dev").join("api");
  assert!(said[0].contains("`api`"), "{said:?}");
  assert!(said[0].contains(&at.display().to_string()), "{said:?}");
  assert!(said[1].contains("`web`"), "{said:?}");
  assert!(said[1].contains("was read-only"), "{said:?}");
  // Read-only, it would take away changing files in `api`: refused,
  // with how to add it writable.
  let e = project
    .adding(&dev, r, None, Via::Chat)
    .unwrap_err()
    .to_string();
  assert!(e.contains("take that away"), "{e}");
  assert!(
    e.contains(&format!("/add-dir {}", crate::config::tilde(&dev))),
    "{e}"
  );
  // Read-only around read-only folders is fine.
  let (ro, _) = added(&Folders::single(&api), &home.join("notes"), r);
  std::fs::create_dir_all(home.join("notes/todo")).unwrap();
  let inner = Folders {
    project: None,
    list: vec![
      folder("api", &api, w),
      folder("todo", &home.join("notes/todo"), r),
    ],
  };
  let (next, said) = added(&inner, &home.join("notes"), r);
  assert_eq!(next.summary(), ro.summary());
  assert_eq!(said.len(), 1, "{said:?}");
  // The folder chook was started in stays the main folder: a folder
  // around it is refused, with how to start there instead.
  let e = Folders::single(&api)
    .adding(&dev, w, None, Via::Chat)
    .unwrap_err()
    .to_string();
  assert!(e.contains("the folder chook was started in"), "{e}");
  assert!(e.contains("--root"), "{e}");
}

#[test]
fn a_project_made_of_nested_folders_keeps_the_outer_ones() {
  let d = dirs();
  let home = d.base.join("home");
  let dev = home.join("dev");
  let (p, said) = create(
    &d.projects,
    "nest",
    &[
      (dev.join("api"), FolderAccess::Write),
      (dev.join("api/src"), FolderAccess::Write),
      (dev.clone(), FolderAccess::Write),
    ],
    &d.guard,
  )
  .unwrap();
  assert_eq!(p.folders.summary(), "dev (rw)");
  assert_eq!(said.len(), 2, "{said:?}");
  assert!(said[0].contains("already inside"), "{said:?}");
  assert!(said[1].contains("takes its place"), "{said:?}");
  // The merge order loses the folders another one took the place of.
  create(
    &d.projects,
    "order",
    &[
      (dev.join("api"), FolderAccess::Write),
      (home.join("notes"), FolderAccess::Read),
    ],
    &d.guard,
  )
  .unwrap();
  let file = d.projects.join("order.toml");
  let text = std::fs::read_to_string(&file).unwrap();
  std::fs::write(&file, format!("{text}order = [\"notes\", \"api\"]\n"))
    .unwrap();
  let (p, said) = add(
    &d.projects,
    "order",
    &dev,
    FolderAccess::Write,
    None,
    &d.guard,
  )
  .unwrap();
  assert_eq!(p.folders.summary(), "dev (rw) · notes (ro)");
  assert_eq!(p.order, ["notes"]);
  assert!(said[0].contains("takes its place"), "{said:?}");
}

#[test]
fn projects_are_created_extended_and_shrunk() {
  let d = dirs();
  let home = d.base.join("home");
  let (p, notes) = create(
    &d.projects,
    "stack",
    &[
      (home.join("dev/api"), FolderAccess::Write),
      (home.join("dev/web"), FolderAccess::Write),
    ],
    &d.guard,
  )
  .unwrap();
  assert_eq!(p.folders.names(), ["api", "web"]);
  assert!(notes.is_empty(), "{notes:?}");
  assert!(
    create(
      &d.projects,
      "stack",
      &[(home.join("notes"), FolderAccess::Write)],
      &d.guard
    )
    .unwrap_err()
    .to_string()
    .contains("already")
  );
  assert!(create(&d.projects, "../x", &[], &d.guard).is_err());
  // A comment and a setting of the user's stay when folders change.
  let file = d.projects.join("stack.toml");
  let text = std::fs::read_to_string(&file).unwrap();
  std::fs::write(&file, format!("{text}# mine\nmode = \"ask\"\n")).unwrap();
  let (p, _) = add(
    &d.projects,
    "stack",
    &home.join("notes"),
    FolderAccess::Read,
    None,
    &d.guard,
  )
  .unwrap();
  assert_eq!(p.folders.summary(), "api (rw) · web (rw) · notes (ro)");
  assert_eq!(p.mode, Some(Mode::Ask));
  assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));
  let e = add(
    &d.projects,
    "stack",
    &home,
    FolderAccess::Write,
    Some("h"),
    &d.guard,
  )
  .unwrap_err()
  .to_string();
  assert!(e.contains("home folder"), "{e}");
  // A folder inside one of the project's: there already, the file stays.
  let before = std::fs::read_to_string(&file).unwrap();
  let (p, notes) = add(
    &d.projects,
    "stack",
    &home.join("dev/api/src"),
    FolderAccess::Write,
    Some("src"),
    &d.guard,
  )
  .unwrap();
  assert_eq!(p.folders.names(), ["api", "web", "notes"]);
  assert!(notes[0].contains("already inside"), "{notes:?}");
  assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
  // Part of the read-only `notes` cannot be writable on its own; the
  // hint says how to make all of it writable, which works.
  std::fs::create_dir_all(home.join("notes/todo")).unwrap();
  let e = add(
    &d.projects,
    "stack",
    &home.join("notes/todo"),
    FolderAccess::Write,
    None,
    &d.guard,
  )
  .unwrap_err()
  .to_string();
  assert!(e.contains("chook project add stack"), "{e}");
  let (p, notes) = add(
    &d.projects,
    "stack",
    &home.join("notes"),
    FolderAccess::Write,
    None,
    &d.guard,
  )
  .unwrap();
  assert_eq!(p.folders.summary(), "api (rw) · web (rw) · notes (rw)");
  assert!(notes[0].contains("can now change"), "{notes:?}");
  let p = remove(&d.projects, "stack", "web").unwrap();
  assert_eq!(p.folders.names(), ["api", "notes"]);
  let p = remove(&d.projects, "stack", &home.join("notes").to_string_lossy())
    .unwrap();
  assert_eq!(p.folders.names(), ["api"]);
  assert!(remove(&d.projects, "stack", "api").is_err());
  assert_eq!(list(&d.projects).unwrap().len(), 1);
  let e = load(&d.projects, "nope").unwrap_err().to_string();
  assert!(e.contains("the projects: stack"), "{e}");
}

#[test]
fn a_restart_carries_folders_and_conversation() {
  let d = dirs();
  let api = d.base.join("home/dev/api");
  let r = Restart {
    resume: Some("2026-01-01-abc".into()),
    folders: Some(
      added(
        &Folders::single(&api),
        &d.base.join("home/notes"),
        FolderAccess::Read,
      )
      .0,
    ),
    mode: Some("yolo".into()),
    run: Some(crate::run::SessionRun {
      network: Some(crate::run::Network::None),
      network_commands: Some(vec!["npm ci".into()]),
      protect_git: Some(false),
    }),
    provider: Some("work".into()),
    model: Some("gemini".into()),
    notices: vec!["`docs` is inside ~/dev".into()],
  };
  let back = Restart::from_env(&r.to_env()).unwrap();
  assert_eq!(back, r);
  let checked = back.checked(&d.guard).unwrap().unwrap();
  assert_eq!(checked.names(), ["api", "notes"]);
  let plain = Restart::from_env("{\"resume\": \"x\"}").unwrap();
  assert_eq!(plain.checked(&d.guard).unwrap(), None);
  assert!(Restart::from_env("{").is_err());
}

#[test]
fn a_named_project_keys_the_memory() {
  let d = dirs();
  let api = d.base.join("home/dev/api");
  assert_eq!(memory_key(&api), None);
  register_named(&api, "stack");
  assert_eq!(memory_key(&api).as_deref(), Some("project:stack"));
  assert_eq!(named_project(&d.base.join("home/dev/web")), None);
  // The memory keys the project's region by it, and names it so.
  use crate::memory::project::{project_key, project_name};
  use crate::memory::types::ProjectRef;
  assert_eq!(project_key(&ProjectRef::at(&api)), "project:stack");
  assert_eq!(project_name(&ProjectRef::at(&api)), "stack");
  let web = ProjectRef::at(&d.base.join("home/dev/web"));
  assert!(project_key(&web).starts_with("path:"));
}
