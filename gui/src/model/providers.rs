//! The other providers of the user's settings in the model picker: each
//! as a group under its name, with where its key comes from and its
//! models (or why they are not there: on their way, not readable, no
//! key). Picking a model of another provider switches the session to it
//! (`provider/set`); the engine answers with a restart when its sandbox
//! cannot reach the new provider, which the app carries out with the
//! conversation kept. The app fills [`Model::providers`] from `chook
//! config show` and `chook config models` (see `app/providers.rs`).
//!
//! The picker's models are numbered as one list: the session's
//! provider's ([`Model::models`]) first, then each group's in order
//! ([`Model::picker_entry`]).

use super::*;

/// What is known of another provider's models.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupState {
  /// `chook config models` is on its way.
  Loading,
  /// Its models are in.
  Ready,
  /// They could not be read: why.
  Failed(String),
  /// It has no key yet: "Add a key" leads to Settings.
  NoKey,
}

/// Another provider in the model picker.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderGroup {
  pub name: String,
  /// Where its key comes from, in words ("key in a private file").
  pub key: String,
  pub state: GroupState,
  /// Its models (empty until they are in).
  pub models: Vec<ModelInfo>,
}

impl Model {
  /// The provider of the session.
  pub fn current_provider(&self) -> Option<&str> {
    self.status.as_ref().map(|s| s.provider.as_str())
  }

  /// How many models the picker holds.
  pub fn picker_len(&self) -> usize {
    self.models.len()
      + self.providers.iter().map(|g| g.models.len()).sum::<usize>()
  }

  /// Model `i` of the picker: one of the session's provider (None) or
  /// of another provider (its place in [`Model::providers`]).
  pub fn picker_entry(&self, i: usize) -> Option<(Option<usize>, &ModelInfo)> {
    if let Some(m) = self.models.get(i) {
      return Some((None, m));
    }
    let mut at = i - self.models.len();
    for (g, group) in self.providers.iter().enumerate() {
      if let Some(m) = group.models.get(at) {
        return Some((Some(g), m));
      }
      at -= group.models.len();
    }
    None
  }

  /// Where group `g`'s models start in the picker's numbering.
  fn group_offset(&self, g: usize) -> usize {
    self.models.len()
      + self.providers[..g]
        .iter()
        .map(|x| x.models.len())
        .sum::<usize>()
  }

  /// The other providers' lines of the picker: each one's heading, then
  /// its models that match every word of the search (or a note on them).
  /// A provider whose name matches shows all its models.
  pub(super) fn provider_rows(&self, words: &[&str], rows: &mut Vec<PickRow>) {
    for (g, group) in self.providers.iter().enumerate() {
      let name = group.name.to_lowercase();
      let offset = self.group_offset(g);
      let models: Vec<usize> = group
        .models
        .iter()
        .enumerate()
        .filter(|(_, m)| !embedding_model(&m.id))
        .filter(|(_, m)| {
          let tier = m.tier.map(|t| format!("{t:?}")).unwrap_or_default();
          let hay =
            format!("{} {} {} {}", m.id, model_family(&m.id), tier, name)
              .to_lowercase();
          words.iter().all(|w| hay.contains(w))
        })
        .map(|(k, _)| offset + k)
        .collect();
      let named = words.iter().all(|w| name.contains(w));
      if models.is_empty() && !named {
        continue;
      }
      rows.push(PickRow::Provider(Some(g)));
      if models.is_empty() {
        rows.push(PickRow::Note(g));
      }
      rows.extend(models.into_iter().map(PickRow::Model));
    }
  }

  /// `provider/set`: goes on through provider `name` with `model`.
  pub fn set_provider(
    &mut self,
    name: &str,
    model: &str,
    effort: Option<Effort>,
  ) {
    let mut params = json!({"provider": name, "model": model});
    if let Some(e) = effort {
      params["effort"] = json!(e);
    }
    self.request(method::PROVIDER_SET, params, Pending::ProviderSet);
  }

  /// `providers/reload`: the settings changed; the engine reads its
  /// provider again. Only once it runs.
  pub fn reload_providers(&mut self) {
    if self.ready() {
      self.request(method::PROVIDERS_RELOAD, json!({}), Pending::Changed);
    }
  }
}

/// The answer to `provider/set`: notices; a restart for the app, or the
/// switch holds now (a `status_changed` follows).
pub(super) fn answered(m: &mut Model, result: Value) {
  match parse::<p::ProviderChanged>(result) {
    Ok(changed) => {
      for n in changed.notices {
        m.notice(n.kind, n.text);
      }
      if let Some(restart) = changed.restart {
        m.dialog = None;
        m.provider_restart = Some(restart);
      }
    }
    Err(e) => m.notice(NoticeKind::Error, format!("provider: {e}")),
  }
}
