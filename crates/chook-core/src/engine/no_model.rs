//! A session whose provider has no default model (`model` is not set in
//! its section of the config file, and no `-m` was given): it starts all
//! the same. The model is chosen from the provider's list (see
//! [`crate::models::pick_chat_model`]), and the user is told which one
//! and how to keep it. When the list cannot be read, the session runs
//! without a model, and a question is refused with what to do until one
//! is picked (`model/set`, `/model NAME`).
//!
//! 0.2.7 and earlier refused to start at all (`provider ... has no
//! default model; pass -m`), which left the desktop app without a way
//! out but editing the config file by hand.

use std::time::Duration;

use anyhow::{Result, anyhow};
use chook_protocol::NoticeKind;

use super::{CHECK_WAIT, Models, State};
use crate::client::{Client, KEY_CHECK_TIMEOUT};
use crate::models::{chat_model, pick_chat_model};

/// After this long without the list, the user is told what the wait is.
const PATIENCE: Duration = Duration::from_secs(3);

/// How many of the provider's models a refused question lists.
const LISTED: usize = 12;

/// How the model of `provider` is kept: the config command, or `-m` for
/// a provider of the command line (`--url`), which has no section.
pub fn keep_hint(provider: &str, model: &str) -> String {
  if provider == "custom" {
    format!("pass -m {model} next time")
  } else {
    format!(
      "to keep it, choose it in Settings › Providers or run `chook config \
       set providers.{provider}.model {model}`"
    )
  }
}

/// What a model the user picked for a session that had none means for
/// later: new sessions start with it (see [`crate::choice`]), and how to
/// make it the provider's model in the settings.
pub fn picked_hint(provider: &str, model: &str) -> String {
  if provider == "custom" {
    return keep_hint(provider, model);
  }
  format!(
    "new sessions start with it too (to make it {provider}'s model in \
     your settings, choose it in Settings › Providers or run `chook config \
     set providers.{provider}.model {model}`)"
  )
}

/// The provider's models from `models`, waiting as long as a server that
/// was asleep may take; the user hears about a long wait from `say`.
pub(super) async fn listed(
  models: &Models,
  provider: &str,
  say: impl Fn(String),
) -> Result<Vec<String>, String> {
  match models.listed(PATIENCE, false).await {
    Ok(names) => return Ok(names),
    Err(_) if models.pending() => say(format!(
      "{provider} has no default model; asking it for its models to choose \
       one (a server that was asleep can take up to a minute)"
    )),
    Err(e) => return Err(e),
  }
  models.listed(KEY_CHECK_TIMEOUT - PATIENCE, false).await
}

/// [`listed`] for a provider the session does not use yet (`client`).
pub(super) async fn listed_by(client: &Client) -> Result<Vec<String>, String> {
  match tokio::time::timeout(KEY_CHECK_TIMEOUT, client.models()).await {
    Ok(Ok(names)) => Ok(names),
    Ok(Err(e)) => Err(format!("{e:#}")),
    Err(_) => Err(format!(
      "no answer within {} s",
      KEY_CHECK_TIMEOUT.as_secs()
    )),
  }
}

/// The model to choose from `listed`, or why there is none.
pub(super) fn choose(
  provider: &str,
  listed: Result<Vec<String>, String>,
) -> Result<String, String> {
  match listed {
    Ok(names) => pick_chat_model(&names).ok_or_else(|| {
      if names.is_empty() {
        format!("{provider} lists no models")
      } else {
        format!("{provider} lists no model to chat with")
      }
    }),
    Err(e) => Err(format!("{provider}'s model list could not be read ({e})")),
  }
}

impl State {
  /// The session started without a model: chooses one from the
  /// provider's list and says so, or says what to do without one.
  pub(super) async fn choose_start_model(&mut self) {
    let provider = self.session.provider.name.clone();
    let models = std::sync::Arc::clone(&self.shared.models);
    let sink = self.shared.sink.clone();
    let names = listed(&models, &provider, |text| {
      sink.notice(NoticeKind::Note, text)
    })
    .await;
    match choose(&provider, names) {
      Ok(model) => {
        self.use_chosen_model(&model);
        self.notice(
          NoticeKind::Note,
          format!(
            "{provider} has no default model, so chook chose {model} from \
             its list; {}",
            keep_hint(&provider, &model)
          ),
        );
      }
      Err(why) => self.notice(
        NoticeKind::Warning,
        format!(
          "{provider} has no default model and {why}: choose a model \
           before the first question (the model picker, or /model NAME)",
          why = as_clause(&why, &provider)
        ),
      ),
    }
    self.publish_status();
  }

  /// `model` becomes the session's (and its helpers') model.
  pub(super) fn use_chosen_model(&mut self, model: &str) {
    self.session.model = model.to_string();
    self.session.fit_effort();
    self.fill_helper_model();
  }

  /// Helpers that were set up without a model (the session had none)
  /// start with the session's from now on.
  pub(super) fn fill_helper_model(&self) {
    if let Some(h) = &self.shared.helpers {
      h.fill_default_model(&self.session.model);
    }
  }

  /// Why a question cannot go out yet: the session has no model. The
  /// provider's models are listed when it sends them within a few
  /// seconds.
  pub(super) async fn no_model_error(&self) -> anyhow::Error {
    let provider = &self.session.provider.name;
    let listed = match self.shared.models.get(CHECK_WAIT, true).await {
      Ok(names) => {
        let chat: Vec<&String> =
          names.iter().filter(|m| chat_model(m)).collect();
        match chat.len() {
          0 => format!(" ({provider} lists no model to chat with)"),
          n if n > LISTED => {
            let some: Vec<&str> =
              chat.iter().take(LISTED).map(|m| m.as_str()).collect();
            format!(
              "; {provider} has {}, and {n} more",
              some.join(", "),
              n = n - LISTED
            )
          }
          _ => {
            let all: Vec<&str> = chat.iter().map(|m| m.as_str()).collect();
            format!("; {provider} has {}", all.join(", "))
          }
        }
      }
      Err(e) => format!(" ({provider}'s model list could not be read: {e})"),
    };
    anyhow!(
      "pick a model first: {provider} has no default model{listed}. Choose \
       one with the model picker or /model NAME; {}",
      keep_hint(provider, "NAME")
    )
  }

  /// [`State::no_model_error`] when the session has no model.
  pub(super) async fn need_model(&self) -> Result<()> {
    if self.session.model.is_empty() {
      return Err(self.no_model_error().await);
    }
    Ok(())
  }
}

/// `why` as the middle of a sentence: "its model list ..." rather than
/// the provider's name again.
pub(super) fn as_clause(why: &str, provider: &str) -> String {
  match why.strip_prefix(provider) {
    Some(rest) if rest.starts_with("'s ") => format!("its{}", &rest[2..]),
    Some(rest) => format!("it{rest}"),
    None => why.to_string(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn reasons_read_as_part_of_a_sentence() {
    let why = choose("test", Err("refused".into())).unwrap_err();
    assert_eq!(why, "test's model list could not be read (refused)");
    assert_eq!(
      as_clause(&why, "test"),
      "its model list could not be read (refused)"
    );
    let none = choose("test", Ok(vec!["text-embedding-3".into()]));
    assert_eq!(
      as_clause(&none.unwrap_err(), "test"),
      "it lists no model to chat with"
    );
    assert_eq!(
      choose("test", Ok(vec!["text-embedding-3".into(), "big".into()])),
      Ok("big".to_string())
    );
  }

  #[test]
  fn how_a_model_is_kept() {
    assert!(
      keep_hint("test", "m")
        .contains("chook config set providers.test.model m")
    );
    assert_eq!(keep_hint("custom", "m"), "pass -m m next time");
  }
}
