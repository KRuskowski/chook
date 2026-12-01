//! `chook version` (and `chook --version --verbose`): the version, the
//! commit it was built from, the protocol, how chook was installed, what
//! it knows about newer releases and where it keeps its files. The
//! terminal's `/version` prints the same; `--json` is for the desktop
//! app's About; `--check` asks GitHub for the newest release first.

use std::ffi::OsString;
use std::process::ExitCode;

use chook_core::config;
use chook_core::updates::{self, Install};
use chook_protocol::{BuildInfo, PROTOCOL_VERSION, VersionReport};

/// The command word.
pub const ARG: &str = "version";

/// What `chook --version` prints after the name: `0.2.2 (abc1234)`, or
/// the version alone when the commit is unknown (see build.rs).
pub const VERSION_TEXT: &str = env!("CHOOK_VERSION_TEXT");

/// How this program was built.
pub fn build() -> BuildInfo {
  BuildInfo {
    commit: option_env!("CHOOK_BUILD_COMMIT").map(str::to_string),
    date: option_env!("CHOOK_BUILD_DATE").map(str::to_string),
    target: env!("CHOOK_BUILD_TARGET").to_string(),
  }
}

/// `chook version [--json] [--check]`, or `chook --version --verbose`
/// (`-V`, `-v` in either order); not a question that starts with the
/// word.
pub fn wanted(args: &[OsString]) -> bool {
  let rest: Vec<String> = args
    .iter()
    .skip(1)
    .map(|a| a.to_string_lossy().into_owned())
    .collect();
  if rest.first().is_some_and(|a| a == ARG) {
    return rest[1..].iter().all(|a| a.starts_with('-'));
  }
  let flag = |names: &[&str]| rest.iter().any(|a| names.contains(&&**a));
  rest.len() == 2 && flag(&["--version", "-V"]) && flag(&["--verbose", "-v"])
}

pub fn main(args: Vec<OsString>) -> ExitCode {
  let mut json = false;
  let mut check = false;
  for a in &args {
    match a.to_string_lossy().as_ref() {
      "--json" => json = true,
      "--check" => check = true,
      "--version" | "-V" | "--verbose" | "-v" | ARG => {}
      "--help" | "-h" => {
        println!(
          "Prints chook's version, the commit it was built from, how it \
           was installed, what it knows about newer releases and where \
           it keeps its files.\n\n\
           Usage: chook version [--check] [--json]\n\n\
           Options:\n  \
           --check  ask for the newest release now\n  \
           --json   print it as JSON (docs/protocol/version-report.json)"
        );
        return ExitCode::SUCCESS;
      }
      other => {
        eprintln!("error: unknown option {other} (see chook version --help)");
        return ExitCode::from(2);
      }
    }
  }
  let r = report(check);
  if json {
    println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
  } else {
    print!("{}", text(&r));
  }
  ExitCode::SUCCESS
}

/// How chook was installed and `[updates] check`, found once: a
/// session finds them before it locks itself in, which can hide the
/// files that tell.
struct Found {
  install: Install,
  setting: Option<bool>,
}

static FOUND: std::sync::OnceLock<Found> = std::sync::OnceLock::new();

fn found() -> &'static Found {
  FOUND.get_or_init(|| Found {
    install: Install::detect(),
    setting: config::load_file_config()
      .ok()
      .and_then(|f| crate::update_setting(&f)),
  })
}

/// Finds now what `/version` needs later (see [`Found`]).
pub fn prepare() {
  found();
}

/// The report; with `check` GitHub is asked first. From a chat (in a
/// runtime) use [`report_async`].
pub fn report(check: bool) -> VersionReport {
  match crate::runtime() {
    Ok(rt) => rt.block_on(report_async(check)),
    Err(e) => {
      let mut r = assemble(chook_protocol::UpdateReport::default());
      r.update.error = Some(format!("{e:#}"));
      r
    }
  }
}

/// [`report`] inside a runtime.
pub async fn report_async(check: bool) -> VersionReport {
  let f = found();
  let data = config::data_dir();
  let update =
    updates::report(data.as_deref(), f.setting, &f.install, check).await;
  assemble(update)
}

fn assemble(update: chook_protocol::UpdateReport) -> VersionReport {
  VersionReport {
    version: updates::current_version().to_string(),
    build: build(),
    protocol_version: PROTOCOL_VERSION,
    install: found().install.info(),
    update,
    data_dir: config::data_dir().map(|d| d.to_string_lossy().into_owned()),
    config_file: config::config_path()
      .map(|p| p.to_string_lossy().into_owned()),
  }
}

/// `2026-12-01 09:30` in local time, from RFC 3339.
fn local_time(at: &str) -> Option<String> {
  let t = chrono::DateTime::parse_from_rfc3339(at).ok()?;
  Some(
    t.with_timezone(&chrono::Local)
      .format("%Y-%m-%d %H:%M")
      .to_string(),
  )
}

/// The first line: `chook 0.2.2 (abc1234, 2026-11-30)`.
pub fn headline(r: &VersionReport) -> String {
  let mut extra = Vec::new();
  if let Some(c) = &r.build.commit {
    extra.push(c.clone());
  }
  if let Some(d) = &r.build.date {
    extra.push(d.clone());
  }
  if extra.is_empty() {
    format!("chook {}", r.version)
  } else {
    format!("chook {} ({})", r.version, extra.join(", "))
  }
}

/// What the update cache says, in a line or two.
pub fn update_text(r: &VersionReport) -> Vec<String> {
  let u = &r.update;
  let mut lines = Vec::new();
  match (&u.latest, &u.url) {
    (Some(v), Some(url)) => {
      lines.push(format!("chook {v} is out: {url}"));
      if let Some(n) = &u.note {
        lines.push(n.clone());
      }
    }
    _ => match u.checked_at.as_deref().and_then(local_time) {
      Some(at) => lines.push(format!("up to date (last looked {at})")),
      None => lines.push("not looked yet".into()),
    },
  }
  if let Some(e) = &u.error {
    lines.push(format!("looking now failed: {e}"));
  }
  match &u.off_because {
    Some(why) => lines.push(format!("the daily look is off: {why}")),
    None => lines.push("chook looks once a day".into()),
  }
  lines
}

/// The report as `chook version` prints it.
pub fn text(r: &VersionReport) -> String {
  let mut rows: Vec<(&str, Vec<String>)> = Vec::new();
  if r.build.commit.is_none() {
    rows.push(("commit", vec!["unknown (not built from git)".into()]));
  }
  rows.push(("built for", vec![r.build.target.clone()]));
  rows.push(("protocol", vec![format!("version {}", r.protocol_version)]));
  rows.push(("installed as", vec![r.install.label.clone()]));
  rows.push(("updates", update_text(r)));
  if let Some(f) = &r.config_file {
    rows.push(("config file", vec![f.clone()]));
  }
  if let Some(d) = &r.data_dir {
    rows.push(("data folder", vec![d.clone()]));
  }
  let mut out = headline(r);
  out.push('\n');
  for (label, lines) in rows {
    for (i, line) in lines.iter().enumerate() {
      let label = if i == 0 { label } else { "" };
      out.push_str(&format!("  {label:<13}{line}\n"));
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
  }

  #[test]
  fn the_command_and_the_verbose_flag_are_wanted() {
    assert!(wanted(&os(&["chook", "version"])));
    assert!(wanted(&os(&["chook", "version", "--json", "--check"])));
    assert!(wanted(&os(&["chook", "--version", "--verbose"])));
    assert!(wanted(&os(&["chook", "-v", "-V"])));
    assert!(!wanted(&os(&["chook", "--version"])));
    assert!(!wanted(&os(&["chook", "version", "of", "rust?"])));
    assert!(!wanted(&os(&["chook", "--verbose"])));
  }

  fn sample() -> VersionReport {
    VersionReport {
      version: "0.2.2".into(),
      build: BuildInfo {
        commit: Some("abc1234".into()),
        date: Some("2026-11-30".into()),
        target: "x86_64-unknown-linux-gnu".into(),
      },
      protocol_version: 1,
      install: Install::Other.info(),
      update: chook_protocol::UpdateReport {
        check: true,
        latest: Some("0.2.3".into()),
        url: Some("https://example.invalid/v0.2.3".into()),
        note: Some("Download it from the release page.".into()),
        ..Default::default()
      },
      data_dir: Some("/data/chook".into()),
      config_file: Some("/config/chook/config.toml".into()),
    }
  }

  #[test]
  fn the_text_names_everything_one_line_each() {
    let t = text(&sample());
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "chook 0.2.2 (abc1234, 2026-11-30)");
    assert!(t.contains("  built for    x86_64-unknown-linux-gnu\n"));
    assert!(t.contains("  protocol     version 1\n"));
    assert!(t.contains("  installed as an archive or a build of your own\n"));
    assert!(t.contains(
      "  updates      chook 0.2.3 is out: https://example.invalid/v0.2.3\n"
    ));
    assert!(t.contains("               Download it from the release page.\n"));
    assert!(t.contains("               chook looks once a day\n"));
    assert!(t.contains("  data folder  /data/chook\n"));
    assert!(!t.contains("commit"));
  }

  #[test]
  fn an_unknown_commit_is_said() {
    let mut r = sample();
    r.build.commit = None;
    r.build.date = None;
    r.update.latest = None;
    r.update.off_because = Some("running in CI".into());
    let t = text(&r);
    assert!(t.starts_with("chook 0.2.2\n  commit       unknown"), "{t}");
    assert!(t.contains("not looked yet"));
    assert!(t.contains("the daily look is off: running in CI"));
  }

  #[test]
  fn the_version_text_carries_the_commit_when_it_is_known() {
    let want = match option_env!("CHOOK_BUILD_COMMIT") {
      Some(c) => format!("{} ({c})", env!("CARGO_PKG_VERSION")),
      None => env!("CARGO_PKG_VERSION").to_string(),
    };
    assert_eq!(VERSION_TEXT, want);
  }
}
