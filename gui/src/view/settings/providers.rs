//! Settings › Providers: "Your providers" (only the user's own: those
//! of the config file and those with a key), each row with its name,
//! address, model, where its key comes from, its status in words, the
//! default to click and Edit, Check, Remove; over the list "Add a
//! provider", which opens a chooser of the user's own server and the
//! services chook knows, and the form of what was picked.

use super::*;
use crate::app::{
  Reach, RowBusy, Tone, chooser_services, listed_providers, service,
  service_title, status_chip, status_detail,
};
use chook_protocol::ConfigReport;

/// Below this width a row's buttons show their icons only.
const ROOMY: f32 = 560.0;

/// Where a key comes from, in words, and its colour.
fn key_words(p: &ProviderReport, theme: &Theme) -> (String, Color) {
  let c = &theme.colors;
  let color = if !p.key.needed {
    c.text_secondary
  } else if !p.key.available {
    c.warning
  } else {
    c.text_secondary
  };
  let words = if crate::app::signs_in_with_ant(p) {
    "key from your ant sign-in".to_string()
  } else {
    crate::app::provider_key_text(p)
  };
  (words, color)
}

/// An address as the list shows it: without `https://`, the host first.
pub fn short_address(url: &str) -> String {
  let rest = url.split_once("://").map_or(url, |(_, r)| r);
  rest.trim_end_matches('/').to_string()
}

/// The colour of a tone.
fn tone_color(tone: Tone, theme: &Theme) -> Color {
  let c = &theme.colors;
  match tone {
    Tone::Good => c.success,
    Tone::Bad => c.error,
    Tone::Warn => c.warning,
    Tone::Quiet | Tone::Busy => c.text_secondary,
  }
}

/// The width a chip with `text` takes.
fn chip_width(text: &str) -> f32 {
  gloomy_core::fonts::measure(FontFace::Sans, 12.0, text).ceil() + 34.0
}

/// A status chip: a dot (or a spinner) and the words, tinted.
fn status_pill(text: &str, tone: Tone, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let color = tone_color(tone, theme);
  let words = if tone == Tone::Busy {
    Rich::new().spinner(color).add(text, c.text)
  } else {
    let dot = match tone {
      Tone::Good => Icon::CircleCheck,
      Tone::Bad => Icon::CircleX,
      Tone::Warn => Icon::CircleAlert,
      _ => Icon::Circle,
    };
    Rich::new().icon(dot, color).add(text, c.text)
  };
  let mut pill = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Center,
      justify_content: Justify::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(mix(c.surface, color, 0.12))
      .with_radius(11.0)
      .with_border(mix(c.border, color, 0.45), 1.0),
    vec![words.label(12.0)],
  );
  if let Widget::Container { width, height, .. } = &mut pill {
    *width = Some(chip_width(text));
    *height = Some(22.0);
  }
  ui::set_flex(&mut pill, 0.0);
  pill
}

/// A row's button: its icon and word, or the icon alone when narrow.
fn row_button(
  app: &App,
  icon: Icon,
  text: &str,
  action: &str,
  roomy: bool,
) -> Widget {
  let theme = &app.theme;
  let label = if roomy {
    ui::with_icon(icon, text)
  } else {
    ui::with_icon(icon, "")
  };
  let w = if roomy {
    ui::button_width(&label) - 8.0
  } else {
    32.0
  };
  let mut b = ui::button_sized(&label, action, Look::Flat, theme, w, 30.0);
  ui::ease_hover(&mut b, app.hover(action));
  b
}

/// The width of a row's buttons: Edit, Check, Remove.
fn buttons_width(roomy: bool) -> f32 {
  let words = [
    (Icon::Pencil, "Edit"),
    (Icon::RefreshCw, "Check"),
    (Icon::Trash2, "Remove"),
  ];
  words
    .iter()
    .map(|(i, t)| {
      if roomy {
        ui::button_width(&ui::with_icon(*i, t)) - 8.0
      } else {
        32.0
      }
    })
    .sum::<f32>()
    + 2.0 * 4.0
}

/// One of the user's providers: the default to click, its name (and
/// the service it is), its address, model and key, its status, and
/// Edit, Check, Remove; greyed with what runs while a change of it does.
fn provider_row(app: &App, p: &ProviderReport, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let v = app.settings_view.as_ref();
  let busy: Option<&RowBusy> = v.and_then(|v| v.busy.get(&p.name));
  let roomy = width >= ROOMY;
  let name = &p.name;
  // The default: a radio to click.
  let (mark, mark_color) = if p.default {
    (Icon::CircleCheck, c.primary)
  } else if crate::app::provider_has_key(p) {
    (Icon::Circle, c.text_secondary)
  } else {
    (Icon::Circle, c.text_disabled)
  };
  let action = format!("cfg-default:{name}");
  let mut radio = ui::button_sized(
    &ui::with_icon(mark, ""),
    &action,
    Look::Flat,
    theme,
    30.0,
    30.0,
  );
  if let Widget::Button {
    style, disabled, ..
  } = &mut radio
  {
    style.text_color = mark_color;
    style.disabled = BoxStyle::fill(with_alpha(c.background, 0.0));
    // Without a model, a click asks for it first.
    *disabled = busy.is_some() || p.default || !crate::app::provider_has_key(p);
  }
  if !p.default {
    ui::ease_hover(&mut radio, app.hover(&action));
  }
  // The status.
  let reach: Option<&Reach> = app.provider_reach(name);
  let (chip_text, tone) = status_chip(p, reach);
  let chip = status_pill(&chip_text, tone, theme);
  // What can be done, or what runs.
  let right_w = buttons_width(roomy);
  let right: Vec<Widget> = match busy {
    Some(b) => {
      let mut w = Rich::new()
        .spinner(c.text_secondary)
        .add(&b.what, c.text_secondary)
        .label(12.5);
      w = sized(w, right_w);
      vec![w]
    }
    None => {
      let mut out = vec![row_button(
        app,
        Icon::Pencil,
        "Edit",
        &format!("cfg-edit:{name}"),
        roomy,
      )];
      if crate::app::provider_has_key(p) {
        out.push(row_button(
          app,
          Icon::RefreshCw,
          "Check",
          &format!("cfg-check:{name}"),
          roomy,
        ));
      } else {
        let w = if roomy {
          ui::button_width(&ui::with_icon(Icon::RefreshCw, "Check")) - 8.0
        } else {
          32.0
        };
        out.push(sized(ui::label("", 12.0, c.text), w));
      }
      out.push(row_button(
        app,
        Icon::Trash2,
        "Remove",
        &format!("cfg-remove:{name}"),
        roomy,
      ));
      out
    }
  };
  // Name, then address · model · key.
  let col_w =
    (width - 30.0 - chip_width(&chip_text) - right_w - 3.0 * 10.0).max(120.0);
  let name_color = if busy.is_some() {
    c.text_secondary
  } else {
    c.text
  };
  let mut title = Rich::new().bold(name, name_color);
  if let Some(t) = service_title(p) {
    title = title.add(&format!("  {t}"), c.text_secondary);
  }
  if p.default {
    title = title.add("  · default", c.primary);
  }
  let (words, _) = key_words(p, theme);
  let model = p.model.clone().unwrap_or_else(|| "no model yet".into());
  let address = short_address(&p.url);
  let line = format!("{address}  ·  {model}");
  let mut col = vec![
    sized(title.label(14.0), col_w),
    sized(
      ui::label(
        &ui::fit(&line, FontFace::Sans, 12.0, col_w),
        12.0,
        c.text_secondary,
      ),
      col_w,
    ),
    sized(
      Rich::new()
        .icon(Icon::Lock, c.text_disabled)
        .add(
          &ui::fit(&words, FontFace::Sans, 12.0, col_w - 20.0),
          c.text_secondary,
        )
        .label(12.0),
      col_w,
    ),
  ];
  let error = v.and_then(|v| v.errors.get(&format!("row:{name}")));
  let detail = match (error, busy) {
    (Some(e), _) => Some((e.clone(), c.error)),
    (None, Some(b)) if b.waited >= STILL_WAITING => {
      Some((still_waiting(b.waited), c.text_secondary))
    }
    _ => status_detail(p, reach).map(|d| (d, tone_color(tone, theme))),
  };
  if let Some((text, color)) = detail {
    let mut md =
      ui::markdown(None, &md_plain(&text), small_md(theme, color, 12.0));
    if let Widget::Markdown { width, .. } = &mut md {
      *width = Some(col_w);
    }
    ui::set_flex(&mut md, 0.0);
    col.push(md);
  }
  let mut column = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 3.0,
      align_items: Align::Start,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    col,
  );
  if let Widget::Container { width, .. } = &mut column {
    *width = Some(col_w);
  }
  ui::set_flex(&mut column, 0.0);
  let mut pieces = vec![radio, column, ui::spacer(), chip];
  let mut buttons = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 4.0,
      align_items: Align::Center,
      justify_content: Justify::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    right,
  );
  if let Widget::Container { width, .. } = &mut buttons {
    *width = Some(right_w);
  }
  ui::set_flex(&mut buttons, 0.0);
  pieces.push(buttons);
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 10.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    pieces,
  );
  if let Widget::Container { width: w, .. } = &mut row {
    *w = Some(width);
  }
  ui::set_id(&mut row, &format!("provider-row:{name}"));
  row
}

/// The question before a provider is removed, under its row.
fn remove_strip(app: &App, p: &ProviderReport, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let elsewhere = matches!(p.key.kind.as_str(), "env" | "file" | "command");
  let mut text = format!(
    "Remove **{}**? Its section in your config file and the key chook \
     keeps for it are deleted.",
    md_plain(&p.name)
  );
  if p.builtin && elsewhere {
    text.push_str(&format!(
      " Its key from elsewhere ({}) stays, so it stays in the list as \
       chook ships it.",
      md_plain(&crate::app::provider_key_text(p))
    ));
  }
  let mut words = ui::markdown(None, &text, small_md(theme, c.text, 12.5));
  ui::set_flex(&mut words, 1.0);
  let yes = format!("cfg-remove-yes:{}", p.name);
  let mut w = card(
    BoxStyle::fill(mix(c.surface, c.error, 0.08))
      .with_radius(8.0)
      .with_border(mix(c.border, c.error, 0.5), 1.0),
    vec![
      words,
      ui::row(
        8.0,
        32.0,
        vec![
          ui::spacer(),
          ui::button("Keep it", "cfg-remove-no", Look::Flat, theme),
          ui::icon_button(Icon::Trash2, "Remove", &yes, Look::Danger, theme),
        ],
      ),
    ],
  );
  if let Widget::Container { width: cw, .. } = &mut w {
    *cw = Some(width);
  }
  w
}

/// The masked key field with its Paste button.
fn key_row(app: &App, form: &LoginForm, width: f32) -> Widget {
  let theme = &app.theme;
  let text = "Paste";
  let mut paste = small_button(text, "cfg-key-paste", Look::Normal, theme);
  ui::ease_hover(&mut paste, app.hover("cfg-key-paste"));
  let room = width - ui::button_width(text) - 2.0;
  ui::row(8.0, 34.0, vec![key_field(app, form, room), paste])
}

/// The masked key field: dots for what was typed, never the key.
fn key_field(app: &App, form: &LoginForm, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let focused = app.interaction.focused_id.as_deref() == Some(SET_KEY_ID);
  let n = form.key.chars().count();
  let text = if n == 0 {
    Rich::new().add(
      "Paste the API key (Ctrl+V); it is never shown",
      c.text_disabled,
    )
  } else {
    let caret = if focused { "|" } else { "" };
    Rich::new()
      .add(&"•".repeat(n.min(48)), c.text)
      .add(caret, c.primary)
      .add(&format!("   {n} characters"), c.text_disabled)
  };
  let border = if focused { c.primary } else { c.border };
  let mut label = text.label(13.5);
  if let Widget::Label { x, y, .. } = &mut label {
    *x = 9.0;
    *y = 8.0;
  }
  let mut boxed = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(c.surface)
      .with_radius(6.0)
      .with_border(border, 1.0),
    vec![ui::hotspot("cfg-key", 0.0, 0.0, width, 34.0, theme), label],
  );
  if let Widget::Container {
    width: w,
    height: h,
    ..
  } = &mut boxed
  {
    *w = Some(width);
    *h = Some(34.0);
  }
  boxed
}

/// The button that uses the `ant` sign-in for Claude.
fn ant_button(app: &App) -> Widget {
  let action = "cfg-ant:anthropic";
  let mut b = ui::icon_button(
    Icon::Sparkles,
    "Use my ant sign-in",
    action,
    Look::Normal,
    &app.theme,
  );
  ui::ease_hover(&mut b, app.hover(action));
  b
}

/// The form that adds the user's own server, a service picked in the
/// chooser, or takes a new key for a provider of the list.
fn login_card(app: &App, form: &LoginForm, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 26.0;
  let known = app
    .config
    .report
    .as_ref()
    .and_then(|r| r.providers.iter().find(|p| p.name == form.provider));
  let title_of = |name: &str| {
    service(name).map_or(name.to_string(), |s| {
      if s.name == "anthropic" {
        "Anthropic (Claude)".to_string()
      } else {
        s.title.to_string()
      }
    })
  };
  let (icon, title) = if form.new {
    (
      Icon::Globe,
      "Your own server or gateway (OpenAI-compatible)".to_string(),
    )
  } else if form.service {
    (Icon::Sparkles, format!("Add {}", title_of(&form.provider)))
  } else {
    (Icon::Lock, format!("A new key for {}", form.provider))
  };
  let mut lines = vec![
    Rich::new()
      .icon(icon, pal().khaki)
      .bold(&title, c.text)
      .label(14.0),
  ];
  let labelled = |name: &str, w: Widget| -> Widget {
    ui::row(
      10.0,
      34.0,
      vec![sized(ui::label(name, 12.5, c.text_secondary), 84.0), w],
    )
  };
  if form.new {
    lines.push(labelled(
      "Name",
      field(
        SET_NAME_ID,
        &form.provider,
        "a short name, e.g. work",
        theme,
      ),
    ));
  }
  if form.new || form.keyless {
    lines.push(labelled(
      "Address",
      field(SET_URL_ID, &form.url, "https://llm.example.com/v1", theme),
    ));
  }
  if !form.keyless {
    lines.push(labelled("API key", key_row(app, form, inner - 110.0)));
  }
  let needs_model =
    form.new || form.keyless || known.is_some_and(|p| p.model.is_none());
  if needs_model {
    lines.push(labelled(
      "Model",
      field(
        SET_LOGIN_MODEL_ID,
        &form.model,
        "its default model (optional)",
        theme,
      ),
    ));
  }
  let note = if form.keyless {
    "Needs no key. chook asks the server for its models when a session \
     starts; it has to run then."
  } else if form.new {
    "chook tries the key with the server's list of models and keeps it in \
     your keyring (or a file only you can read). A local server without a \
     key: leave the key empty."
  } else {
    "chook tries the key with the provider and keeps it in your keyring \
     (or a file only you can read); the config file never gets it."
  };
  lines.push(ui::markdown(
    None,
    note,
    small_md(theme, c.text_secondary, 12.0),
  ));
  if form.provider == "anthropic" && form.service {
    lines.push(ui::row(
      8.0,
      34.0,
      vec![
        ui::label(
          "Or, signed in with Anthropic's ant tool:",
          12.5,
          c.text_secondary,
        ),
        ant_button(app),
      ],
    ));
  }
  if form.busy && form.waited >= STILL_WAITING {
    lines.push(waiting_note(app, form.waited));
  }
  if let Some(e) = &form.error {
    lines.push(problem(app, e));
  }
  let go = if form.busy {
    let what = if form.keyless {
      "Adding…"
    } else {
      "Checking the key…"
    };
    ui::with_icon(Sign::Spinner, what)
  } else if form.new || form.service {
    let what = if form.keyless { "Add" } else { "Check and add" };
    ui::with_icon(Icon::Check, what)
  } else {
    ui::with_icon(Icon::Check, "Check and keep")
  };
  let mut go = ui::button(&go, "cfg-login-go", Look::Primary, theme);
  if let Widget::Button { disabled, .. } = &mut go {
    *disabled = form.busy;
  }
  let mut buttons = Vec::new();
  if form.new || form.service {
    let (mark, look) = if form.default {
      (Icon::CircleCheck, Look::Selected)
    } else {
      (Icon::Circle, Look::Flat)
    };
    buttons.push(ui::icon_button(
      mark,
      "Make it the default",
      "cfg-login-default",
      look,
      theme,
    ));
  }
  buttons.push(ui::spacer());
  buttons.push(ui::button("Cancel", "cfg-login-cancel", Look::Flat, theme));
  buttons.push(go);
  lines.push(ui::row(8.0, 34.0, buttons));
  let mut w = card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(mix(c.border, c.primary, 0.35), 1.0),
    lines,
  );
  ui::set_id(&mut w, LOGIN_CARD_ID);
  w
}

/// The form that changes a provider, under its row: its address (one
/// of the config file's own), its model (from the models it listed when
/// last asked), a new key.
fn edit_card(app: &App, e: &EditForm, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = app
    .config
    .report
    .as_ref()
    .and_then(|r| r.providers.iter().find(|p| p.name == e.provider));
  let mut lines = vec![
    Rich::new()
      .icon(Icon::Pencil, pal().khaki)
      .bold(&format!("Change {}", e.provider), c.text)
      .label(14.0),
  ];
  if e.then_default {
    lines.push(ui::markdown(
      Some("then-default".into()),
      &format!(
        "**Choose {}'s model first**: a session needs one. Once it is \
         saved, {} is the default.",
        md_plain(&e.provider),
        md_plain(&e.provider)
      ),
      small_md(theme, c.text, 13.0),
    ));
  }
  let labelled = |name: &str, w: Widget| -> Widget {
    ui::row(
      10.0,
      34.0,
      vec![sized(ui::label(name, 12.5, c.text_secondary), 84.0), w],
    )
  };
  if e.own {
    lines.push(labelled(
      "Address",
      field(SET_EDIT_URL_ID, &e.url, "https://llm.example.com/v1", theme),
    ));
  } else {
    let url = ui::fit(&e.url, FontFace::Sans, 12.5, width - 200.0);
    lines.push(labelled(
      "Address",
      Rich::new()
        .add(&url, c.text)
        .add("  built in", c.text_disabled)
        .label(12.5),
    ));
  }
  lines.push(labelled(
    "Model",
    field(SET_EDIT_MODEL_ID, &e.model, "its default model", theme),
  ));
  if e.models.is_empty() {
    lines.push(ui::label(
      "Check on its row lists its models to pick from.",
      12.0,
      c.text_disabled,
    ));
  } else {
    // The list narrows once something else than its model is typed.
    let saved = p.and_then(|p| p.model.as_deref()).unwrap_or("");
    let typed = if e.model.trim() == saved {
      ""
    } else {
      e.model.trim()
    };
    let models: Vec<&str> = chat_models(&e.models, typed)
      .into_iter()
      .filter(|m| *m != e.model.trim())
      .collect();
    lines.extend(model_chips(
      app,
      &models,
      e.recommended.as_deref(),
      "cfg-edit-model",
      width,
    ));
  }
  let (words, color) = match p {
    Some(p) => key_words(p, theme),
    None => ("no key yet".to_string(), c.text_disabled),
  };
  let needed = p.is_none_or(|p| p.key.needed);
  let mut key_line = vec![
    sized(ui::label("Key", 12.5, c.text_secondary), 84.0),
    ui::label(&ui::fit(&words, FontFace::Sans, 12.5, 220.0), 12.5, color),
    ui::spacer(),
  ];
  if needed {
    key_line.push(ui::icon_button(
      Icon::Lock,
      "New key…",
      "cfg-edit-key",
      Look::Normal,
      theme,
    ));
  }
  let ant = p.is_some_and(crate::app::signs_in_with_ant);
  if e.provider == "anthropic" && !ant {
    key_line.push(ant_button(app));
  }
  lines.push(ui::row(10.0, 34.0, key_line));
  if ant {
    // The command it has stays as written: no button that would write
    // another one.
    lines.push(
      Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add(
          &format!("{} signs in with your ant sign-in", e.provider),
          c.text_secondary,
        )
        .label(12.5),
    );
  }
  let refused = app
    .settings_view
    .as_ref()
    .and_then(|v| v.errors.get("edit"));
  if let Some(why) = refused {
    lines.push(problem(app, why));
  }
  lines.push(ui::row(
    8.0,
    34.0,
    vec![
      ui::spacer(),
      ui::button("Cancel", "cfg-edit-cancel", Look::Flat, theme),
      ui::icon_button(
        Icon::Check,
        if e.then_default {
          "Save and make default"
        } else {
          "Save"
        },
        "cfg-edit-save",
        Look::Primary,
        theme,
      ),
    ],
  ));
  let mut w = card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(mix(c.border, c.primary, 0.35), 1.0),
    lines,
  );
  ui::set_id(&mut w, LOGIN_CARD_ID);
  w
}

/// What a login or a new provider came to: the models the provider
/// lists, its model to choose when it has none, Done.
fn added_card(app: &App, added: &Added, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = app
    .config
    .report
    .as_ref()
    .and_then(|r| r.providers.iter().find(|p| p.name == added.provider));
  let model = p.and_then(|p| p.model.clone());
  let mut lines = vec![
    Rich::new()
      .icon(Icon::CircleCheck, c.success)
      .bold(&added.headline(), c.text)
      .label(14.0),
  ];
  match &model {
    Some(m) => lines.push(
      Rich::new()
        .add("Model  ", c.text_secondary)
        .bold(m, c.text)
        .label(12.5),
    ),
    None => {
      lines.push(ui::markdown(
        None,
        &format!(
          "{} has no default model yet, and a session needs one. Choose \
           it here:",
          md_plain(&added.provider)
        ),
        small_md(theme, c.text_secondary, 12.5),
      ));
      let hint = if added.models.is_empty() {
        "the model's name"
      } else {
        "type to narrow the list, or a model's name"
      };
      lines.push(ui::row(
        8.0,
        34.0,
        vec![
          field(SET_ADDED_MODEL_ID, &added.filter, hint, theme),
          ui::button("Use it", "cfg-added-save", Look::Normal, theme),
        ],
      ));
      let matching = added.matching();
      lines.extend(model_chips(
        app,
        &matching,
        added.recommended.as_deref(),
        "cfg-added-model",
        width,
      ));
    }
  }
  if let Some(e) = app
    .settings_view
    .as_ref()
    .and_then(|v| v.errors.get("added"))
  {
    lines.push(problem(app, e));
  }
  let mut buttons = Vec::new();
  if p.is_some_and(|p| p.default) {
    buttons.push(
      Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add("New sessions use ", c.text_secondary)
        .bold(&added.provider, c.text)
        .label(12.5),
    );
  } else if model.is_some() {
    buttons.push(
      Rich::new()
        .add("Click its circle to make it the default.", c.text_secondary)
        .label(12.5),
    );
  } else if added.make_default {
    buttons.push(
      Rich::new()
        .add(
          "New sessions use it once its model is chosen.",
          c.text_secondary,
        )
        .label(12.5),
    );
  }
  buttons.push(ui::spacer());
  // Adding a provider ends with its model chosen: a session needs one.
  let mut done = ui::button("Done", "cfg-added-done", Look::Flat, theme);
  if let Widget::Button { disabled, .. } = &mut done {
    *disabled = model.is_none();
  }
  buttons.push(done);
  lines.push(ui::row(8.0, 34.0, buttons));
  let mut w = card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(mix(c.border, c.success, 0.45), 1.0),
    lines,
  );
  ui::set_id(&mut w, LOGIN_CARD_ID);
  w
}

/// A tile of the chooser: a title and a line under it, the whole tile
/// a button.
fn tile(
  app: &App,
  icon: Icon,
  title: &str,
  blurb: &str,
  action: &str,
  w: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let h = 54.0;
  let focused =
    app.settings_view.as_ref().and_then(|v| v.focus.as_deref()) == Some(action);
  let border = if focused {
    (c.primary, 2.0)
  } else {
    (c.border, 1.0)
  };
  let mut spot = ui::hotspot(action, 0.0, 0.0, w, h, theme);
  if let Widget::Button { style, .. } = &mut spot {
    style.hover = BoxStyle::fill(c.hover).with_radius(8.0);
    style.active = style.hover.clone();
  }
  ui::ease_hover(&mut spot, app.hover(action));
  let mut name = Rich::new()
    .icon(icon, pal().khaki)
    .bold(title, c.text)
    .label(13.5);
  if let Widget::Label { x, y, .. } = &mut name {
    *x = 12.0;
    *y = 9.0;
  }
  let mut line = ui::label(
    &ui::fit(blurb, FontFace::Sans, 12.0, w - 24.0),
    12.0,
    c.text_secondary,
  );
  if let Widget::Label { x, y, .. } = &mut line {
    *x = 12.0;
    *y = 31.0;
  }
  let mut boxed = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(c.background)
      .with_radius(8.0)
      .with_border(border.0, border.1),
    vec![spot, name, line],
  );
  if let Widget::Container {
    width,
    height,
    flex,
    ..
  } = &mut boxed
  {
    *width = Some(w);
    *height = Some(h);
    *flex = 0.0;
  }
  boxed
}

/// "Add a provider": the user's own server, or one of the services
/// chook knows that is not in the list yet.
fn chooser(app: &App, report: &ConfigReport, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  // A card's padding (12) and margin (4) each side.
  let inner = width - 32.0;
  let mut close =
    ui::icon_button(Icon::X, "", "cfg-add-close", Look::Flat, theme);
  ui::ease_hover(&mut close, app.hover("cfg-add-close"));
  let mut lines = vec![ui::row(
    8.0,
    30.0,
    vec![
      Rich::new()
        .icon(Icon::Plus, pal().khaki)
        .bold("Add a provider", c.text)
        .label(14.0),
      ui::spacer(),
      close,
    ],
  )];
  lines.push(tile(
    app,
    Icon::Globe,
    "Your own server or gateway",
    "Any OpenAI-compatible address (a company gateway, LiteLLM, vLLM, LM \
     Studio): name, address, key",
    "cfg-add-own",
    inner,
  ));
  let services = chooser_services(report);
  if !services.is_empty() {
    lines.push(ui::label(
      "Services chook knows: pick one, then paste its key",
      12.5,
      c.text_secondary,
    ));
    let cols = if inner >= 520.0 {
      3
    } else if inner >= 330.0 {
      2
    } else {
      1
    };
    let gap = 8.0;
    let w = ((inner - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    for chunk in services.chunks(cols) {
      let tiles = chunk
        .iter()
        .map(|p| {
          let (title, blurb) = match service(&p.name) {
            Some(s) => (s.title.to_string(), s.blurb.to_string()),
            None => (p.name.clone(), "API key".to_string()),
          };
          let icon = if p.key.needed {
            Icon::Sparkles
          } else {
            Icon::Cpu
          };
          let action = format!("cfg-add-service:{}", p.name);
          tile(app, icon, &title, &blurb, &action, w)
        })
        .collect();
      lines.push(ui::row(gap, 54.0, tiles));
    }
  }
  let mut w = card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(mix(c.border, c.primary, 0.35), 1.0),
    lines,
  );
  ui::set_id(&mut w, LOGIN_CARD_ID);
  w
}

/// The keys' ring on the button that has them.
fn mark_focus(w: &mut Widget, focus: &str, color: Color) {
  match w {
    Widget::Button { action, style, .. } if action == focus => {
      style.idle = style.idle.clone().with_border(color, 2.0);
      style.hover = style.hover.clone().with_border(color, 2.0);
      style.disabled = style.disabled.clone().with_border(color, 2.0);
    }
    Widget::Container { children, .. } => {
      for c in children {
        mark_focus(c, focus, color);
      }
    }
    _ => {}
  }
}

/// The providers' part of the view: the heading with Add a provider,
/// the chooser or the form of what was picked right under it (in view
/// at once, however long the list), then the list.
pub(super) fn providers(app: &App, width: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut out = Vec::new();
  let Some(report) = &app.config.report else {
    return out;
  };
  let Some(v) = &app.settings_view else {
    return out;
  };
  let mine = listed_providers(report);
  if let Some(why) = app.provider_missing() {
    let hint = if mine.is_empty() {
      "Add one: your own server, or a service with its API key."
    } else {
      "Give one of yours a key (Edit), or add another."
    };
    out.push(callout(
      app,
      Icon::TriangleAlert,
      "No provider can answer yet",
      &format!("{}. {hint}", why.trim_end_matches('.')),
      width,
      Vec::new(),
    ));
  }
  let look = if mine.is_empty() || v.chooser {
    Look::Normal
  } else {
    Look::Flat
  };
  let mut add =
    ui::icon_button(Icon::Plus, "Add a provider", "cfg-add", look, theme);
  ui::ease_hover(&mut add, app.hover("cfg-add"));
  let mut heading = ui::row(
    8.0,
    34.0,
    vec![
      Rich::new().bold("Your providers", c.text).label(15.0),
      ui::spacer(),
      add,
    ],
  );
  // Its button ends where the cards below end (their margin is 4).
  if let Widget::Container { width: w, .. } = &mut heading {
    *w = Some(width - 4.0);
  }
  out.push(heading);
  let mut about = Rich::new();
  match mine.iter().find(|p| p.default) {
    Some(d) => {
      about = about
        .add("New sessions use ", c.text_secondary)
        .bold(&d.name, c.text)
        .add(". Click another circle to change it.", c.text_secondary);
    }
    None if !mine.is_empty() => {
      about = about.add(
        "Click a circle to choose the provider new sessions use.",
        c.text_secondary,
      );
    }
    None => {}
  }
  out.push(about.label(12.5));
  let form = v.login.as_ref();
  if v.chooser {
    out.push(chooser(app, report, width));
  }
  if let Some(f) = form
    && (f.new || f.service)
  {
    out.push(login_card(app, f, width));
  }
  if let Some(a) = &v.added
    && !mine.iter().any(|p| p.name == a.provider)
  {
    out.push(added_card(app, a, width));
  }
  if let Some(note) = &v.note {
    out.push(
      Rich::new()
        .icon(Icon::Check, c.success)
        .add(note, c.text_secondary)
        .label(12.5),
    );
  }
  for key in ["providers", "login"] {
    if let Some(e) = v.errors.get(key) {
      out.push(problem(app, e));
    }
  }
  // A refusal of a provider whose row is gone.
  for (key, e) in &v.errors {
    let gone = key
      .strip_prefix("row:")
      .is_some_and(|n| !mine.iter().any(|p| p.name == n));
    if gone {
      out.push(problem(app, e));
    }
  }
  // A card's padding (12) and margin (4) each side.
  let inner = width - 32.0;
  let mut rows = Vec::new();
  if mine.is_empty() {
    rows.push(ui::label(
      "None yet. Add a provider above.",
      13.0,
      c.text_secondary,
    ));
  }
  for (i, p) in mine.iter().enumerate() {
    if i > 0 {
      rows.push(divider(theme, inner));
    }
    rows.push(provider_row(app, p, inner));
    if v.remove.as_deref() == Some(p.name.as_str()) {
      rows.push(remove_strip(app, p, inner));
    }
    if let Some(e) = v.edit.as_ref().filter(|e| e.provider == p.name) {
      rows.push(edit_card(app, e, inner));
    }
    if let Some(f) = form
      && !f.new
      && !f.service
      && f.provider == p.name
    {
      rows.push(login_card(app, f, inner));
    }
    if let Some(a) = v.added.as_ref().filter(|a| a.provider == p.name) {
      rows.push(added_card(app, a, inner));
    }
  }
  out.push(card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    rows,
  ));
  out.push(ui::label(
    "Keys: Tab moves between the buttons, Enter presses one, Esc closes a \
     form.",
    11.5,
    c.text_disabled,
  ));
  if let Some(focus) = &v.focus
    && app.interaction.focused_id.is_none()
  {
    for w in &mut out {
      mark_focus(w, focus, c.primary);
    }
  }
  out
}
