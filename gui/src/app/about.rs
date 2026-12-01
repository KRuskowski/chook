//! Settings › About: asks `chook version --json` (through the glue)
//! when the section opens and, with "Check for updates", `chook version
//! --json --check`, which asks GitHub right away through chook's own
//! update check; the links; the details copied for a bug report.

use super::*;
use crate::about;
use chook_protocol::{BuildInfo, VersionReport};

impl App {
  /// Asks chook for its version report; with `check` it asks GitHub for
  /// the newest release first. Once at a time.
  pub fn load_version(&mut self, check: bool) {
    let a = &mut self.about;
    if a.checking || (a.loading && !check) {
      return;
    }
    if check {
      a.checking = true;
    } else {
      a.loading = true;
    }
    self.glue.push(GlueRequest::Version(check));
  }

  /// `chook version --json [--check]` answered.
  pub fn version_done(&mut self, check: bool, result: Result<String, String>) {
    let a = &mut self.about;
    if check {
      a.checking = false;
    } else {
      a.loading = false;
    }
    match result.and_then(|json| {
      serde_json::from_str::<VersionReport>(&json).map_err(|_| {
        "this chook does not report its version yet (it is older than the \
         app)"
          .to_string()
      })
    }) {
      Ok(r) => {
        a.checked |= check && r.update.error.is_none();
        a.report = Some(r);
        a.error = None;
      }
      Err(e) => a.error = Some(e),
    }
  }

  /// The version of the chook this window talks to, and its build: the
  /// session's (its `initialize` answer), else what `chook version`
  /// reported; none before either is known.
  pub fn engine_version(&self) -> Option<(String, Option<BuildInfo>)> {
    let session = self
      .model
      .server
      .as_ref()
      .filter(|_| self.screen == Screen::Session);
    if let Some(s) = session {
      return Some((s.version.clone(), s.build.clone()));
    }
    let r = self.about.report.as_ref()?;
    Some((r.version.clone(), Some(r.build.clone())))
  }

  /// The warning when the app and chook come from different releases.
  pub fn version_mismatch(&self) -> Option<String> {
    let (engine, _) = self.engine_version()?;
    let gui = &self.gui_build.version;
    about::mismatch(gui, &engine).then(|| about::mismatch_text(gui, &engine))
  }

  /// The newer release known, from the report or the session's notice:
  /// version, release page, what happens next.
  pub fn update_known(&self) -> Option<(String, String, Option<String>)> {
    if let Some(r) = &self.about.report
      && let (Some(v), Some(url)) = (&r.update.latest, &r.update.url)
    {
      return Some((v.clone(), url.clone(), r.update.note.clone()));
    }
    self.model.server.as_ref().and_then(|s| s.update.clone())
  }

  /// Everything the section shows, as text for a bug report.
  pub fn about_text(&self) -> String {
    let g = &self.gui_build;
    let mut out = format!("chook-gui {}", g.version);
    if let Some(w) = about::build_words(g.commit.as_deref(), g.date.as_deref())
    {
      out.push_str(&format!(" ({w})"));
    }
    out.push('\n');
    match self.engine_version() {
      Some((v, build)) => {
        out.push_str(&format!("chook {v}"));
        let words = build.as_ref().and_then(|b| {
          about::build_words(b.commit.as_deref(), b.date.as_deref())
        });
        if let Some(w) = words {
          out.push_str(&format!(" ({w})"));
        }
        out.push('\n');
      }
      None => out.push_str("chook: not known yet\n"),
    }
    out.push_str(&format!("protocol {}\n", chook_protocol::PROTOCOL_VERSION));
    if let Some(v) = &g.gloomy {
      out.push_str(&format!("gloomy {v}\n"));
    }
    out.push_str(&format!("built for {}\n", g.target));
    if let Some(r) = &self.about.report {
      out.push_str(&format!(
        "installed as {}\n",
        about::install_words(&r.install.kind, &r.install.label)
      ));
    }
    if let Some((v, _, _)) = self.update_known() {
      out.push_str(&format!("chook {v} is out\n"));
    }
    out
  }

  /// A click in the section; false when `verb` is not its.
  pub(super) fn about_click(&mut self, verb: &str, arg: &str) -> bool {
    match verb {
      "about-check" => self.load_version(true),
      "about-retry" => self.load_version(false),
      "about-link" => {
        if let Some(url) = about::link(arg, &self.gui_build.version) {
          self.glue.push(GlueRequest::OpenUrl(url));
        }
      }
      "about-release" => {
        if let Some((_, url, _)) = self.update_known()
          && url.starts_with("https://")
        {
          self.glue.push(GlueRequest::OpenUrl(url));
        }
      }
      _ => return false,
    }
    true
  }

  /// "Copy details": the text of [`App::about_text`] on the clipboard.
  pub(super) fn copy_about(&mut self, clip: &mut dyn Clipboard) {
    clip.set_text(&self.about_text());
    self.toasts.push(
      format!("{}  Version details copied", ui_icon::Check),
      ToastKind::Success,
      3.0,
    );
  }
}
