//! The Settings view, in place of the start screen or the session: a
//! header with the search box, a rail of sections on the left and the
//! section's rows on the right, each with what it does in plain words
//! and its control (on/off, a choice, a number, a text field).

use super::*;
use crate::app::{
  Added, Control, EditForm, LOGIN_CARD_ID, LoginForm, Row, SET_ADDED_MODEL_ID,
  SET_EDIT_MODEL_ID, SET_EDIT_URL_ID, SET_KEY_ID, SET_LOGIN_MODEL_ID,
  SET_MODEL_ID, SET_NAME_ID, SET_NETCMD_ID, SET_SEARCH_ID, SET_URL_ID,
  STILL_WAITING, Section, chat_models, still_waiting,
};
use chook_protocol::ProviderReport;

/// The id of the scrolling content.
pub const CONTENT_ID: &str = "settings-content";

/// The rail's width.
const RAIL: f32 = 214.0;

/// The width of the content column.
fn content_width(app: &App) -> f32 {
  (app.size.x - RAIL - 72.0).clamp(300.0, 700.0)
}

/// A one-line text field.
fn field(id: &str, value: &str, placeholder: &str, theme: &Theme) -> Widget {
  let mut w = Widget::text_area(id);
  if let Widget::TextArea {
    placeholder: p,
    max_lines,
    style,
    flex,
    value: v,
    clear_on_submit,
    ..
  } = &mut w
  {
    *p = placeholder.into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 7.0;
    *flex = 1.0;
    *v = value.into();
    *clear_on_submit = false;
  }
  w
}

/// A button `width` wide and 28 high.
fn small_button(text: &str, action: &str, look: Look, theme: &Theme) -> Widget {
  let w = ui::button_width(text) - 6.0;
  ui::button_sized(text, action, look, theme, w, 28.0)
}

/// Options side by side; the current one selected.
fn segmented(
  app: &App,
  key: &str,
  current: &str,
  options: &[(&str, &str)],
) -> Widget {
  let theme = &app.theme;
  let buttons = options
    .iter()
    .map(|(value, label)| {
      let action = format!("cfg-set:{key}:{value}");
      let look = if *value == current {
        Look::Selected
      } else {
        Look::Flat
      };
      let mut b = small_button(label, &action, look, theme);
      if look == Look::Flat {
        ui::ease_hover(&mut b, app.hover(&action));
      }
      b
    })
    .collect();
  let c = &theme.colors;
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 2.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    2.0,
    BoxStyle::fill(c.surface)
      .with_radius(8.0)
      .with_border(c.border, 1.0),
    buttons,
  );
  ui::set_flex(&mut row, 0.0);
  row
}

/// A number between − and +, centred like the buttons' text.
fn value_chip(text: &str, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let mut b = ui::button_sized(text, "", Look::Flat, theme, 52.0, 28.0);
  if let Widget::Button {
    disabled,
    style,
    font,
    ..
  } = &mut b
  {
    *disabled = true;
    style.disabled = BoxStyle::fill(with_alpha(c.background, 0.0));
    style.text_color = c.text;
    *font = Some("bold".into());
  }
  b
}

/// The control of `row`.
fn control(app: &App, row: &Row) -> Widget {
  let theme = &app.theme;
  let key = row.key;
  let on_off = [("true", "on"), ("false", "off")];
  match (row.control, key) {
    (Control::Switch, "app.motion") => {
      let now = if app.settings.reduced_motion {
        "true"
      } else {
        "false"
      };
      segmented(app, key, now, &on_off)
    }
    (Control::Switch, "app.sidebar") => {
      let now = if app.settings.sidebar {
        "true"
      } else {
        "false"
      };
      segmented(app, key, now, &[("true", "shown"), ("false", "hidden")])
    }
    (Control::Switch, _) => {
      segmented(app, key, &app.config_value(key), &on_off)
    }
    (Control::Choice, _) => {
      let now = match key {
        "app.theme" => app.settings.theme.name().to_string(),
        "app.tabs" => app.settings.tabs.name().to_string(),
        "run.network" => app.network_choice(),
        _ if app.config_is_set(key) => app.config_value(key),
        // Unset: the "default" choice ("" when it has one).
        _ => {
          let d = app.config_value(key);
          if crate::app::settings_choices(key)
            .iter()
            .any(|(v, _)| v.is_empty())
          {
            String::new()
          } else {
            d
          }
        }
      };
      segmented(app, key, &now, &crate::app::settings_choices(key))
    }
    (
      Control::Stepper,
      "app.zoom" | "app.code_size" | "app.conversation_size",
    ) => size_stepper(app, key),
    (Control::Stepper, _) => {
      let now = app.config_value(key);
      let shown = match key {
        "context.threshold" => {
          let v: f64 = now.parse().unwrap_or(0.8);
          format!("{} %", (v * 100.0).round())
        }
        "run.timeout" | "run.max_timeout" => {
          let s: u64 = now.parse().unwrap_or(0);
          if s >= 60 && s.is_multiple_of(60) {
            format!("{} min", s / 60)
          } else {
            format!("{s} s")
          }
        }
        "agent.max_rounds" if now == "0" => "no limit".to_string(),
        // A chook that does not report it yet: its default.
        "agent.max_rounds" if now.is_empty() => "200".to_string(),
        _ => now,
      };
      let mut row = ui::row(
        4.0,
        30.0,
        vec![
          small_button(
            &ui::with_icon(Icon::Minus, ""),
            &format!("cfg-step:{key}:down"),
            Look::Normal,
            theme,
          ),
          value_chip(&shown, theme),
          small_button(
            &ui::with_icon(Icon::Plus, ""),
            &format!("cfg-step:{key}:up"),
            Look::Normal,
            theme,
          ),
        ],
      );
      if let Widget::Container { width, .. } = &mut row {
        *width = Some(130.0);
      }
      row
    }
    (Control::Text, _) => {
      let saved = app
        .default_provider()
        .and_then(|p| p.model.clone())
        .unwrap_or_default();
      let value = app
        .settings_view
        .as_ref()
        .and_then(|v| v.model_text.clone())
        .unwrap_or(saved);
      let mut r = ui::container(
        Layout {
          direction: Direction::Row,
          spacing: 6.0,
          align_items: Align::End,
          ..Layout::default()
        },
        0.0,
        BoxStyle::default(),
        vec![
          field(SET_MODEL_ID, &value, "the provider's default", theme),
          small_button(
            &ui::with_icon(Icon::Check, "Save"),
            "cfg-model",
            Look::Normal,
            theme,
          ),
        ],
      );
      if let Widget::Container { width, .. } = &mut r {
        *width = Some(300.0);
      }
      r
    }
    (Control::Link, "go.instructions") => {
      let in_session = app.screen == Screen::Session;
      let mut b = ui::icon_button(
        Icon::NotebookPen,
        "Open Instructions",
        "cfg-go:instructions",
        Look::Normal,
        theme,
      );
      if let Widget::Button { disabled, .. } = &mut b {
        *disabled = !in_session;
      }
      b
    }
    (Control::Link, "go.menu") => {
      let mut b = ui::icon_button(
        Icon::Menu,
        "Open the menu",
        "cfg-go:menu",
        Look::Normal,
        theme,
      );
      if let Widget::Button { disabled, .. } = &mut b {
        *disabled = app.screen != Screen::Session;
      }
      b
    }
    (Control::Link, "about") => ui::icon_button(
      Icon::Info,
      "About chook",
      "cfg-go:about",
      Look::Normal,
      theme,
    ),
    (Control::Link, "providers") => ui::icon_button(
      Icon::ArrowRight,
      "Providers & keys",
      "cfg-go:providers",
      Look::Normal,
      theme,
    ),
    _ => ui::spacer_fixed(1.0),
  }
}

/// − value + and Reset of a size row (the zoom, code, conversation),
/// ringed while it has the keys (Tab).
fn size_stepper(app: &App, key: &str) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut reset = small_button(
    &ui::with_icon(Icon::RotateCcw, "Reset"),
    &format!("cfg-reset:{key}"),
    Look::Flat,
    theme,
  );
  if let Widget::Button {
    disabled, style, ..
  } = &mut reset
  {
    // At its default: greyed, without the look of a button.
    *disabled = app.size_is_default(key);
    style.disabled = BoxStyle::fill(with_alpha(c.background, 0.0));
    if *disabled {
      style.text_color = c.text_disabled;
    }
  }
  let focused = app.size_row_focus() == Some(key);
  let ring = if focused {
    BoxStyle::default()
      .with_radius(8.0)
      .with_border(c.primary, 2.0)
  } else {
    BoxStyle::default()
      .with_radius(8.0)
      .with_border(with_alpha(c.primary, 0.0), 2.0)
  };
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 4.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    3.0,
    ring,
    vec![
      small_button(
        &ui::with_icon(Icon::Minus, ""),
        &format!("cfg-step:{key}:down"),
        Look::Normal,
        theme,
      ),
      value_chip(&app.size_text(key), theme),
      small_button(
        &ui::with_icon(Icon::Plus, ""),
        &format!("cfg-step:{key}:up"),
        Look::Normal,
        theme,
      ),
      reset,
    ],
  );
  if let Widget::Container {
    width, children, ..
  } = &mut row
  {
    // The parts, the gaps between them and the padding.
    let parts: f32 = children
      .iter()
      .map(|b| match b {
        Widget::Button { width: Some(w), .. } => *w,
        _ => 0.0,
      })
      .sum();
    *width = Some(parts + 4.0 * 3.0 + 3.0 * 2.0);
  }
  ui::set_flex(&mut row, 0.0);
  row
}

/// What `row` explains, with the facts that go with it.
fn help_text(app: &App, row: &Row) -> String {
  let mut text = row.help.to_string();
  match row.key {
    "default-model" => {
      if let Some(p) = app.default_provider() {
        text.push_str(&format!(" Provider: **{}**.", p.name));
      }
    }
    "effort" | "permissions.mode" | "helpers.orchestrate"
      if app.screen == Screen::Session && app.model.ready() =>
    {
      text.push_str(" Changes apply to this session too.");
    }
    "go.instructions" | "go.menu" if app.screen != Screen::Session => {
      text.push_str(" Open a folder first.");
    }
    "go.file" => {
      if let Some(f) = app.config.report.as_ref().and_then(|r| r.file.clone()) {
        text.push_str(&format!("\n\n`{f}`"));
      }
    }
    _ => {}
  }
  text
}

/// One setting: its name and what it does on the left, its control on
/// the right, and why a change was refused under it.
fn setting_row(app: &App, row: &Row, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let ctl = control(app, row);
  let ctl_w = match &ctl {
    Widget::Container { width: Some(w), .. } => *w,
    Widget::Button { width: Some(w), .. } => *w,
    Widget::Container { children, .. } => children
      .iter()
      .map(|b| match b {
        Widget::Button { width: Some(w), .. } => w + 2.0,
        _ => 0.0,
      })
      .sum::<f32>()
      .max(40.0),
    _ => 120.0,
  };
  // The row's padding (2 × 10), the gap (16) and some air.
  let text_w = (width - ctl_w - 44.0).max(160.0);
  let mut title = Rich::new().bold(row.label, c.text);
  if row.key != "default-model"
    && !row.key.starts_with("app.")
    && !row.key.starts_with("go.")
    && app.config_is_set(row.key)
  {
    title = title.add("  ·  set in your file", c.text_disabled);
  }
  let mut left = ui::column(
    3.0,
    vec![
      title.label(14.0),
      ui::markdown(
        None,
        &help_text(app, row),
        small_md(theme, c.text_secondary, 12.5),
      ),
    ],
  );
  if let Widget::Container { width: w, .. } = &mut left {
    *w = Some(text_w);
  }
  let mut line = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 16.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![left, ui::spacer(), ctl],
  );
  ui::set_flex(&mut line, 0.0);
  let mut children = vec![line];
  if row.control == Control::List {
    children.push(list_editor(app, width - 20.0));
  }
  if let Some(e) = app
    .settings_view
    .as_ref()
    .and_then(|v| v.errors.get(row.key))
  {
    children.push(
      Rich::new()
        .icon(Icon::TriangleAlert, c.error)
        .add(e, c.error)
        .label(12.5),
    );
  }
  let mut w = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 4.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    10.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container { width: ww, .. } = &mut w {
    *ww = Some(width);
  }
  w
}

/// The commands of `run.network_commands`, each with a button that
/// takes it out, and a field with a button that adds one.
fn list_editor(app: &App, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut lines = Vec::new();
  let list = app.network_commands();
  if list.is_empty() {
    lines.push(ui::label(
      "None: with the network off, no command gets it.",
      12.5,
      c.text_disabled,
    ));
  }
  for (i, entry) in list.iter().enumerate() {
    let action = format!("cfg-list-del:{i}");
    let mut del =
      small_button(&ui::with_icon(Icon::X, ""), &action, Look::Flat, theme);
    ui::ease_hover(&mut del, app.hover(&action));
    let text = ui::fit(entry, FontFace::Mono, 13.0, width - 60.0);
    lines.push(ui::row(
      8.0,
      28.0,
      vec![
        ui::label_in(&text, 13.0, c.text, Some("mono")),
        ui::spacer(),
        del,
      ],
    ));
  }
  let typed = app
    .settings_view
    .as_ref()
    .map(|v| v.netcmd_text.clone())
    .unwrap_or_default();
  let mut add = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 6.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![
      field(SET_NETCMD_ID, &typed, "a command, e.g. npm install*", theme),
      small_button(
        &ui::with_icon(Icon::Plus, "Add"),
        "cfg-list-add",
        Look::Normal,
        theme,
      ),
    ],
  );
  ui::set_flex(&mut add, 0.0);
  lines.push(add);
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 4.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    8.0,
    BoxStyle::fill(c.surface)
      .with_radius(8.0)
      .with_border(c.border, 1.0),
    lines,
  );
  if let Widget::Container { width: w, .. } = &mut col {
    *w = Some(width);
  }
  col
}

/// Where a key comes from, in words, and its colour.
fn key_words(p: &ProviderReport, theme: &Theme) -> (String, Color) {
  let c = &theme.colors;
  let k = &p.key;
  if !k.needed {
    return ("no key needed".into(), c.text_secondary);
  }
  if !k.available {
    return ("no key yet".into(), c.text_disabled);
  }
  let words = match k.kind.as_str() {
    "env" => format!("key from {}", k.source),
    "keyring" => "key in your keyring".into(),
    "stored-file" => "key in a private file".into(),
    "file" => format!("key from {}", k.source),
    "command" => "key from a command".into(),
    "config" => "key in the config file".into(),
    _ => format!("key: {}", k.source),
  };
  (words, c.success)
}

/// The providers in the order they are listed: the default, those with
/// a key, those of the config file, then the rest.
fn ordered(app: &App) -> Vec<&ProviderReport> {
  let Some(r) = &app.config.report else {
    return Vec::new();
  };
  let mut list: Vec<&ProviderReport> = r.providers.iter().collect();
  list.sort_by_key(|p| {
    (
      !p.default,
      !(p.key.available && p.key.needed),
      !p.configured,
      p.builtin,
    )
  });
  list
}

/// One provider: whether it is the default, its name and model, where
/// its key comes from, and what can be done.
fn provider_row(app: &App, p: &ProviderReport, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let (mark, mark_color) = if p.default {
    (Icon::CircleCheck, c.primary)
  } else {
    (Icon::Circle, c.text_disabled)
  };
  let (words, key_color) = key_words(p, theme);
  let model = p.model.clone().unwrap_or_else(|| "no default model".into());
  let model = ui::fit(&model, FontFace::Sans, 12.0, 144.0);
  let mut buttons = Vec::new();
  if p.key.needed {
    let text = if p.key.available { "" } else { "Log in" };
    let look = if p.key.available {
      Look::Flat
    } else {
      Look::Normal
    };
    let action = format!("cfg-login:{}", p.name);
    let mut b =
      small_button(&ui::with_icon(Icon::Lock, text), &action, look, theme);
    ui::ease_hover(&mut b, app.hover(&action));
    buttons.push(b);
  }
  if !p.default && p.key.available {
    let action = format!("cfg-default:{}", p.name);
    let mut b = small_button("Make default", &action, Look::Flat, theme);
    ui::ease_hover(&mut b, app.hover(&action));
    buttons.push(b);
  }
  let edit = format!("cfg-edit:{}", p.name);
  let mut b =
    small_button(&ui::with_icon(Icon::Pencil, ""), &edit, Look::Flat, theme);
  ui::ease_hover(&mut b, app.hover(&edit));
  buttons.push(b);
  if p.key.available && matches!(p.key.kind.as_str(), "keyring" | "stored-file")
  {
    let action = format!("cfg-logout:{}", p.name);
    buttons.push(small_button(
      &ui::with_icon(Icon::X, ""),
      &action,
      Look::Flat,
      theme,
    ));
  }
  let mut pieces = vec![
    ui::icon(mark, 15.0, mark_color),
    sized(ui::label_in(&p.name, 14.0, c.text, Some("bold")), 96.0),
    sized(ui::label(&model, 12.0, c.text_secondary), 150.0),
    ui::label(
      &ui::fit(&words, FontFace::Sans, 12.5, 170.0),
      12.5,
      key_color,
    ),
    ui::spacer(),
  ];
  pieces.extend(buttons);
  let mut row = ui::row(8.0, 36.0, pieces);
  if let Widget::Container { width: w, .. } = &mut row {
    *w = Some(width);
  }
  row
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

/// The form that logs in to a provider, or adds one.
fn login_card(app: &App, form: &LoginForm, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 26.0;
  let title = if form.new {
    "Add a provider (any OpenAI-compatible server)".to_string()
  } else {
    format!("Log in to {}", form.provider)
  };
  let mut lines = vec![
    Rich::new()
      .icon(Icon::Lock, pal().khaki)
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
    lines.push(labelled(
      "Address",
      field(SET_URL_ID, &form.url, "https://llm.example.com/v1", theme),
    ));
  }
  lines.push(labelled("API key", key_row(app, form, inner - 110.0)));
  let needs_model = form.new
    || app
      .config
      .report
      .as_ref()
      .and_then(|r| r.providers.iter().find(|p| p.name == form.provider))
      .is_some_and(|p| p.model.is_none());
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
  let note = if form.new {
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
  if form.busy && form.waited >= STILL_WAITING {
    lines.push(waiting_note(app, form.waited));
  }
  if let Some(e) = &form.error {
    lines.push(problem(app, e));
  }
  let default_look = if form.default {
    Look::Selected
  } else {
    Look::Flat
  };
  let mark = if form.default {
    Icon::Check
  } else {
    Icon::Minus
  };
  let go = if form.busy {
    ui::with_icon(Sign::Spinner, "Checking the key…")
  } else {
    ui::with_icon(Icon::Check, "Check and keep")
  };
  let mut go = ui::button(&go, "cfg-login-go", Look::Primary, theme);
  if let Widget::Button { disabled, .. } = &mut go {
    *disabled = form.busy;
  }
  lines.push(ui::row(
    8.0,
    34.0,
    vec![
      ui::icon_button(
        mark,
        "Use by default",
        "cfg-login-default",
        default_look,
        theme,
      ),
      ui::spacer(),
      ui::button("Cancel", "cfg-login-cancel", Look::Flat, theme),
      go,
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

/// Plain text as Markdown, so that it wraps and shows as typed.
fn md_plain(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  for ch in text.chars() {
    if "\\`*_[]<>#|~".contains(ch) {
      out.push('\\');
    }
    out.push(ch);
  }
  out
}

/// Why something was refused: an icon and the words, wrapped.
fn problem(app: &App, text: &str) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut words =
    ui::markdown(None, &md_plain(text), small_md(theme, c.error, 12.5));
  ui::set_flex(&mut words, 1.0);
  ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 6.0,
      align_items: Align::Start,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![ui::icon(Icon::TriangleAlert, 14.0, c.error), words],
  )
}

/// The note under a key's check that takes long.
fn waiting_note(app: &App, waited: f32) -> Widget {
  let c = &app.theme.colors;
  let mut words = ui::markdown(
    None,
    &md_plain(&still_waiting(waited)),
    small_md(&app.theme, c.text_secondary, 12.5),
  );
  ui::set_flex(&mut words, 1.0);
  ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 6.0,
      align_items: Align::Start,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![ui::icon(Icon::Hourglass, 14.0, c.text_secondary), words],
  )
}

/// Models as buttons that pick one (`action:MODEL`), as many as fit in
/// `width`, and how many more there are.
fn model_chips(
  app: &App,
  models: &[&str],
  action: &str,
  width: f32,
) -> Vec<Widget> {
  let theme = &app.theme;
  let mut chips = Vec::new();
  let mut used = 0.0;
  for m in models.iter().take(MODEL_CHOICES) {
    let text = ui::fit(m, FontFace::Sans, 12.5, 220.0);
    let w = ui::button_width(&text) - 6.0;
    if used + w > width - 40.0 && !chips.is_empty() {
      break;
    }
    used += w + 6.0;
    let action = format!("{action}:{m}");
    let mut b = ui::button_sized(&text, &action, Look::Flat, theme, w, 28.0);
    ui::ease_hover(&mut b, app.hover(&action));
    chips.push(b);
  }
  let shown = chips.len();
  let mut out = Vec::new();
  if shown > 0 {
    out.push(ui::row(6.0, 30.0, chips));
  }
  if models.len() > shown {
    out.push(ui::label(
      &format!("and {} more; type to narrow the list", models.len() - shown),
      12.0,
      theme.colors.text_disabled,
    ));
  }
  out
}

/// The form that changes a provider, under its row: its address (one
/// of the config file's own), its model, its key tried or replaced, and
/// removing it.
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
  if !e.models.is_empty() {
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
    lines.extend(model_chips(app, &models, "cfg-edit-model", width));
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
      Look::Flat,
      theme,
    ));
  }
  let check = if e.checking {
    ui::with_icon(Sign::Spinner, "Trying the key…")
  } else {
    ui::with_icon(Icon::RefreshCw, "Check")
  };
  let mut check = ui::button(&check, "cfg-edit-check", Look::Normal, theme);
  if let Widget::Button { disabled, .. } = &mut check {
    *disabled = e.checking;
  }
  key_line.push(check);
  lines.push(ui::row(10.0, 34.0, key_line));
  if e.checking && e.waited >= STILL_WAITING {
    lines.push(waiting_note(app, e.waited));
  }
  match &e.checked {
    Some(Ok(said)) => lines.push(
      Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add(said, c.text)
        .label(12.5),
    ),
    Some(Err(why)) => lines.push(problem(app, why)),
    None => {}
  }
  let refused = app
    .settings_view
    .as_ref()
    .and_then(|v| v.errors.get("edit"));
  if let Some(why) = refused {
    lines.push(problem(app, why));
  }
  if e.confirm_remove {
    lines.push(ui::markdown(
      None,
      &format!(
        "Remove **{}** from your config file and delete the key chook keeps \
         for it? Keys from elsewhere (a variable, a key file) stay.",
        md_plain(&e.provider)
      ),
      small_md(theme, c.text, 12.5),
    ));
    lines.push(ui::row(
      8.0,
      34.0,
      vec![
        ui::spacer(),
        ui::button("Keep it", "cfg-edit-remove", Look::Flat, theme),
        ui::icon_button(
          Icon::Trash2,
          "Remove",
          "cfg-edit-remove-yes",
          Look::Danger,
          theme,
        ),
      ],
    ));
  } else {
    let mut row = Vec::new();
    if e.own {
      row.push(ui::icon_button(
        Icon::Trash2,
        "Remove…",
        "cfg-edit-remove",
        Look::Flat,
        theme,
      ));
    }
    row.push(ui::spacer());
    row.push(ui::button("Cancel", "cfg-edit-cancel", Look::Flat, theme));
    row.push(ui::icon_button(
      Icon::Check,
      "Save",
      "cfg-edit-save",
      Look::Primary,
      theme,
    ));
    lines.push(ui::row(8.0, 34.0, row));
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

/// How many models the card offers to choose from at once.
const MODEL_CHOICES: usize = 8;

/// What a login or a new provider came to, where its form was: the
/// models the provider lists, its model to choose when it has none,
/// Make default, Done.
fn added_card(app: &App, added: &Added, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = app
    .config
    .report
    .as_ref()
    .and_then(|r| r.providers.iter().find(|p| p.name == added.provider));
  let model = p.and_then(|p| p.model.clone());
  let is_default = p.is_some_and(|p| p.default);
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
      lines.extend(model_chips(app, &matching, "cfg-added-model", width));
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
  if is_default {
    buttons.push(
      Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add("New sessions use ", c.text_secondary)
        .bold(&added.provider, c.text)
        .label(12.5),
    );
  } else if model.is_some() {
    let action = format!("cfg-default:{}", added.provider);
    let mut b = ui::icon_button(
      Icon::CircleCheck,
      "Make default",
      &action,
      Look::Normal,
      theme,
    );
    ui::ease_hover(&mut b, app.hover(&action));
    buttons.push(b);
  }
  buttons.push(ui::spacer());
  buttons.push(ui::button("Done", "cfg-added-done", Look::Flat, theme));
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

/// The providers' part of the view.
fn providers(app: &App, width: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut out = Vec::new();
  let Some(report) = &app.config.report else {
    return out;
  };
  if let Some(why) = app.provider_missing() {
    out.push(callout(
      app,
      Icon::TriangleAlert,
      "No provider can answer yet",
      &format!(
        "{}. Log in to one below with its API key, or add your own \
         server.",
        why.trim_end_matches('.')
      ),
      width,
      // Also here: with many providers the one below the list is out
      // of view.
      vec![ui::row(
        8.0,
        34.0,
        vec![ui::icon_button(
          Icon::Plus,
          "Add a provider…",
          "cfg-add",
          Look::Normal,
          theme,
        )],
      )],
    ));
  } else if let Some(sel) = &report.selected {
    out.push(
      Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add("New sessions use ", c.text_secondary)
        .bold(sel, c.text)
        .add(".  The filled circle marks your default.", c.text_secondary)
        .label(12.5),
    );
  }
  let form = app.settings_view.as_ref().and_then(|v| v.login.as_ref());
  let added = app.settings_view.as_ref().and_then(|v| v.added.as_ref());
  let mut rows = Vec::new();
  for p in ordered(app) {
    rows.push(provider_row(app, p, width - 24.0));
    if let Some(f) = form
      && !f.new
      && f.provider == p.name
    {
      rows.push(login_card(app, f, width - 24.0));
    }
    if let Some(a) = added
      && !a.new
      && a.provider == p.name
    {
      rows.push(added_card(app, a, width - 24.0));
    }
    if let Some(e) = app.settings_view.as_ref().and_then(|v| v.edit.as_ref())
      && e.provider == p.name
    {
      rows.push(edit_card(app, e, width - 24.0));
    }
    if let Some(e) = app
      .settings_view
      .as_ref()
      .and_then(|v| v.errors.get(&format!("logout:{}", p.name)))
    {
      rows.push(Rich::new().add(e, c.error).label(12.5));
    }
  }
  out.push(card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    rows,
  ));
  if let Some(e) = app
    .settings_view
    .as_ref()
    .and_then(|v| v.errors.get("providers"))
  {
    out.push(
      Rich::new()
        .icon(Icon::TriangleAlert, c.error)
        .add(e, c.error)
        .label(12.5),
    );
  }
  if let Some(e) = app
    .settings_view
    .as_ref()
    .and_then(|v| v.errors.get("login"))
  {
    out.push(problem(app, e));
  }
  if let Some(a) = added
    && a.new
  {
    out.push(added_card(app, a, width));
  }
  match form {
    Some(f) if f.new => out.push(login_card(app, f, width)),
    // The callout above has the button.
    _ if app.provider_missing().is_some() => {}
    _ => out.push(ui::row(
      8.0,
      34.0,
      vec![ui::icon_button(
        Icon::Plus,
        "Add a provider…",
        "cfg-add",
        Look::Normal,
        theme,
      )],
    )),
  }
  // Claude through Anthropic's own sign-in instead of an API key.
  let mut ant = vec![
    Rich::new()
      .icon(Icon::Sparkles, pal().lavender)
      .bold("Claude without an API key", c.text)
      .label(13.5),
  ];
  let claude = report.providers.iter().find(|p| p.name == "anthropic");
  if claude.is_some_and(crate::app::signs_in_with_ant) {
    // The command it has stays as written: no button that would write
    // another one.
    ant.push(
      Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add("anthropic signs in with your ant sign-in", c.text_secondary)
        .label(12.5),
    );
  } else {
    ant.push(ui::markdown(
      None,
      "Signed in with Anthropic's `ant` tool (`ant auth login`)? chook \
       can use that sign-in for the Claude API.",
      small_md(theme, c.text_secondary, 12.5),
    ));
    ant.push(ui::row(
      8.0,
      32.0,
      vec![ui::icon_button(
        Icon::Check,
        "Use my ant sign-in",
        "cfg-ant:anthropic",
        Look::Normal,
        theme,
      )],
    ));
  }
  if let Some(e) = app.settings_view.as_ref().and_then(|v| v.errors.get("ant"))
  {
    ant.push(Rich::new().add(e, c.error).label(12.5));
  }
  out.push(card(
    BoxStyle::fill(c.background)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    ant,
  ));
  out
}

/// A box that calls attention: an icon, a title and a sentence.
pub fn callout(
  app: &App,
  icon: Icon,
  title: &str,
  text: &str,
  width: f32,
  below: Vec<Widget>,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut lines = vec![
    Rich::new()
      .icon(icon, c.warning)
      .bold(title, c.text)
      .label(14.0),
    ui::markdown(None, text, small_md(theme, c.text_secondary, 13.0)),
  ];
  lines.extend(below);
  let mut w = card(
    BoxStyle::fill(mix(c.surface, c.warning, 0.10))
      .with_radius(10.0)
      .with_border(mix(c.border, c.warning, 0.5), 1.0),
    lines,
  );
  if let Widget::Container { width: ww, .. } = &mut w {
    *ww = Some(width);
  }
  w
}

/// The rail: one entry per section.
fn rail(app: &App, current: Option<Section>) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut children = Vec::new();
  for s in Section::ALL {
    let action = format!("cfg-section:{}", s.name());
    let on = current == Some(s);
    let color = if on { pal().khaki } else { c.text_secondary };
    let text = if on { c.text } else { c.text_secondary };
    let mut row = ui::clickable_row(
      RAIL - 24.0,
      34.0,
      vec![
        (10.0, ui::icon(s.icon(), 15.0, color)),
        (
          34.0,
          ui::label_in(s.title(), 13.5, text, on.then_some("bold")),
        ),
      ],
      &action,
      on,
      theme,
    );
    if !on {
      ui::ease_hover_row(&mut row, app.hover(&action));
    }
    children.push(row);
  }
  children.push(ui::spacer());
  if let Some(f) = app.config.report.as_ref().and_then(|r| r.file.clone()) {
    let f = ui::fit(&f, FontFace::Sans, 11.0, RAIL - 30.0);
    children.push(ui::label(&f, 11.0, c.text_disabled));
  }
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 2.0,
      align_items: Align::Start,
      ..Layout::default()
    },
    12.0,
    BoxStyle::fill(c.surface),
    children,
  );
  if let Widget::Container { width, .. } = &mut col {
    *width = Some(RAIL);
  }
  col
}

/// The header: the title, the search box, what the last change did,
/// and Close.
fn header(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let v = app.settings_view.as_ref();
  let mut search = field(
    SET_SEARCH_ID,
    v.map_or("", |v| v.query.as_str()),
    "Search settings",
    theme,
  );
  if let Widget::TextArea { width, flex, .. } = &mut search {
    *width = Some(250.0);
    *flex = 0.0;
  }
  let status = match v {
    Some(v) if v.pending > 0 => Rich::new()
      .spinner(c.text_secondary)
      .add("saving…", c.text_secondary),
    Some(v) => match &v.saved {
      Some(s) => Rich::new()
        .icon(Icon::Check, c.success)
        .add(s, c.text_disabled),
      None => Rich::new(),
    },
    None => Rich::new(),
  };
  let mut status = status.label(12.0);
  ui::set_flex(&mut status, 0.0);
  let mut close =
    ui::icon_button(Icon::X, "Close", "cfg-close", Look::Flat, theme);
  ui::ease_hover(&mut close, app.hover("cfg-close"));
  let mut row = ui::row(
    10.0,
    56.0,
    vec![
      ui::icon(Icon::Settings, 20.0, pal().khaki),
      ui::label_in("Settings", 19.0, c.text, Some("bold")),
      ui::spacer_fixed(1.0),
      ui::icon(Icon::Search, 15.0, c.text_disabled),
      search,
      ui::spacer(),
      status,
      hint_line(&[("Esc", "")], theme).label(11.5),
      close,
    ],
  );
  if let Widget::Container { padding, style, .. } = &mut row {
    *padding = 12.0;
    *style = BoxStyle::fill(c.background);
  }
  row
}

/// The view.
pub fn page(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(v) = &app.settings_view else {
    return Widget::container();
  };
  let width = content_width(app);
  let searching = !v.query.trim().is_empty();
  let mut content = Vec::new();
  if searching {
    content.push(
      Rich::new()
        .bold("Search results", c.text)
        .add(&format!("  ·  “{}”", v.query.trim()), c.text_secondary)
        .label(17.0),
    );
  } else {
    content.push(
      Rich::new()
        .icon(v.section.icon(), pal().khaki)
        .bold(v.section.title(), c.text)
        .label(18.0),
    );
  }
  // About asks chook in its own way and says so itself.
  let about_page = !searching && v.section == Section::About;
  if !about_page && let Some(e) = &app.config.error {
    content.push(callout(
      app,
      Icon::OctagonAlert,
      "chook's settings could not be read",
      &format!("{e}. The app's own settings (Appearance) still work."),
      width,
      vec![ui::row(
        8.0,
        34.0,
        vec![ui::icon_button(
          Icon::RotateCcw,
          "Try again",
          "cfg-retry",
          Look::Normal,
          theme,
        )],
      )],
    ));
  } else if !about_page && app.config.report.is_none() {
    content.push(ui::label("Reading your settings…", 13.0, c.text_secondary));
  }
  let rows = app.settings_rows();
  let mut last = None;
  for r in &rows {
    if searching && last != Some(r.section) {
      content.push(ui::spacer_fixed(4.0));
      content.push(
        Rich::new()
          .icon(r.section.icon(), c.text_secondary)
          .bold(r.section.title(), c.text_secondary)
          .label(13.0),
      );
      last = Some(r.section);
    }
    let needs_config = !r.key.starts_with("app.")
      && !r.key.starts_with("go.")
      && r.key != "about";
    if needs_config && app.config.report.is_none() {
      continue;
    }
    if r.key == "about" && !searching {
      content.extend(about::section(app, width));
      continue;
    }
    if r.key == "providers" && !searching {
      content.extend(providers(app, width));
      continue;
    }
    content.push(setting_row(app, r, width));
    content.push(divider(theme, width));
  }
  if rows.is_empty() {
    content.push(ui::label(
      "No setting matches. Try other words, or Esc to clear the search.",
      13.0,
      c.text_secondary,
    ));
  }
  // The section's rows fade in and slide a little.
  let shown = app.tween_from("settings-in", 0.0, 1.0, motion::ARRIVE);
  let up = Section::ALL.iter().position(|s| *s == v.section)
    >= Section::ALL.iter().position(|s| *s == v.came_from);
  let shift = (1.0 - shown) * if up { 14.0 } else { -14.0 };
  app.effect("settings-col", Effect::fade(shown).shifted(0.0, shift));
  let mut col = ui::column(8.0, content);
  ui::set_id(&mut col, "settings-col");
  if let Widget::Container { width: w, .. } = &mut col {
    *w = Some(width);
  }
  let mut scroller = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Start,
      ..Layout::default()
    },
    20.0,
    BoxStyle::default(),
    vec![col, ui::spacer_fixed(24.0)],
  );
  ui::set_flex(&mut scroller, 1.0);
  if let Widget::Container { scrollable, id, .. } = &mut scroller {
    *scrollable = true;
    *id = Some(CONTENT_ID.into());
  }
  let current = (!searching).then_some(v.section);
  let mut body = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![rail(app, current), scroller],
  );
  ui::set_flex(&mut body, 1.0);
  let mut root = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(c.background),
    session_tabs(app)
      .into_iter()
      .chain([header(app), divider(theme, app.size.x), body])
      .collect(),
  );
  size_root(&mut root, app.size);
  root
}

/// A thin line across.
fn divider(theme: &Theme, width: f32) -> Widget {
  let mut d = ui::container(
    Layout::default(),
    0.0,
    BoxStyle::fill(theme.colors.divider),
    Vec::new(),
  );
  if let Widget::Container {
    width: w,
    height: h,
    ..
  } = &mut d
  {
    *w = Some(width);
    *h = Some(1.0);
  }
  d
}
