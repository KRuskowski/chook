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

mod providers;
use providers::providers;

/// The id of the scrolling content.
pub const CONTENT_ID: &str = "settings-content";

/// The rail's width.
const RAIL: f32 = 214.0;

/// The width of the content column.
fn content_width(app: &App) -> f32 {
  // The providers' rows have more to say on a line.
  let most = match app.settings_view.as_ref().map(|v| v.section) {
    Some(Section::Providers) => 820.0,
    _ => 700.0,
  };
  (app.size.x - RAIL - 72.0).clamp(300.0, most)
}

/// A one-line text field.
pub(crate) fn field(
  id: &str,
  value: &str,
  placeholder: &str,
  theme: &Theme,
) -> Widget {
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

/// Plain text as Markdown, so that it wraps and shows as typed.
pub(crate) fn md_plain(text: &str) -> String {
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
pub(crate) fn problem(app: &App, text: &str) -> Widget {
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
/// `width`, and how many more there are. The one chook recommends comes
/// first, marked so.
pub(crate) fn model_chips(
  app: &App,
  models: &[&str],
  recommended: Option<&str>,
  action: &str,
  width: f32,
) -> Vec<Widget> {
  let theme = &app.theme;
  let mut chips = Vec::new();
  let mut used = 0.0;
  for m in recommended_first(models, recommended)
    .iter()
    .take(MODEL_CHOICES)
  {
    let best = Some(*m) == recommended;
    let text = if best {
      format!("{} · recommended", ui::fit(m, FontFace::Sans, 12.5, 200.0))
    } else {
      ui::fit(m, FontFace::Sans, 12.5, 220.0)
    };
    let w = ui::button_width(&text) - 6.0;
    if used + w > width - 40.0 && !chips.is_empty() {
      break;
    }
    used += w + 6.0;
    let action = format!("{action}:{m}");
    let look = if best { Look::Normal } else { Look::Flat };
    let mut b = ui::button_sized(&text, &action, look, theme, w, 28.0);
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

/// `models` with `recommended` (when among them) first.
pub(crate) fn recommended_first<'a>(
  models: &[&'a str],
  recommended: Option<&str>,
) -> Vec<&'a str> {
  let (first, rest): (Vec<&str>, Vec<&str>) =
    models.iter().partition(|m| Some(**m) == recommended);
  first.into_iter().chain(rest).collect()
}

/// How many models the card offers to choose from at once.
const MODEL_CHOICES: usize = 8;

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
