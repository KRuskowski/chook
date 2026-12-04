//! The fix on the "chook did not start" screen, for what the app can
//! fix itself (see app/start_fix.rs): the models of a provider without
//! one, with "Use and remember"; or the providers ready to take over.

use super::*;
use crate::app::{FIX_MODEL_ID, StartProblem};
use crate::view::settings::{field, md_plain, model_chips, problem};

/// The lines of the fix for `p`, `width` wide.
pub fn start_fix(app: &App, p: &StartProblem, width: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let fix = &app.start_fix;
  let mut lines = Vec::new();
  match p {
    StartProblem::NoModel(name) => {
      lines.push(ui::markdown(
        Some("fix".into()),
        &format!(
          "**{} has no default model**, and a session needs one. Choose it \
           here: chook keeps it as {}'s model and starts again.",
          md_plain(name),
          md_plain(name)
        ),
        small_md(theme, c.text, 14.0),
      ));
      let (models, recommended, why) = app.fix_models(name);
      let hint = if models.is_empty() {
        "the model's name"
      } else {
        "type to narrow the list, or a model's name"
      };
      let mut go = ui::icon_button(
        Icon::Check,
        "Use and remember",
        "fix-use",
        Look::Primary,
        theme,
      );
      if let Widget::Button { disabled, .. } = &mut go {
        *disabled = fix.busy;
      }
      lines.push(ui::row(
        8.0,
        34.0,
        vec![field(FIX_MODEL_ID, &fix.model, hint, theme), go],
      ));
      // The list narrows while a name is typed, not once one is picked.
      let typed = fix.model.trim();
      let narrow = if models.iter().any(|m| m == typed) {
        ""
      } else {
        typed
      };
      let matching: Vec<&str> = crate::app::chat_models(&models, narrow)
        .into_iter()
        .filter(|m| *m != typed)
        .collect();
      if models.is_empty() && why.is_none() {
        lines.push(
          Rich::new()
            .spinner(c.text_secondary)
            .add(&format!("asking {name} for its models…"), c.text_secondary)
            .label(12.5),
        );
      }
      lines.extend(model_chips(
        app,
        &matching,
        recommended.as_deref(),
        "fix-model",
        width,
      ));
      if let Some(why) = why {
        lines.push(ui::label(
          &ui::fit(
            &format!("No list to choose from: {why}"),
            FontFace::Sans,
            12.0,
            width,
          ),
          12.0,
          c.text_disabled,
        ));
      }
      let others = app.fix_providers(Some(name));
      if !others.is_empty() {
        lines.push(ui::row(
          8.0,
          34.0,
          vec![
            ui::button(
              "Choose another provider",
              "fix-others",
              Look::Flat,
              theme,
            ),
            ui::spacer(),
          ],
        ));
        if fix.others {
          lines.extend(provider_choices(app, &others));
        }
      }
    }
    StartProblem::Provider(name) => {
      let who = match name {
        Some(n) => format!("The provider {}", md_plain(n)),
        None => "The default provider".to_string(),
      };
      lines.push(ui::markdown(
        Some("fix".into()),
        &format!(
          "**{who} cannot be used.** Choose another one: it becomes the \
           default, and chook starts again."
        ),
        small_md(theme, c.text, 14.0),
      ));
      let others = app.fix_providers(name.as_deref());
      if others.is_empty() {
        lines.push(no_other_provider(app));
      } else {
        lines.extend(provider_choices(app, &others));
      }
    }
    StartProblem::NoProvider => {
      lines.push(ui::markdown(
        Some("fix".into()),
        "**chook found no provider to use.** Choose one: it becomes the \
         default, and chook starts again.",
        small_md(theme, c.text, 14.0),
      ));
      let ready = app.fix_providers(None);
      if ready.is_empty() {
        lines.push(ui::label(
          "No provider is ready (with its key and model): add one in \
           Settings.",
          12.5,
          c.text_secondary,
        ));
      } else {
        lines.extend(provider_choices(app, &ready));
      }
    }
  }
  if fix.busy {
    lines.push(
      Rich::new()
        .spinner(c.text_secondary)
        .add("Saving…", c.text_secondary)
        .label(12.5),
    );
  }
  if let Some(e) = &fix.error {
    lines.push(problem(app, e));
  }
  lines
}

/// The line when no other provider is ready.
fn no_other_provider(app: &App) -> Widget {
  ui::label(
    "No other provider is ready (with its key and model): add one in \
     Settings.",
    12.5,
    app.theme.colors.text_secondary,
  )
}

/// A button per provider that can take over.
fn provider_choices(app: &App, names: &[String]) -> Vec<Widget> {
  let theme = &app.theme;
  let buttons = names
    .iter()
    .take(6)
    .map(|n| {
      let action = format!("fix-provider:{n}");
      let mut b = ui::button(&format!("Use {n}"), &action, Look::Normal, theme);
      if let Widget::Button { disabled, .. } = &mut b {
        *disabled = app.start_fix.busy;
      }
      ui::ease_hover(&mut b, app.hover(&action));
      b
    })
    .collect();
  vec![ui::row(6.0, 34.0, buttons)]
}
