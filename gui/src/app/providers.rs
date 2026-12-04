//! The providers of the user's settings outside Settings: the groups of
//! the model picker, the provider a new session starts with (the start
//! screen), and running sessions told when the settings changed.
//!
//! The list comes from `chook config show --json` (the report Settings
//! reads too); another provider's models from `chook config models NAME
//! --json`, one job per provider on a thread of its own, so a provider
//! that is slow to wake (a gateway's cold start) holds up only its own
//! group. Their answers are kept for the whole app until the settings
//! change. The session's own provider's models come from its engine
//! (`model/list`) as before.

use super::*;
use crate::model::{GroupState, ProviderGroup};
use chook_protocol::{ConfigReport, ModelInfo, ProviderModels, ProviderReport};

/// Another provider's models, as far as known.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelsState {
  Loading,
  Ready(Vec<ModelInfo>),
  Failed(String),
}

/// Where a provider's key comes from, in words.
pub fn key_text(p: &ProviderReport) -> String {
  let k = &p.key;
  if !k.needed {
    return "no key needed".into();
  }
  if !k.available {
    return "no key yet".into();
  }
  match k.kind.as_str() {
    "env" => format!("key from {}", k.source),
    "keyring" => "key in your keyring".into(),
    "stored-file" => "key in a private file".into(),
    "file" => format!("key from {}", k.source),
    "command" => "key from a command".into(),
    "config" => "key in the config file".into(),
    _ => format!("key: {}", k.source),
  }
}

/// Whether `p` can answer: it has a key or needs none.
pub fn has_key(p: &ProviderReport) -> bool {
  p.key.available || !p.key.needed
}

/// The providers a session can be switched to or started with, in the
/// order of Settings: the default first, then those with a key, then
/// those of the config file. A built-in provider shows only when it has
/// a key (one in the config file shows also without, greyed); one that
/// needs no key only when the config file has it (a local server that
/// may not run).
pub fn offered(report: &ConfigReport) -> Vec<&ProviderReport> {
  let mut list: Vec<&ProviderReport> = report
    .providers
    .iter()
    .filter(|p| p.configured || p.default || (p.key.needed && p.key.available))
    .collect();
  list.sort_by_key(|p| (!p.default, !has_key(p), !p.configured, p.builtin));
  list
}

/// The fingerprint of what the providers are: when it changes, running
/// sessions read their provider again and the models are asked anew.
fn fingerprint(report: &ConfigReport) -> Vec<String> {
  report
    .providers
    .iter()
    .map(|p| {
      format!(
        "{}|{}|{:?}|{}|{}|{}|{}",
        p.name,
        p.url,
        p.model,
        p.default,
        p.key.available,
        p.key.kind,
        p.key.source
      )
    })
    .collect()
}

impl App {
  /// The models popover is open: its groups of other providers from the
  /// report and what is known of their models; the missing ones are
  /// asked for.
  pub(super) fn sync_providers(&mut self) {
    if !matches!(self.model.dialog, Some(Dialog::Models(_))) {
      return;
    }
    let Some(report) = &self.config.report else {
      if self.config.error.is_none() {
        self.load_config();
      }
      return;
    };
    let current = self.model.current_provider().unwrap_or("").to_string();
    let mut groups = Vec::new();
    let mut ask = Vec::new();
    for p in offered(report) {
      if p.name == current {
        continue;
      }
      let key = key_text(p);
      if !has_key(p) {
        groups.push(ProviderGroup {
          name: p.name.clone(),
          key,
          state: GroupState::NoKey,
          models: Vec::new(),
        });
        continue;
      }
      let (state, models) = match self.provider_models.get(&p.name) {
        None => {
          ask.push(p.name.clone());
          (GroupState::Loading, Vec::new())
        }
        Some(ModelsState::Loading) => (GroupState::Loading, Vec::new()),
        Some(ModelsState::Failed(why)) => {
          (GroupState::Failed(why.clone()), Vec::new())
        }
        Some(ModelsState::Ready(list)) => {
          let mut list = list.clone();
          // A provider without a list: its default model.
          if list.is_empty()
            && let Some(m) = &p.model
          {
            list.push(ModelInfo {
              id: m.clone(),
              tier: None,
              levels: Vec::new(),
              default_level: None,
              start_level: None,
              price: None,
              vision: None,
              context: None,
              current: false,
              recommended: false,
            });
          }
          (GroupState::Ready, list)
        }
      };
      groups.push(ProviderGroup {
        name: p.name.clone(),
        key,
        state,
        models,
      });
    }
    for name in ask {
      self
        .provider_models
        .insert(name.clone(), ModelsState::Loading);
      self.glue.push(GlueRequest::ProviderModels(name));
    }
    if self.model.providers != groups {
      // The highlight stays on its model: the session's provider's
      // models come first and keep their numbers.
      self.model.providers = groups;
    }
  }

  /// What `chook config models NAME --json` came to.
  pub fn provider_models_done(
    &mut self,
    name: String,
    result: Result<String, String>,
  ) {
    let parsed = result.and_then(|json| {
      serde_json::from_str::<ProviderModels>(&json).map_err(|e| {
        format!("chook answered in a way this app cannot read ({e})")
      })
    });
    // Asked before the settings changed: not kept.
    if self.provider_models.get(&name) != Some(&ModelsState::Loading) {
      return;
    }
    // Settings' status of the provider learns from it too.
    if let Ok(r) = &parsed {
      self.reach_from_models(&name, r);
    }
    let state = match parsed {
      Ok(r) => match r.problem {
        Some(p) => ModelsState::Failed(p.detail),
        None => ModelsState::Ready(r.models),
      },
      Err(why) => ModelsState::Failed(why),
    };
    self.provider_models.insert(name, state);
    self.sync_providers();
  }

  /// The report of the settings came in, after `old`: when the providers
  /// changed, every running session reads its provider again
  /// (`providers/reload`) and the models are asked anew.
  pub(super) fn providers_reported(&mut self, old: Option<&ConfigReport>) {
    let (Some(old), Some(new)) = (old, &self.config.report) else {
      self.sync_providers();
      return;
    };
    if fingerprint(old) == fingerprint(new) {
      self.sync_providers();
      return;
    }
    let gone = self.start_provider.as_ref().is_some_and(|p| {
      !new.providers.iter().any(|x| &x.name == p && has_key(x))
    });
    if gone {
      self.start_provider = None;
    }
    self.provider_models.clear();
    for id in self.session_ids() {
      self.with_session(id, |a| a.model.reload_providers());
    }
    self.sync_providers();
  }

  /// The provider a new session starts with: the one picked on the start
  /// screen, else the one chook starts with by itself.
  pub fn start_provider_name(&self) -> Option<String> {
    if let Some(p) = &self.start_provider {
      return Some(p.clone());
    }
    self.implicit_provider()
  }

  /// The provider chook starts a session with when it is not told one:
  /// the one the user chose last (the model picker of a session), as
  /// long as it has a key, else the default (None: chook decides).
  pub fn implicit_provider(&self) -> Option<String> {
    let report = self.config.report.as_ref()?;
    let last = report.last_choice.as_ref().and_then(|c| {
      report
        .providers
        .iter()
        .find(|p| p.name == c.provider && has_key(p))
    });
    last
      .or_else(|| self.default_provider())
      .map(|p| p.name.clone())
  }

  /// `launch` with the provider picked on the start screen (`-p`), when
  /// it is not the one chook starts with by itself.
  pub(super) fn with_start_provider(&self, mut launch: Launch) -> Launch {
    let implicit = self.implicit_provider();
    if let Some(p) = &self.start_provider
      && Some(p) != implicit.as_ref()
      && !launch.args.iter().any(|a| a == "-p")
    {
      launch.args.push("-p".into());
      launch.args.push(p.clone());
    }
    launch
  }

  /// The clicks of the provider choices: `provider-retry:NAME` asks a
  /// provider for its models again, `provider-key:NAME` opens Settings
  /// at its login, `start-provider:NAME` picks the provider new sessions
  /// of the start screen start with.
  pub(super) fn providers_click(&mut self, verb: &str, arg: &str) -> bool {
    match verb {
      "provider-retry" => {
        self.provider_models.remove(arg);
        self.sync_providers();
      }
      "provider-key" => {
        self.close_popover();
        self.open_settings(Section::Providers);
        self.open_login(arg, false);
      }
      "start-provider" => {
        let usable = self.config.report.as_ref().is_some_and(|r| {
          r.providers.iter().any(|p| p.name == arg && has_key(p))
        });
        if !usable {
          self.open_settings(Section::Providers);
          self.open_login(arg, false);
          return true;
        }
        let implicit = self.implicit_provider();
        self.start_provider =
          (implicit.as_deref() != Some(arg)).then(|| arg.to_string());
      }
      _ => return false,
    }
    true
  }
}
