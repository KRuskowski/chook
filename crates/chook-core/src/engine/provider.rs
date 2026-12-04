//! Switching the session's provider while it runs (`provider/set`) and
//! reading its settings again after the user changed them
//! (`providers/reload`).
//!
//! The provider and its key come from the user's config as it is now.
//! Under the kernel lock the session can neither read the config folder
//! nor run a `key_cmd`, so the supervisor reads them (`use_provider`),
//! which also starts helpers with the new provider from then on; a chat
//! without file tools is not locked and reads them itself.
//!
//! The lock may also hold the session's connections to the old
//! provider's port (`network = "provider"`). A provider on another port
//! cannot be reached from this process any more: the switch then answers
//! with a restart (as `folders/add` does), and the new engine goes on
//! with the conversation through the new provider.

use anyhow::{Result, anyhow, bail};
use chook_protocol::{self as p, Changed, NoticeKind};

use super::{Engine, State, no_model};
use crate::agent::Lock;
use crate::client::Client;
use crate::config::{Overrides, Provider};
use crate::effort::Effort;
use crate::helpers;
use crate::lockdown::Net;

impl Engine {
  /// `provider/set`: goes on with provider `name` of the user's config,
  /// read now with its key, and `model` (none: its default model). Waits
  /// for a running turn.
  pub fn set_provider(
    &self,
    name: String,
    model: Option<String>,
    effort: Option<Effort>,
  ) -> impl Future<Output = Result<p::ProviderChanged>> + Send + 'static {
    let f = self.call_long(move |st| {
      Box::pin(async move { st.set_provider(&name, model, effort).await })
    });
    async move { f.await? }
  }

  /// `providers/reload`: the session's provider read again from the
  /// user's config (its address, key and headers may have changed).
  pub fn reload_provider(
    &self,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    let f = self.call_sync(|st| st.reload_provider());
    async move { f.await? }
  }
}

/// The ports the kernel lock lets `lock` connect to; None when it does
/// not restrict them.
fn allowed_ports(lock: &Lock) -> Option<&[u16]> {
  match lock {
    Lock::Applied(r) if lock.active() => match &r.network {
      Net::Restricted(ports) => Some(ports),
      Net::Any | Net::Unavailable(_) => None,
    },
    _ => None,
  }
}

/// The ports of `url` the lock keeps this process from: empty when it
/// can reach them.
pub(super) fn blocked_ports(lock: &Lock, url: &str) -> Vec<u16> {
  let Some(allowed) = allowed_ports(lock) else {
    return Vec::new();
  };
  crate::lockdown::connect_ports(url, &crate::settings::proxy_urls())
    .into_iter()
    .filter(|p| !allowed.contains(p))
    .collect()
}

/// `port 4000` or `ports 4000, 53`.
fn ports_text(ports: &[u16]) -> String {
  let list: Vec<String> = ports.iter().map(u16::to_string).collect();
  let s = if ports.len() == 1 { "" } else { "s" };
  format!("port{s} {}", list.join(", "))
}

/// The same provider as far as the requests go: address, protocol, key
/// and headers.
fn same_requests(a: &Provider, b: &Provider) -> bool {
  a.url == b.url
    && a.protocol == b.protocol
    && a.auth == b.auth
    && a.key == b.key
    && a.headers == b.headers
}

impl State {
  /// Provider `name` of the user's config as it is now, with its key:
  /// through the supervisor when the session has one, else read here.
  pub(super) fn load_provider(
    &self,
    name: &str,
    model: Option<&str>,
  ) -> Result<Provider> {
    let agent = self.session.agent.as_ref();
    if let Some(sup) = agent.and_then(|a| a.supervisor.clone()) {
      return tokio::task::block_in_place(|| {
        sup
          .lock()
          .map_err(|_| anyhow!("the supervisor is not available"))?
          .use_provider(name, model)
      });
    }
    if agent.is_some_and(|a| a.lock.active()) {
      bail!(
        "the supervisor is not running, so this session cannot read your \
         settings; start a new session with {name}"
      );
    }
    tokio::task::block_in_place(|| {
      Provider::load(Overrides {
        provider: Some(name.to_string()),
        model: model.map(str::to_string),
        ..Overrides::default()
      })
    })
  }

  /// What a restart takes over of the provider: the one switched to (a
  /// session on the command line's keeps that), and the model.
  pub(super) fn restart_provider(&self) -> (Option<String>, Option<String>) {
    let provider = self
      .provider_switched
      .then(|| self.session.provider.name.clone());
    // None without a model: the new session chooses one.
    let model = Some(self.session.model.clone()).filter(|m| !m.is_empty());
    (provider, model)
  }

  async fn set_provider(
    &mut self,
    name: &str,
    model: Option<String>,
    effort: Option<Effort>,
  ) -> Result<p::ProviderChanged> {
    use crate::projects::Restart;
    if helpers::is_helper() {
      bail!("a helper keeps the provider it was started with");
    }
    let mut provider = self.load_provider(name, model.as_deref())?;
    let blocked = match &self.session.agent {
      Some(agent) => blocked_ports(&agent.lock, &provider.url),
      None => Vec::new(),
    };
    // No model asked for and none in its settings: one from its list
    // (after a restart, the new session chooses it, see no_model.rs).
    let mut chosen = false;
    if provider.model.is_none() && blocked.is_empty() {
      let listed = no_model::listed_by(&Client::new(&provider)?).await;
      let model = no_model::choose(name, listed).map_err(|why| {
        anyhow!(
          "{name} has no default model and {}: pick one of its models",
          no_model::as_clause(&why, name)
        )
      })?;
      // Read again with it, so that helpers start with it too.
      provider = self.load_provider(name, Some(&model))?;
      chosen = true;
    }
    let model = provider.model.clone().unwrap_or_default();
    if !blocked.is_empty() {
      let agent = self.session.agent.as_ref().expect("blocked needs an agent");
      let run = agent
        .run
        .as_ref()
        .ok()
        .map(|t| t.session_run())
        .filter(|r| !r.is_empty());
      let folders = agent.folders.clone();
      let mode = agent.mode().name().to_string();
      if !self.conv.messages.is_empty() {
        self.save();
      }
      let resume = self
        .conv
        .id
        .clone()
        .filter(|_| !self.conv.messages.is_empty());
      let restart = Restart {
        resume,
        folders: Some(folders),
        mode: Some(mode),
        run,
        provider: Some(name.to_string()),
        model: provider.model.clone(),
        notices: Vec::new(),
      };
      // The new session starts with it, and so do later ones.
      if effort.is_some() {
        self.effort_chosen = true;
      }
      let effort = if self.effort_chosen {
        effort.or(self.session.effort)
      } else {
        None
      };
      self.remember(name, &model, effort);
      let what = match &provider.model {
        Some(m) => format!("{m} via {name}"),
        None => name.to_string(),
      };
      let text = format!(
        "chook starts again to switch to {what}: this session's sandbox \
         lets it connect only to the provider it started with, and {name} \
         needs {}; the conversation goes on",
        ports_text(&blocked)
      );
      return Ok(p::ProviderChanged {
        notices: Changed::note(text).notices,
        provider: name.to_string(),
        model,
        restart: Some(restart.to_env()),
      });
    }
    if effort.is_some() {
      self.session.effort = effort;
      self.effort_chosen = true;
    }
    self.use_provider(provider)?;
    self.remember_choice();
    let at = match self.session.effort {
      Some(e) => format!(" at effort {e}"),
      None => String::new(),
    };
    let text = if self.conv.messages.is_empty() {
      format!("now using {model}{at} via {name}")
    } else {
      format!(
        "now using {model}{at} via {name}; the conversation so far goes \
         with the next question"
      )
    };
    let text = if chosen {
      format!(
        "{text} ({name} has no default model, so chook chose {model} from \
         its list; {})",
        no_model::keep_hint(name, &model)
      )
    } else {
      text
    };
    let mut changed = Changed::note(text);
    let busy = match self.session.agent.as_ref().map(|a| &a.helpers) {
      Some(Ok(h)) => !h.busy().is_empty(),
      _ => false,
    };
    if busy {
      changed = changed.and(
        NoticeKind::Note,
        "helpers that run already keep their provider; new ones start \
         with this one",
      );
    }
    self.publish_status();
    Ok(p::ProviderChanged {
      notices: changed.notices,
      provider: name.to_string(),
      model,
      restart: None,
    })
  }

  /// Goes on with `provider` (and its model, none: none yet) in this
  /// process; the conversation goes with it.
  pub(super) fn use_provider(&mut self, provider: Provider) -> Result<()> {
    let client = Client::new(&provider)?;
    self.shared.models.reset(client.clone());
    self.session.client = client;
    self.session.model = provider.model.clone().unwrap_or_default();
    self.session.fit_effort();
    self.fill_helper_model();
    self.conv.provider = provider.name.clone();
    self.session.provider = provider;
    self.provider_switched = true;
    Ok(())
  }

  fn reload_provider(&mut self) -> Result<Changed> {
    if helpers::is_helper() {
      return Ok(Changed::default());
    }
    let name = self.session.provider.name.clone();
    let model = self.session.model.clone();
    let model = Some(model.as_str()).filter(|m| !m.is_empty());
    let fresh = match self.load_provider(&name, model) {
      Ok(p) => p,
      // `--url` names no provider of the config: nothing to read again.
      Err(_) if !self.provider_switched && name == "custom" => {
        return Ok(Changed::default());
      }
      Err(e) => {
        return Ok(Changed::warning(format!(
          "{name} cannot be read from your settings now ({e:#}); this \
           session goes on with what it has"
        )));
      }
    };
    // A session without a model takes the one now in its settings.
    let adopted = match fresh.model.clone() {
      Some(m) if self.session.model.is_empty() => {
        self.use_chosen_model(&m);
        self.publish_status();
        Some(Changed::note(format!(
          "now using {m}, {name}'s model in your settings"
        )))
      }
      _ => None,
    };
    if same_requests(&fresh, &self.session.provider) {
      return Ok(adopted.unwrap_or_default());
    }
    if let Some(agent) = &self.session.agent {
      let blocked = blocked_ports(&agent.lock, &fresh.url);
      if !blocked.is_empty() {
        return Ok(Changed::warning(format!(
          "{name}'s address changed and needs {}, which this session's \
           sandbox does not reach: it goes on with the old address until \
           chook starts again",
          ports_text(&blocked)
        )));
      }
    }
    let client = Client::new(&fresh)?;
    self.shared.models.reset(client.clone());
    self.session.client = client;
    // The model stays: the user picked it.
    self.session.provider = Provider {
      model: self.session.provider.model.clone(),
      ..fresh
    };
    self.publish_status();
    Ok(Changed::note(format!(
      "{name}'s settings changed; this session uses them from the next \
       question"
    )))
  }
}
