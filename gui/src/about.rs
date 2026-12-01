//! What the app tells about itself and the chook it talks to: its own
//! version and build (embedded by build.rs), chook's (from `initialize`
//! and `chook version --json`), whether the two match, how chook was
//! installed and what it knows about newer releases. Shown in Settings ›
//! About, the app's menu and the start screen's footer.

use chook_protocol::VersionReport;

/// The project's home.
pub const REPO_URL: &str = "https://github.com/KRuskowski/chook";

/// How this app was built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiBuild {
  pub version: String,
  /// The commit's short hash; none for a build outside a git checkout.
  pub commit: Option<String>,
  /// The commit's date.
  pub date: Option<String>,
  /// The platform (`x86_64-unknown-linux-gnu`).
  pub target: String,
  /// The version of gloomy, the toolkit the app draws with.
  pub gloomy: Option<String>,
}

impl GuiBuild {
  /// This program's.
  pub fn current() -> GuiBuild {
    GuiBuild {
      version: env!("CARGO_PKG_VERSION").into(),
      commit: option_env!("CHOOK_BUILD_COMMIT").map(str::to_string),
      date: option_env!("CHOOK_BUILD_DATE").map(str::to_string),
      target: env!("CHOOK_BUILD_TARGET").into(),
      gloomy: option_env!("CHOOK_GLOOMY_VERSION").map(str::to_string),
    }
  }
}

/// `abc1234, 2026-11-30`: the commit and its date, as far as known.
pub fn build_words(commit: Option<&str>, date: Option<&str>) -> Option<String> {
  let parts: Vec<&str> = [commit, date].into_iter().flatten().collect();
  (!parts.is_empty()).then(|| parts.join(", "))
}

/// The About section's state: chook's report and the questions on
/// their way.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AboutState {
  /// What `chook version --json` said last.
  pub report: Option<VersionReport>,
  /// `chook version --json` is on its way.
  pub loading: bool,
  /// `chook version --json --check` (asking GitHub) is on its way.
  pub checking: bool,
  /// A look for updates finished since the section opened.
  pub checked: bool,
  /// Why chook could not be asked.
  pub error: Option<String>,
}

/// Whether the app and chook come from different releases.
pub fn mismatch(gui: &str, engine: &str) -> bool {
  gui.trim() != engine.trim()
}

/// The warning when they do.
pub fn mismatch_text(gui: &str, engine: &str) -> String {
  format!(
    "This app is version {gui}, but the chook it talks to is {engine}. \
     Both come from the same release and are meant to match: install \
     them together from one release (an update of chook brings the app \
     along)."
  )
}

/// How chook was installed, in words for the About section, by the
/// report's `install.kind`.
pub fn install_words(kind: &str, label: &str) -> String {
  match kind {
    "appimage" => "AppImage".into(),
    "deb" => "Debian package".into(),
    "msi-user" => "Windows installer (MSI), for you".into(),
    "msi-machine" => "Windows installer (MSI), for all users".into(),
    "zip" => "Windows zip".into(),
    "other" => "From source or an archive (no automatic updates)".into(),
    _ => label.to_string(),
  }
}

/// The release page of `version`.
pub fn release_url(version: &str) -> String {
  format!("{REPO_URL}/releases/tag/v{version}")
}

/// What changed, as of `version`.
pub fn changelog_url(version: &str) -> String {
  format!("{REPO_URL}/blob/v{version}/CHANGELOG.md")
}

/// The documentation of `version`.
pub fn docs_url(version: &str) -> String {
  format!("{REPO_URL}/tree/v{version}/docs")
}

/// The address behind an About link (`about-link:<name>`) for an app of
/// `version`; none for a name that is not one.
pub fn link(name: &str, version: &str) -> Option<String> {
  Some(match name {
    "github" => REPO_URL.to_string(),
    "changelog" => changelog_url(version),
    "docs" => docs_url(version),
    "license" => format!("{REPO_URL}/blob/v{version}/LICENSE"),
    _ => return None,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_build_is_the_one_build_rs_found() {
    let b = GuiBuild::current();
    assert_eq!(b.version, env!("CARGO_PKG_VERSION"));
    assert!(!b.target.is_empty());
    assert_eq!(b.commit.as_deref(), option_env!("CHOOK_BUILD_COMMIT"));
    // gloomy's version comes from Cargo.lock, which this crate has.
    assert!(b.gloomy.as_deref().is_some_and(|v| v.starts_with("0.")));
  }

  #[test]
  fn build_words_leave_out_what_is_unknown() {
    assert_eq!(
      build_words(Some("abc1234"), Some("2026-11-30")).as_deref(),
      Some("abc1234, 2026-11-30")
    );
    assert_eq!(
      build_words(Some("abc1234"), None).as_deref(),
      Some("abc1234")
    );
    assert_eq!(build_words(None, None), None);
  }

  #[test]
  fn versions_that_differ_are_a_mismatch() {
    assert!(!mismatch("0.2.2", "0.2.2"));
    assert!(mismatch("0.2.2", "0.2.1"));
    let t = mismatch_text("0.2.2", "0.2.1");
    assert!(t.contains("0.2.2") && t.contains("0.2.1"), "{t}");
  }

  #[test]
  fn links_point_at_this_version() {
    assert_eq!(
      link("changelog", "0.2.2").as_deref(),
      Some("https://github.com/KRuskowski/chook/blob/v0.2.2/CHANGELOG.md")
    );
    assert_eq!(link("github", "0.2.2").as_deref(), Some(REPO_URL));
    assert!(
      link("docs", "0.2.2")
        .unwrap()
        .ends_with("/tree/v0.2.2/docs")
    );
    assert_eq!(link("elsewhere", "0.2.2"), None);
  }

  #[test]
  fn every_install_kind_has_words() {
    for kind in ["appimage", "deb", "msi-user", "msi-machine", "zip"] {
      assert!(!install_words(kind, "x").is_empty());
    }
    assert_eq!(install_words("new-kind", "the new kind"), "the new kind");
  }
}
