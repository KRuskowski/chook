//! The provider and model the user chose last, so that the next session
//! starts with them.
//!
//! A choice is what the user picks while a session runs: the model
//! picker, `/model`, `/login`, `model/set`, `effort/set` and
//! `provider/set`. It is kept in `choice.json` in chook's data folder,
//! never in the config file: the provider chosen last, and for each
//! provider the model (and the effort level, when one was picked) chosen
//! last with it.
//!
//! What a session starts with, from the most binding to the least (see
//! [`plan`]):
//!
//! 1. the command line: `--provider`, `--url`, `$CHOOK_PROVIDER`,
//!    `--model` (a restart's provider and model count as these);
//! 2. for a continued conversation, its own provider and model;
//! 3. the project's `model`;
//! 4. the choice kept here;
//! 5. the settings: `default` and the provider's `model`;
//! 6. a model chosen from the provider's list (see `engine/no_model.rs`).
//!
//! The settings win again once they change: a choice made before
//! `default` or a provider's `model` changed is dropped for what changed
//! ([`Choice::reconcile`], at each start and after `chook config`).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{self, FileConfig, Overrides, Provider};
use crate::effort::Effort;

/// The file in chook's data folder.
pub const FILE_NAME: &str = "choice.json";

/// What the user chose last.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Choice {
  /// The provider chosen last.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub provider: Option<String>,
  /// For each provider, the model chosen last with it.
  #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
  pub models: BTreeMap<String, Picked>,
  /// The settings as of the last look ([`Choice::reconcile`]).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub settings: Option<Seen>,
}

/// A model chosen with a provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Picked {
  pub model: String,
  /// The effort level picked for it; none: as the settings say.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub effort: Option<Effort>,
  /// The provider listed the model when it was chosen or used last.
  /// Only such a model counts as gone once the list lacks it: a name the
  /// provider takes without listing it (an alias) stays.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub listed: bool,
}

/// What the settings said of providers and models.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
  /// `default`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub default: Option<String>,
  /// Each provider's `model` in the file, where it has one (not the
  /// built-in ones: a new chook release changing those is no change of
  /// the user's).
  #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
  pub models: BTreeMap<String, String>,
}

impl Seen {
  pub fn of(file: &FileConfig) -> Seen {
    Seen {
      default: file.default.clone(),
      models: file
        .providers
        .iter()
        .filter_map(|(name, p)| Some((name.clone(), p.model.clone()?)))
        .collect(),
    }
  }
}

impl Choice {
  /// The choice kept under `root` (chook's data folder); nothing when
  /// there is none or it cannot be read.
  pub fn load(root: &Path) -> Choice {
    std::fs::read_to_string(root.join(FILE_NAME))
      .ok()
      .and_then(|text| serde_json::from_str(&text).ok())
      .unwrap_or_default()
  }

  /// Writes it under `root`, at once or not at all.
  pub fn save(&self, root: &Path) -> Result<()> {
    std::fs::create_dir_all(root)
      .with_context(|| format!("cannot create {}", root.display()))?;
    let path = root.join(FILE_NAME);
    let text = serde_json::to_string_pretty(self)? + "\n";
    crate::scratch::atomic_write(&path, text.as_bytes())
      .with_context(|| format!("cannot write {}", path.display()))
  }

  /// The choice in chook's data folder, brought in line with the
  /// settings `file` (and written back when that changed it).
  pub fn current(file: &FileConfig) -> Choice {
    let Some(root) = config::data_dir() else {
      return Choice::default();
    };
    let mut choice = Choice::load(&root);
    if choice.reconcile(file) {
      // Only the record of the settings may be new: a start never fails
      // over it.
      let _ = choice.save(&root);
    }
    choice
  }

  /// The settings win over a choice made before they changed: a new
  /// `default` drops the provider chosen, a provider's new `model` the
  /// model chosen with it. Returns whether anything changed (the record
  /// of the settings included).
  pub fn reconcile(&mut self, file: &FileConfig) -> bool {
    let now = Seen::of(file);
    let Some(before) = &self.settings else {
      self.settings = Some(now);
      return true;
    };
    if *before == now {
      return false;
    }
    if before.default != now.default {
      self.provider = None;
    }
    let changed: Vec<String> = before
      .models
      .keys()
      .chain(now.models.keys())
      .filter(|p| before.models.get(*p) != now.models.get(*p))
      .cloned()
      .collect();
    for p in changed {
      self.models.remove(&p);
    }
    self.settings = Some(now);
    true
  }

  /// Notes that the user chose `model` (at `effort`, when they picked
  /// one) with `provider`; `listed`: its list had the model.
  pub fn record(
    &mut self,
    provider: &str,
    model: &str,
    effort: Option<Effort>,
    listed: bool,
  ) {
    self.provider = Some(provider.to_string());
    self.models.insert(
      provider.to_string(),
      Picked {
        model: model.to_string(),
        effort,
        listed,
      },
    );
  }

  /// The providers the user chose `model` with, the one chosen last
  /// first.
  pub fn providers_with(&self, model: &str) -> Vec<String> {
    let mut out: Vec<String> = self
      .models
      .iter()
      .filter(|(_, k)| k.model == model)
      .map(|(p, _)| p.clone())
      .collect();
    if let Some(last) = &self.provider
      && let Some(i) = out.iter().position(|p| p == last)
    {
      let p = out.remove(i);
      out.insert(0, p);
    }
    out
  }
}

/// Records under `root` that the user chose `model` with `provider` (see
/// [`Choice::record`]). A provider of the command line (`--url`) has no
/// name to come back to and is not kept.
pub fn remember(
  root: &Path,
  provider: &str,
  model: &str,
  effort: Option<Effort>,
  listed: bool,
) -> Result<()> {
  if provider == "custom" || model.is_empty() {
    return Ok(());
  }
  let mut choice = Choice::load(root);
  let before = choice.clone();
  choice.record(provider, model, effort, listed);
  if choice == before {
    return Ok(());
  }
  choice.save(root)
}

/// Marks under `root` that `provider` lists `model`, the model chosen
/// with it (see [`Picked::listed`]).
pub fn confirm_listed(root: &Path, provider: &str, model: &str) {
  let mut choice = Choice::load(root);
  match choice.models.get_mut(provider) {
    Some(k) if k.model == model && !k.listed => k.listed = true,
    _ => return,
  }
  let _ = choice.save(root);
}

/// Forgets under `root` that the user chose `model` with `provider`
/// (the provider does not offer it any more); the provider chosen stays.
pub fn forget_model(root: &Path, provider: &str, model: &str) {
  let mut choice = Choice::load(root);
  if choice.models.get(provider).is_none_or(|k| k.model != model) {
    return;
  }
  choice.models.remove(provider);
  let _ = choice.save(root);
}

/// Where the model a session starts with came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Origin {
  /// The command line (`--model`) or a restart: it holds also for a
  /// continued conversation.
  #[default]
  Command,
  /// The project's `model`.
  Project,
  /// The conversation the session continues.
  Conversation,
  /// The model the user chose last with the provider ([`Choice`]).
  Remembered,
  /// The settings (the provider's `model`), or none: one is chosen from
  /// the provider's list.
  Settings,
}

/// What the engine keeps of how the model of the start was chosen.
#[derive(Debug, Clone, Default)]
pub struct StartModel {
  pub origin: Origin,
  /// What the user is told at the start: why the provider or model is
  /// not the one they used last.
  pub notes: Vec<String>,
  /// The provider of the settings (`default`, else the first with a
  /// key): where a continued conversation's model is looked for when
  /// its own provider does not offer it.
  pub default_provider: Option<String>,
  /// The effort level comes from the choice: the next choice keeps it.
  pub effort_remembered: bool,
  /// The model the settings give the provider of the start, if any:
  /// what takes the place of a remembered model that is gone.
  pub configured: Option<String>,
}

/// What the command line (or a restart) asks of a start.
#[derive(Debug, Clone, Default)]
pub struct Asked {
  pub provider: Option<String>,
  pub url: Option<String>,
  pub model: Option<String>,
  pub project_model: Option<String>,
  pub system: Option<String>,
  /// The provider and model of the conversation the session continues.
  pub conversation: Option<(String, String)>,
}

/// What a start goes with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
  /// The provider to load; none: the settings choose.
  pub provider: Option<String>,
  /// The model; none: the provider's in the settings, else one from its
  /// list.
  pub model: Option<String>,
  /// The effort level chosen with the model.
  pub effort: Option<Effort>,
  pub origin: Origin,
  /// The provider comes from the choice or the conversation: when it
  /// cannot be loaded, the start goes on with the settings' one.
  pub provider_kept: bool,
  pub notes: Vec<String>,
}

/// The plan for a start (see the module docs); `env_provider`:
/// `$CHOOK_PROVIDER` names one; `keep_provider`: the provider may come
/// from the conversation or the choice.
pub fn plan(
  asked: &Asked,
  file: &FileConfig,
  choice: &Choice,
  env_provider: bool,
  keep_provider: bool,
) -> Plan {
  let names: Vec<String> = config::all_providers(file)
    .into_iter()
    .map(|d| d.name)
    .collect();
  let known = |p: &str| names.iter().any(|n| n == p);
  let explicit =
    asked.url.is_some() || asked.provider.is_some() || env_provider;
  let mut plan = Plan {
    provider: asked.provider.clone(),
    ..Plan::default()
  };
  // The conversation's model goes with this provider.
  let mut conversation_with = asked.conversation.as_ref().map(|c| c.0.clone());
  if !explicit && keep_provider {
    if let Some((p, m)) = &asked.conversation {
      // chook 0.2.9 and earlier saved the provider a conversation had
      // before a switch: the provider the user chose the model with is
      // the right one.
      let with =
        |name: &str| choice.models.get(name).is_some_and(|k| k.model == *m);
      let owner = (!with(p))
        .then(|| choice.providers_with(m).into_iter().find(|o| known(o)))
        .flatten();
      if let Some(o) = owner {
        plan.notes.push(format!(
          "this conversation was saved with {p}, but its model {m} is the \
           one you chose with {o}: continuing via {o}"
        ));
        plan.provider = Some(o.clone());
        plan.provider_kept = true;
        conversation_with = Some(o);
      } else if known(p) {
        plan.provider = Some(p.clone());
        plan.provider_kept = true;
      }
    } else if let Some(p) = &choice.provider {
      if known(p) {
        plan.provider = Some(p.clone());
        plan.provider_kept = true;
      } else {
        plan.notes.push(format!(
          "{p}, the provider you chose last, is not in your settings any \
           more; starting with the one they name"
        ));
      }
    }
  }
  let name = config::choose_provider(
    file,
    &Overrides {
      provider: plan.provider.clone(),
      url: asked.url.clone(),
      ..Overrides::default()
    },
  )
  .ok()
  .map(|s| s.def.name);
  let continued = asked
    .conversation
    .as_ref()
    .filter(|_| name.is_some() && name == conversation_with);
  if let Some(m) = &asked.model {
    plan.model = Some(m.clone());
    plan.origin = Origin::Command;
  } else if let Some((_, m)) = continued {
    plan.model = Some(m.clone());
    plan.origin = Origin::Conversation;
  } else if let Some(m) = &asked.project_model {
    plan.model = Some(m.clone());
    plan.origin = Origin::Project;
  } else if let Some(k) = name.as_ref().and_then(|n| choice.models.get(n)) {
    plan.model = Some(k.model.clone());
    plan.effort = k.effort;
    plan.origin = Origin::Remembered;
  } else {
    plan.origin = Origin::Settings;
  }
  plan
}

/// Loads the provider of a start (see [`plan`]): the one planned, or,
/// when one kept from before cannot be used now (its key is gone, its
/// `key_cmd` fails), the settings' one with a note.
pub fn load(
  asked: &Asked,
  file: &FileConfig,
  choice: &Choice,
) -> Result<(Provider, Plan, StartModel)> {
  let env =
    std::env::var(config::PROVIDER_ENV).is_ok_and(|v| !v.trim().is_empty());
  let overrides = |plan: &Plan| Overrides {
    provider: plan.provider.clone(),
    url: asked.url.clone(),
    model: plan.model.clone(),
    system: asked.system.clone(),
  };
  let first = plan(asked, file, choice, env, true);
  let (provider, plan) = match Provider::load(overrides(&first)) {
    Ok(p) => (p, first),
    Err(e) if first.provider_kept => {
      let mut again = plan(asked, file, choice, env, false);
      let name = first.provider.clone().unwrap_or_default();
      again.notes.insert(
        0,
        format!(
          "{name} cannot be used now ({e:#}); starting with the provider \
           of your settings"
        ),
      );
      (Provider::load(overrides(&again))?, again)
    }
    Err(e) => return Err(e),
  };
  let configured = config::choose_provider(
    file,
    &Overrides {
      provider: plan.provider.clone(),
      url: asked.url.clone(),
      ..Overrides::default()
    },
  )
  .ok()
  .and_then(|s| s.def.model);
  let start = StartModel {
    origin: plan.origin,
    notes: plan.notes.clone(),
    default_provider: config::choose_provider(file, &Overrides::default())
      .ok()
      .map(|s| s.def.name),
    effort_remembered: plan.effort.is_some(),
    configured,
  };
  Ok((provider, plan, start))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn file(text: &str) -> FileConfig {
    config::parse_file_config(text).unwrap()
  }

  const SETTINGS: &str = "default = \"work\"\n\n[providers.work]\nurl = \
    \"http://127.0.0.1:9/v1\"\n\n[providers.home]\nurl = \
    \"http://127.0.0.1:9/v1\"\nmodel = \"small\"\n";

  fn chosen(provider: &str, model: &str) -> Choice {
    let mut c = Choice::default();
    c.reconcile(&file(SETTINGS));
    c.record(provider, model, Some(Effort::High), true);
    c
  }

  fn plan_of(asked: &Asked, choice: &Choice) -> Plan {
    plan(asked, &file(SETTINGS), choice, false, true)
  }

  #[test]
  fn a_new_start_takes_the_provider_and_model_chosen_last() {
    let p = plan_of(&Asked::default(), &chosen("home", "big"));
    assert_eq!(p.provider.as_deref(), Some("home"));
    assert_eq!(p.model.as_deref(), Some("big"));
    assert_eq!(p.effort, Some(Effort::High));
    assert_eq!(p.origin, Origin::Remembered);
    assert!(p.provider_kept);
    // Nothing chosen yet: the settings.
    let p = plan_of(&Asked::default(), &Choice::default());
    assert_eq!((p.provider, p.model), (None, None));
    assert_eq!(p.origin, Origin::Settings);
  }

  #[test]
  fn the_command_line_and_the_project_win_over_the_choice() {
    let choice = chosen("home", "big");
    let asked = Asked {
      model: Some("other".into()),
      ..Asked::default()
    };
    let p = plan_of(&asked, &choice);
    assert_eq!(p.model.as_deref(), Some("other"));
    assert_eq!(p.origin, Origin::Command);
    // A provider on the command line: its own model chosen last (none
    // for `work`), not the other provider's.
    let asked = Asked {
      provider: Some("work".into()),
      ..Asked::default()
    };
    let p = plan_of(&asked, &choice);
    assert_eq!(p.provider.as_deref(), Some("work"));
    assert_eq!(p.model, None);
    assert!(!p.provider_kept);
    // The same provider: its model chosen last.
    let asked = Asked {
      provider: Some("home".into()),
      ..Asked::default()
    };
    assert_eq!(plan_of(&asked, &choice).model.as_deref(), Some("big"));
    // `$CHOOK_PROVIDER` names one.
    let p = plan(&Asked::default(), &file(SETTINGS), &choice, true, true);
    assert_eq!(p.provider, None);
    // The project's model, with the provider chosen last.
    let asked = Asked {
      project_model: Some("proj".into()),
      ..Asked::default()
    };
    let p = plan_of(&asked, &choice);
    assert_eq!(p.provider.as_deref(), Some("home"));
    assert_eq!(p.model.as_deref(), Some("proj"));
    assert_eq!(p.origin, Origin::Project);
  }

  #[test]
  fn a_provider_no_longer_set_up_is_passed_over_with_a_note() {
    let mut choice = chosen("gone", "big");
    choice.settings = Some(Seen::of(&file(SETTINGS)));
    let p = plan_of(&Asked::default(), &choice);
    assert_eq!(p.provider, None);
    assert!(!p.provider_kept);
    assert!(p.notes[0].contains("gone, the provider you chose last"));
  }

  #[test]
  fn a_continued_conversation_brings_its_provider_and_model() {
    let choice = chosen("home", "big");
    let asked = Asked {
      conversation: Some(("work".into(), "m1".into())),
      ..Asked::default()
    };
    let p = plan_of(&asked, &choice);
    assert_eq!(p.provider.as_deref(), Some("work"));
    assert_eq!(p.model.as_deref(), Some("m1"));
    assert_eq!(p.origin, Origin::Conversation);
    // Saved with the wrong provider by an older chook: the model is the
    // one chosen with `home`.
    let asked = Asked {
      conversation: Some(("work".into(), "big".into())),
      ..Asked::default()
    };
    let p = plan_of(&asked, &choice);
    assert_eq!(p.provider.as_deref(), Some("home"));
    assert_eq!(p.model.as_deref(), Some("big"));
    assert_eq!(p.origin, Origin::Conversation);
    assert!(p.notes[0].contains("continuing via home"), "{:?}", p.notes);
    // `-m` holds for it too.
    let asked = Asked {
      model: Some("x".into()),
      conversation: Some(("work".into(), "m1".into())),
      ..Asked::default()
    };
    let p = plan_of(&asked, &choice);
    assert_eq!(p.provider.as_deref(), Some("work"));
    assert_eq!(p.model.as_deref(), Some("x"));
  }

  #[test]
  fn changed_settings_win_over_an_older_choice() {
    let mut choice = chosen("home", "big");
    choice.record("work", "w1", None, true);
    // Nothing changed.
    assert!(!choice.reconcile(&file(SETTINGS)));
    assert_eq!(choice.provider.as_deref(), Some("work"));
    // `home`'s model changed: its choice goes, `work`'s stays.
    let moved = SETTINGS.replace("\"small\"", "\"medium\"");
    assert!(choice.reconcile(&file(&moved)));
    assert!(!choice.models.contains_key("home"));
    assert_eq!(choice.models["work"].model, "w1");
    assert_eq!(choice.provider.as_deref(), Some("work"));
    // A new default: the provider chosen goes.
    let other = moved.replace("default = \"work\"", "default = \"home\"");
    assert!(choice.reconcile(&file(&other)));
    assert_eq!(choice.provider, None);
    assert_eq!(choice.models["work"].model, "w1");
  }

  #[test]
  fn kept_in_a_file_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    remember(dir.path(), "home", "big", None, false).unwrap();
    remember(dir.path(), "work", "w1", Some(Effort::Low), true).unwrap();
    // A provider of the command line is not kept.
    remember(dir.path(), "custom", "c", None, true).unwrap();
    let c = Choice::load(dir.path());
    assert_eq!(c.provider.as_deref(), Some("work"));
    assert_eq!(c.models["home"].model, "big");
    assert!(!c.models["home"].listed);
    assert_eq!(c.models["work"].effort, Some(Effort::Low));
    assert!(!c.models.contains_key("custom"));
    confirm_listed(dir.path(), "home", "big");
    assert!(Choice::load(dir.path()).models["home"].listed);
    forget_model(dir.path(), "home", "other");
    assert!(Choice::load(dir.path()).models.contains_key("home"));
    forget_model(dir.path(), "home", "big");
    assert!(!Choice::load(dir.path()).models.contains_key("home"));
    assert_eq!(c.providers_with("big"), vec!["home".to_string()]);
    // A broken file is no choice.
    std::fs::write(dir.path().join(FILE_NAME), "{").unwrap();
    assert_eq!(Choice::load(dir.path()), Choice::default());
  }
}
