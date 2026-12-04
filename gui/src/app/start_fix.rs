//! "chook did not start" with a cause the app can fix right there: the
//! screen recognizes what chook said last and offers the fix inline.
//!
//! - The provider has no default model (chook 0.2.7 and earlier ended
//!   with `provider `NAME` has no default model; pass -m`, which nobody
//!   can do from the app): its models to pick from (`chook config models
//!   NAME --json`), and "Use and remember", which writes
//!   `providers.NAME.model` and starts chook again; or another provider.
//! - The default provider is unknown or cannot be used (no address, no
//!   key): another provider that is ready becomes the default.
//! - No provider was chosen ("no provider is set up": no default, and
//!   none that chook could see a key for): one that is ready becomes the
//!   default.
//!
//! "Open Settings" is always there, and Try again stays.

use super::*;
use crate::app::provider_list::can_be_default;
use crate::app::providers::ModelsState;
use crate::app::settings::ConfigJob;

/// The `field` of the config change the fix writes, to know its answer.
pub const FIX_FIELD: &str = "start-fix";

/// The text field of the model to use.
pub const FIX_MODEL_ID: &str = "start-fix-model";

/// What chook's last words say can be fixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartProblem {
  /// The provider has no default model.
  NoModel(String),
  /// The default provider (when named) is unknown, or has no address or
  /// no key.
  Provider(Option<String>),
  /// chook chose no provider at all.
  NoProvider,
}

/// Where the start-failed screen's fix is.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct StartFix {
  /// The model typed or picked for the provider without one.
  pub model: String,
  /// The other providers are shown (for a provider without a model).
  pub others: bool,
  /// The fix is being written; chook starts again once it is.
  pub busy: bool,
  pub error: Option<String>,
}

/// The name between the first pair of backticks after `prefix` in
/// `line`.
fn named(line: &str, prefix: &str) -> Option<String> {
  let rest = &line[line.find(prefix)? + prefix.len()..];
  let rest = rest.strip_prefix('`')?;
  let end = rest.find('`')?;
  Some(rest[..end].to_string())
}

/// What `why` (how chook ended) and `log` (its last lines, oldest
/// first) say can be fixed; the newest line that says anything wins.
pub fn diagnose<'a>(
  why: &'a str,
  log: impl DoubleEndedIterator<Item = &'a String>,
) -> Option<StartProblem> {
  let lines = std::iter::once(why).chain(log.rev().map(String::as_str));
  for line in lines {
    if line.contains("has no default model")
      && let Some(name) = named(line, "provider ")
    {
      return Some(StartProblem::NoModel(name));
    }
    for prefix in ["unknown provider ", "no key for provider "] {
      if let Some(name) = named(line, prefix) {
        return Some(StartProblem::Provider(Some(name)));
      }
    }
    if line.contains("has no url in the config file")
      || line.contains("needs a key")
    {
      return Some(StartProblem::Provider(named(line, "provider ")));
    }
    if line.contains("no provider is set up") {
      return Some(StartProblem::NoProvider);
    }
  }
  None
}

impl App {
  /// What the start-failed screen of this session can fix, if anything.
  pub fn start_problem(&self) -> Option<StartProblem> {
    let why = match &self.model.phase {
      crate::model::Phase::Failed(w) | crate::model::Phase::Exited(w) => w,
      _ => return None,
    };
    diagnose(why, self.model.log.iter())
  }

  /// The models of the provider without one are asked for, and the
  /// providers read, while the screen shows a fix.
  pub(super) fn sync_start_fix(&mut self) {
    let Some(problem) = self.start_problem() else {
      return;
    };
    if self.config.report.is_none()
      && !self.config.loading
      && self.config.error.is_none()
    {
      self.load_config();
    }
    if let StartProblem::NoModel(name) = problem
      && !self.provider_models.contains_key(&name)
    {
      self
        .provider_models
        .insert(name.clone(), ModelsState::Loading);
      self.glue.push(GlueRequest::ProviderModels(name));
    }
  }

  /// The chat models of the provider without one, as far as known, the
  /// one chook recommends among them, and why there are none (still
  /// asking, or the list failed).
  pub fn fix_models(
    &self,
    provider: &str,
  ) -> (Vec<String>, Option<String>, Option<String>) {
    match self.provider_models.get(provider) {
      Some(ModelsState::Ready(list)) => {
        let models: Vec<String> = list
          .iter()
          .map(|m| m.id.clone())
          .filter(|m| !crate::model::embedding_model(m))
          .collect();
        let recommended =
          list.iter().find(|m| m.recommended).map(|m| m.id.clone());
        let why = models
          .is_empty()
          .then(|| format!("{provider} lists no models to chat with"));
        (models, recommended, why)
      }
      Some(ModelsState::Failed(why)) => (Vec::new(), None, Some(why.clone())),
      _ => (Vec::new(), None, None),
    }
  }

  /// The providers that could start a session instead of `not`: a key
  /// (or none needed) and a model.
  pub fn fix_providers(&self, not: Option<&str>) -> Vec<String> {
    let Some(r) = &self.config.report else {
      return Vec::new();
    };
    providers::offered(r)
      .into_iter()
      .filter(|p| Some(p.name.as_str()) != not && can_be_default(p))
      .map(|p| p.name.clone())
      .collect()
  }

  /// The clicks of the fix; false when `verb` is not theirs.
  pub(super) fn start_fix_click(&mut self, verb: &str, arg: &str) -> bool {
    match verb {
      "fix-model" => {
        self.start_fix.model = arg.to_string();
        self.start_fix.error = None;
      }
      "fix-use" => self.use_fix_model(),
      "fix-others" => self.start_fix.others = !self.start_fix.others,
      "fix-provider" => {
        if self.start_fix.busy
          || !self.fix_providers(None).iter().any(|p| p == arg)
        {
          return true;
        }
        self.write_fix(vec![("default".into(), Some(arg.to_string()))]);
      }
      "fix-settings" => {
        let edit = match self.start_problem() {
          Some(StartProblem::NoModel(p)) => Some(p),
          _ => None,
        };
        self.open_settings(Section::Providers);
        if let Some(p) = edit {
          self.settings_click("cfg-edit", &p);
        }
      }
      _ => return false,
    }
    true
  }

  /// "Use and remember": the model typed or picked becomes the
  /// provider's, and chook starts again.
  fn use_fix_model(&mut self) {
    let Some(StartProblem::NoModel(provider)) = self.start_problem() else {
      return;
    };
    if self.start_fix.busy {
      return;
    }
    let model = self.start_fix.model.trim().to_string();
    if model.is_empty() || model.chars().any(char::is_whitespace) {
      self.start_fix.error =
        Some("choose a model above, or type its name (no spaces)".into());
      return;
    }
    let key = format!("providers.{provider}.model");
    self.write_fix(vec![(key, Some(model))]);
  }

  fn write_fix(&mut self, changes: Vec<(String, Option<String>)>) {
    self.start_fix.busy = true;
    self.start_fix.error = None;
    self.glue.push(GlueRequest::Config(ConfigJob::Set {
      changes,
      field: FIX_FIELD.into(),
    }));
  }

  /// What came of writing the fix: chook starts again, or the screen
  /// says why not.
  pub(super) fn start_fix_done(&mut self, result: Result<String, String>) {
    self.start_fix.busy = false;
    match result {
      Ok(_) => {
        self.start_fix = StartFix::default();
        self.reopen();
      }
      Err(why) => self.start_fix.error = Some(why.trim().to_string()),
    }
    self.load_config();
  }

  /// The text field of the fix changed.
  pub(super) fn start_fix_text(&mut self, text: String, submitted: bool) {
    self.start_fix.model = text;
    self.start_fix.error = None;
    if submitted {
      self.use_fix_model();
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn log(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn what_chook_said_is_recognized() {
    let said = log(&[
      "something earlier",
      "error: provider `test` has no default model; pass -m (see `chook \
       -l`)",
    ]);
    assert_eq!(
      diagnose("chook serve ended: exit code: 1", said.iter()),
      Some(StartProblem::NoModel("test".into()))
    );
    let unknown = log(&[
      "error: line 1: default names unknown provider `tset`; did you mean \
       `test`?",
    ]);
    assert_eq!(
      diagnose("exit status 1", unknown.iter()),
      Some(StartProblem::Provider(Some("tset".into())))
    );
    let flag =
      log(&["error: unknown provider `x` (from the config file's default)"]);
    assert_eq!(
      diagnose("", flag.iter()),
      Some(StartProblem::Provider(Some("x".into())))
    );
    let url = log(&["error: provider `y` has no url in the config file"]);
    assert_eq!(
      diagnose("", url.iter()),
      Some(StartProblem::Provider(Some("y".into())))
    );
    let key = log(&["error: no key for provider `z`: set $Z"]);
    assert_eq!(
      diagnose("", key.iter()),
      Some(StartProblem::Provider(Some("z".into())))
    );
    let needs = log(&[
      "error: provider `w` needs a key: run `chook --login w`, or set \
       key_env, key_file, key_cmd or key in its config section",
    ]);
    assert_eq!(
      diagnose("", needs.iter()),
      Some(StartProblem::Provider(Some("w".into())))
    );
    let none = log(&[
      "error: no provider is set up. The config file ~/x/config.toml has \
       providers, but none can be used here:",
      "  work: no key; `chook --login work` stores one",
    ]);
    assert_eq!(diagnose("", none.iter()), Some(StartProblem::NoProvider));
    assert_eq!(
      diagnose("exit status 1", log(&["error: disk full"]).iter()),
      None
    );
  }
}
