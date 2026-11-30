//! Ctrl+G: the larger editor for the message, a dialog over the window
//! with the Instructions panel's way of editing (a Fira Code field with
//! Markdown colours, line numbers and wrapping as the settings say, a
//! Markdown preview, the keys as keycaps).

use super::*;
use crate::highlight;
use gloomy_core::fonts;

/// The editor's text field.
pub const EDITOR_ID: &str = "message-editor";

/// Makes text area `area` a Markdown editor, as in the Instructions
/// panel and Ctrl+G: Fira Code, Markdown colours (code blocks in their
/// language), the line with the caret marked, indent guides, and line
/// numbers and wrapping as the settings say.
pub fn markdown_field(app: &App, area: &mut Widget) {
  if let Widget::TextArea {
    font,
    line_numbers,
    wrap,
    indent_guides,
    highlighter,
    style,
    ..
  } = area
  {
    *font = Some(fonts::FIRA_CODE.into());
    *line_numbers = app.settings.editor_line_numbers;
    *wrap = app.settings.editor_wrap;
    *indent_guides = true;
    *highlighter = highlight::markdown_editor(&app.theme.name);
    let padding = style.padding;
    *style = TextAreaStyle::editor(&app.theme);
    style.padding = padding;
    // Markdown nests lists by two spaces.
    style.indent_width = 2;
    // Rows as tall as the panels plan with (19 px at 14 px).
    style.line_height = 1.35;
  }
}

/// The editors' switches: line numbers, and wrapping long lines. A
/// switch that is on looks selected. `compact`: icons alone, small,
/// for a row of text (their tooltips say what they do).
pub fn switches(app: &App, compact: bool) -> Vec<Widget> {
  let theme = &app.theme;
  let s = &app.settings;
  [
    (
      Icon::List,
      "Line numbers",
      "editor-opt:numbers",
      s.editor_line_numbers,
    ),
    (
      Icon::CornerDownLeft,
      "Wrap",
      "editor-opt:wrap",
      s.editor_wrap,
    ),
  ]
  .into_iter()
  .map(|(icon, text, action, on)| {
    let look = if on { Look::Selected } else { Look::Flat };
    let mut b = if compact {
      ui::button_sized(&icon.text(), action, look, theme, 30.0, 24.0)
    } else {
      ui::icon_button(icon, text, action, look, theme)
    };
    if !on {
      ui::ease_hover(&mut b, app.hover(action));
    }
    b
  })
  .collect()
}

/// The dialog's width for a window `size`.
pub fn width(size: Vec2) -> f32 {
  (size.x - 80.0).clamp(420.0, 920.0)
}

/// The dialog's body.
pub fn editor(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(state) = &app.editor else {
    return Widget::container();
  };
  let inner = width(app.size) - 48.0;
  let title = Rich::new()
    .icon(Icon::SquarePen, c.primary)
    .bold("Your message", c.text)
    .label(15.0);
  let keys = hint_line(
    &[
      ("Ctrl+Enter", "sends"),
      ("Ctrl+S", "back to the message"),
      ("Ctrl+P", "preview"),
      ("Esc", "keeps it for later"),
    ],
    theme,
  )
  .label(12.0);
  // A line of the editor: 19 pixels at the default code size.
  let line_h = ui::text_sizes().code_px(19.0);
  let lines = ((app.size.y - 300.0) / line_h).clamp(6.0, 34.0) as usize;
  let field = if state.preview {
    let shown = if state.text.trim().is_empty() {
      "*Nothing to show yet.*".to_string()
    } else {
      state.text.clone()
    };
    let mut md = ui::markdown(
      Some("editor-preview".into()),
      &shown,
      small_md(theme, c.text, 14.0),
    );
    if let Widget::Markdown { width, .. } = &mut md {
      *width = Some(inner - 24.0);
    }
    let mut card = ui::container(
      Layout {
        direction: Direction::Column,
        ..Layout::default()
      },
      12.0,
      BoxStyle::fill(c.background)
        .with_radius(8.0)
        .with_border(c.border, 1.0),
      vec![md],
    );
    if let Widget::Container {
      height, scrollable, ..
    } = &mut card
    {
      *height = Some(lines as f32 * line_h + 22.0);
      *scrollable = true;
    }
    card
  } else {
    let mut area = Widget::text_area(EDITOR_ID);
    if let Widget::TextArea {
      placeholder,
      min_lines,
      max_lines,
      style,
      value,
      submit,
      monospace,
      clear_on_submit,
      font_size,
      ..
    } = &mut area
    {
      *placeholder = "Write your message; Markdown works.".into();
      *min_lines = lines;
      *max_lines = lines;
      *style = TextAreaStyle::from_theme(theme);
      style.padding = 10.0;
      *value = state.text.clone();
      *submit = SubmitMode::Never;
      *monospace = true;
      *clear_on_submit = false;
      *font_size = ui::text_sizes().code_px(14.5);
    }
    markdown_field(app, &mut area);
    area
  };
  let mut footer = Vec::new();
  let words = state.text.split_whitespace().count();
  let mut about = Rich::new().add(
    &format!("{words} word{}", if words == 1 { "" } else { "s" }),
    c.text_disabled,
  );
  if !app.drafts.is_empty() && app.model.tab == Tab::Main {
    let n = app.drafts.len();
    about = about
      .add("  ·  ", c.text_disabled)
      .icon(Icon::Paperclip, c.text_secondary)
      .add(
        &if n == 1 {
          "1 file goes with it".to_string()
        } else {
          format!("{n} files go with it")
        },
        c.text_secondary,
      );
  }
  footer.push(about.label(12.5));
  let (icon, text) = if state.preview {
    (Icon::Pencil, "Edit")
  } else {
    (Icon::Eye, "Preview")
  };
  let mut buttons = if state.preview {
    Vec::new()
  } else {
    switches(app, false)
  };
  buttons.push(ui::spacer());
  buttons.extend([
    ui::icon_button(icon, text, "editor:preview", Look::Flat, theme),
    ui::icon_button(
      Icon::CornerDownLeft,
      "Back to the message",
      "editor:apply",
      Look::Normal,
      theme,
    ),
    ui::icon_button(
      Icon::SendHorizontal,
      "Send",
      "editor:send",
      Look::Primary,
      theme,
    ),
  ]);
  let buttons = ui::row(8.0, 34.0, buttons);
  let mut col = ui::column(
    10.0,
    vec![title, keys, field, ui::column(6.0, footer), buttons],
  );
  ui::set_id(&mut col, "editor");
  col
}
