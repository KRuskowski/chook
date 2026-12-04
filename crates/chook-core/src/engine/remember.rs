//! The user's choice of provider, model and effort level is kept for
//! the next session (see [`crate::choice`]), and a model kept from
//! before is checked against the provider's list once that is in:
//!
//! - a model the user chose last that the provider no longer offers
//!   gives way to the provider's model in the settings, else one from
//!   its list, with a note;
//! - a continued conversation's model that its provider does not offer
//!   is looked for with the providers the user chose it with and the
//!   provider of the settings (chook 0.2.9 and earlier saved some
//!   conversations with the provider they had before a switch); the
//!   conversation goes on there, else the user is warned.
//!
//! A resumed conversation also brings its provider back, when the
//! session can switch to it here ([`State::provider_of`]).

use std::sync::Arc;

use chook_protocol::NoticeKind;

use super::provider::blocked_ports;
use super::{Job, State, no_model};
use crate::choice::{self, Origin};
use crate::client::{Client, KEY_CHECK_TIMEOUT};
use crate::effort::Effort;
use crate::helpers;
use crate::store::Conversation;

impl State {
  /// Keeps the provider and model in use, and the effort level when the
  /// user picked it, as the user's choice.
  pub(super) fn remember_choice(&self) {
    let effort = self.effort_chosen.then_some(self.session.effort).flatten();
    let name = self.session.provider.name.clone();
    let model = self.session.model.clone();
    self.remember(&name, &model, effort);
  }

  /// Keeps `model` with `provider` (at `effort`) as the user's choice.
  pub(super) fn remember(
    &self,
    provider: &str,
    model: &str,
    effort: Option<Effort>,
  ) {
    if helpers::is_helper() {
      return;
    }
    let Some(root) = &self.shared.store_root else {
      return;
    };
    let listed = provider == self.session.provider.name
      && matches!(
        self.shared.models.poll_listed(),
        Some(Ok(names)) if names.iter().any(|n| n == model)
      );
    if let Err(e) = choice::remember(root, provider, model, effort, listed) {
      crate::trace::event(|| format!("choice: {e:#}"));
    }
  }

  /// Checks the session's model, which came from `origin`, against the
  /// provider's list once it is in (see the module docs). Never holds up
  /// the session: the list is waited for on the side.
  pub(super) fn watch_model(&self, origin: Origin) {
    if helpers::is_helper() || self.session.model.is_empty() {
      return;
    }
    let models = Arc::clone(&self.shared.models);
    let jobs = self.shared.jobs.clone();
    let provider = self.session.provider.name.clone();
    let model = self.session.model.clone();
    tokio::spawn(async move {
      let Ok(names) = models.listed(KEY_CHECK_TIMEOUT, false).await else {
        return;
      };
      let Some(tx) = jobs.upgrade() else {
        return;
      };
      let job: Job = Box::new(move |st| {
        Box::pin(st.check_model(provider, model, names, origin))
      });
      let _ = tx.send(job);
    });
  }

  /// [`State::watch_model`] with the list in: `names`.
  async fn check_model(
    &mut self,
    provider: String,
    model: String,
    names: Vec<String>,
    origin: Origin,
  ) {
    // The user switched meanwhile: what they use now is their choice.
    if self.session.provider.name != provider || self.session.model != model {
      return;
    }
    let root = self.shared.store_root.clone();
    if names.contains(&model) {
      if origin == Origin::Remembered
        && let Some(root) = &root
      {
        choice::confirm_listed(root, &provider, &model);
      }
      return;
    }
    // An empty list says nothing about the model.
    if names.is_empty() {
      return;
    }
    match origin {
      Origin::Conversation => {
        if let Some(text) = self.model_elsewhere(&provider, &model).await {
          self.notice(NoticeKind::Note, text);
        } else {
          self.notice(
            NoticeKind::Warning,
            format!(
              "{model}, this conversation's model, is not in {provider}'s \
               model list; if the next answer fails, choose another one \
               (the model picker, /model NAME)"
            ),
          );
        }
      }
      Origin::Remembered => {
        // Only a model the provider listed before counts as gone: a name
        // it takes without listing it (an alias) stays.
        let listed = root.as_deref().is_some_and(|r| {
          choice::Choice::load(r)
            .models
            .get(&provider)
            .is_some_and(|k| k.model == model && k.listed)
        });
        if !listed {
          return;
        }
        let configured = self
          .session
          .chosen
          .configured
          .clone()
          .filter(|m| names.contains(m));
        match configured.or_else(|| no_model::choose(&provider, Ok(names)).ok())
        {
          Some(next) => {
            self.use_chosen_model(&next);
            if let Some(root) = &root {
              choice::forget_model(root, &provider, &model);
            }
            self.notice(
              NoticeKind::Note,
              format!(
                "{model}, the model you chose last, is not offered by \
                 {provider} any more; now using {next}"
              ),
            );
          }
          None => self.notice(
            NoticeKind::Warning,
            format!(
              "{model}, the model you chose last, is not offered by \
               {provider} any more; choose another one (the model picker, \
               /model NAME)"
            ),
          ),
        }
      }
      Origin::Command | Origin::Project | Origin::Settings => {}
    }
    self.publish_status();
  }

  /// Looks for `model`, which `provider` does not offer, with the
  /// providers the user chose it with and the provider of the settings;
  /// goes on with the first that offers it. Returns what to tell the
  /// user, None when none does.
  async fn model_elsewhere(
    &mut self,
    provider: &str,
    model: &str,
  ) -> Option<String> {
    let mut candidates = match &self.shared.store_root {
      Some(root) => choice::Choice::load(root).providers_with(model),
      None => Vec::new(),
    };
    candidates.extend(self.session.chosen.default_provider.clone());
    let mut seen = Vec::new();
    candidates.retain(|c| {
      let new = c != provider && c != "custom" && !seen.contains(c);
      seen.push(c.clone());
      new
    });
    let mut asked = false;
    let mut found = None;
    for name in candidates {
      let Ok(other) = self.load_provider(&name, Some(model)) else {
        continue;
      };
      asked = true;
      let blocked = match &self.session.agent {
        Some(agent) => blocked_ports(&agent.lock, &other.url),
        None => Vec::new(),
      };
      if !blocked.is_empty() {
        found = Some(Err(format!(
          "{model}, this conversation's model, is not offered by \
           {provider}; it may be {name}'s, which this session's sandbox \
           cannot reach: choose it under {name} in the model picker \
           (chook starts again, the conversation goes on)"
        )));
        break;
      }
      let Ok(client) = Client::new(&other) else {
        continue;
      };
      let Ok(names) = no_model::listed_by(&client).await else {
        continue;
      };
      if names.iter().any(|n| n == model) {
        found = Some(Ok((name, other)));
        break;
      }
    }
    let said = match found {
      Some(Ok((name, other))) => match self.use_provider(other) {
        Ok(()) => {
          return Some(format!(
            "{model}, this conversation's model, is not offered by \
           {provider} but by {name}: the conversation goes on via {name}"
          ));
        }
        Err(_) => None,
      },
      Some(Err(text)) => Some(text),
      None => None,
    };
    // Helpers start with the session's provider again (reading another
    // one through the supervisor made it theirs).
    if asked {
      let _ = self.load_provider(provider, Some(model));
    }
    said
  }

  /// Goes on with the provider of `conv`, which is about to be resumed,
  /// when it is another one of the settings and this process can reach
  /// it. Returns what to tell the user (nothing when the provider stays:
  /// adopt in engine.rs says so).
  pub(super) async fn provider_of(
    &mut self,
    conv: &Conversation,
  ) -> Vec<String> {
    let current = self.session.provider.name.clone();
    if conv.provider == current || helpers::is_helper() {
      return Vec::new();
    }
    let model = Some(conv.model.as_str()).filter(|m| !m.is_empty());
    let Ok(other) = self.load_provider(&conv.provider, model) else {
      return Vec::new();
    };
    let blocked = match &self.session.agent {
      Some(agent) => blocked_ports(&agent.lock, &other.url),
      None => Vec::new(),
    };
    if !blocked.is_empty() {
      let mine = Some(self.session.model.clone()).filter(|m| !m.is_empty());
      let _ = self.load_provider(&current, mine.as_deref());
      return vec![format!(
        "{name} is out of this session's reach (its sandbox lets it \
         connect only to the provider it started with); choose a model \
         under {name} in the model picker to switch (chook starts again, \
         the conversation goes on)",
        name = conv.provider
      )];
    }
    let name = other.name.clone();
    if self.use_provider(other).is_err() {
      return Vec::new();
    }
    vec![format!(
      "now using {} via {name}, as this conversation did",
      self.session.model
    )]
  }
}
