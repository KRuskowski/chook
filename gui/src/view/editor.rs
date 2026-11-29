//! Ctrl+G: the larger editor for the message, a dialog over the window
//! with the Instructions panel's way of editing (a monospace field, a
//! Markdown preview, the keys as keycaps).

use super::*;

/// The editor's text field.
pub const EDITOR_ID: &str = "message-editor";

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
  let lines = ((app.size.y - 300.0) / 19.0).clamp(6.0, 34.0) as usize;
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
      *height = Some(lines as f32 * 19.0 + 22.0);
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
      *font_size = 13.5;
    }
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
  let buttons = ui::row_end(
    8.0,
    34.0,
    vec![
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
    ],
  );
  let mut col = ui::column(
    10.0,
    vec![title, keys, field, ui::column(6.0, footer), buttons],
  );
  ui::set_id(&mut col, "editor");
  col
}
