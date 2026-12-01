//! The editor's surface: beside the conversation (or in its place,
//! maximized), flat like the rest of the window, no dialog: a strip of
//! tabs, the path of the document on show, the find and go-to bars, the
//! text (Fira Code, colours for its language, line numbers, the line
//! with the caret marked, indent guides; Markdown's preview beside it)
//! and a status bar (line and column, the selection, indentation,
//! encoding, line endings, language, wrapping, zoom).
//!
//! The text field itself is gloomy's; what it does not draw (the other
//! matches of a search, the bracket pair at the caret) the app lays
//! over it after layout (see `app/editor.rs`).

use super::*;
use crate::app::{DocKind, EditorPane, EditorTab};
use crate::editing;
use crate::highlight;
use gloomy_core::fonts;

/// The text fields of the tabs: this, then the tab's key.
pub const FIELD_PREFIX: &str = "editor-doc:";
/// The find bar's field, the replace field, the go-to-line field.
pub const FIND_ID: &str = "editor-find";
pub const REPLACE_ID: &str = "editor-replace";
pub const GOTO_ID: &str = "editor-goto";
/// The surface.
pub const SURFACE_ID: &str = "editor-surface";
/// The container that holds the text field and the marks over it.
pub const BODY_HOLDER: &str = "editor-body";

/// The text field of the tab with `key`.
pub fn field_id(key: u64) -> String {
  format!("{FIELD_PREFIX}{key}")
}

const STRIP_H: f32 = 36.0;
const CRUMB_H: f32 = 30.0;
const STATUS_H: f32 = 24.0;

/// Makes text area `area` a Markdown editor, as in the Instructions
/// panel and the editor: Fira Code, Markdown colours (code blocks in
/// their language), the line with the caret marked, indent guides, and
/// line numbers and wrapping as the settings say.
pub fn markdown_field(app: &App, area: &mut Widget) {
  code_field(app, area, highlight::markdown_editor(&app.theme.name), 2);
}

/// Makes text area `area` a code editor with `highlighter` and indent
/// guides every `indent` columns.
fn code_field(
  app: &App,
  area: &mut Widget,
  hl: gloomy_core::text_highlight::TextHighlighter,
  indent: usize,
) {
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
    *highlighter = hl;
    let padding = style.padding;
    *style = TextAreaStyle::editor(&app.theme);
    style.padding = padding;
    style.indent_width = indent;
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

/// The width of the editor beside the conversation, in a row `room`
/// wide; the whole row when maximized or when the conversation would
/// get too narrow.
pub fn surface_width(app: &App, room: f32) -> f32 {
  let maximized = app.editor().is_some_and(|e| e.maximized);
  if maximized || room < 820.0 {
    return room;
  }
  (room * 0.58).clamp(440.0, room - 380.0)
}

/// The editor takes the whole row (maximized, or too narrow for both).
pub fn takes_row(app: &App, room: f32) -> bool {
  surface_width(app, room) >= room
}

/// The colours of the strip and the bars around the text.
fn chrome(theme: &Theme) -> Color {
  mix(theme.colors.surface, theme.colors.background, 0.35)
}

/// The text's own background.
fn paper(theme: &Theme) -> Color {
  mix(theme.colors.surface, theme.colors.background, 0.7)
}

/// The icon of a document.
fn doc_icon(t: &EditorTab) -> Icon {
  match &t.kind {
    DocKind::Draft => Icon::SquarePen,
    DocKind::Instructions { .. } => Icon::NotebookPen,
    DocKind::Memory { .. } => Icon::Brain,
    DocKind::File { .. } if t.markdown() => Icon::FileText,
    DocKind::File { .. } => Icon::File,
  }
}

fn doc_color(t: &EditorTab) -> Color {
  let p = pal();
  match &t.kind {
    DocKind::Draft => p.khaki,
    DocKind::Instructions { .. } => p.orange,
    DocKind::Memory { .. } => p.orchid,
    DocKind::File { .. } => p.turquoise,
  }
}

/// A free-layout box `w` × `h` holding `children` at their bounds.
fn free(w: f32, h: f32, children: Vec<Widget>) -> Widget {
  let mut c = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container { width, height, .. } = &mut c {
    *width = Some(w);
    *height = Some(h);
  }
  c
}

/// `w` placed at `x`, `y` (a label or a box).
fn at(mut w: Widget, x: f32, y: f32) -> Widget {
  match &mut w {
    Widget::Label { x: lx, y: ly, .. } => {
      *lx = x;
      *ly = y;
    }
    other => {
      let b = other.bounds();
      set_bounds(other, x, y, b.width, b.height);
    }
  }
  w
}

/// A filled box `w` × `h` (a line, an accent).
fn rect(w: f32, h: f32, color: Color) -> Widget {
  let mut r =
    ui::container(Layout::default(), 0.0, BoxStyle::fill(color), Vec::new());
  set_bounds(&mut r, 0.0, 0.0, w, h);
  if let Widget::Container { width, height, .. } = &mut r {
    *width = Some(w);
    *height = Some(h);
  }
  r
}

/// One tab of the strip: its icon, title, and a close button (a dot
/// while it has unsaved changes).
fn tab_widget(app: &App, t: &EditorTab, active: bool) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let size = 13.0;
  let title = ui::fit(&t.title, FontFace::Sans, size, 180.0);
  let tw = fonts::measure(FontFace::Sans, size, &title).ceil();
  let w = (tw + 66.0).max(96.0);
  let h = STRIP_H;
  let action = format!("editor:tab:{}", t.key);
  let bg = if active { paper(theme) } else { chrome(theme) };
  let mut b = ui::button_sized("", &action, Look::Flat, theme, w, h);
  if let Widget::Button { style, .. } = &mut b {
    style.idle = BoxStyle::fill(bg);
    style.hover = BoxStyle::fill(if active { bg } else { c.hover });
    style.active = style.hover.clone();
  }
  set_bounds(&mut b, 0.0, 0.0, w, h);
  let text_color = if active { c.text } else { c.text_secondary };
  let mut children = vec![b];
  if active {
    children.push(at(rect(w, 2.0, doc_color(t)), 0.0, 0.0));
  }
  children.push(at(
    ui::icon(doc_icon(t), 14.0, doc_color(t)),
    12.0,
    (h - 14.0) * 0.5,
  ));
  let font = if active { Some("bold") } else { None };
  let label = ui::label_in(&title, size, text_color, font);
  children.push(at(label, 32.0, (h - size * 1.35) * 0.5));
  // The close button; a dot for unsaved changes.
  let close = format!("editor:close:{}", t.key);
  let cx = w - 28.0;
  children.push(ui::hotspot(&close, cx, 8.0, 20.0, 20.0, theme));
  let hovered = app.interaction.hovered_action.as_deref() == Some(&close);
  if t.dirty() && !hovered {
    let dot = ui::label("●", 13.0, pal().khaki);
    children.push(at(dot, cx + 4.0, 9.0));
  } else if active || hovered {
    children.push(at(
      ui::icon(Icon::X, 13.0, c.text_secondary),
      cx + 3.5,
      11.5,
    ));
  }
  // The line between the tabs.
  children.push(at(rect(1.0, h, c.border), w - 1.0, 0.0));
  free(w, h, children)
}

/// A small icon button for the strip and bars.
fn tool(app: &App, icon: Icon, action: &str, on: bool) -> Widget {
  let look = if on { Look::Selected } else { Look::Flat };
  let mut b =
    ui::button_sized(&icon.text(), action, look, &app.theme, 28.0, 26.0);
  if !on {
    ui::ease_hover(&mut b, app.hover(action));
  }
  b
}

/// The strip of tabs, with the editor's buttons at its end.
fn strip(app: &App, pane: &EditorPane, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut tabs: Vec<Widget> = Vec::new();
  let mut used = 0.0;
  // Room for the buttons at the end.
  let room = width - 110.0;
  for (i, t) in pane.tabs.iter().enumerate() {
    let w = tab_widget(app, t, i == pane.active);
    let ww = match &w {
      Widget::Container { width, .. } => width.unwrap_or(100.0),
      _ => 100.0,
    };
    // Tabs that do not fit: the one on show always does.
    if used + ww > room && i != pane.active {
      continue;
    }
    used += ww;
    tabs.push(w);
  }
  let tab = pane.tab();
  let mut end = Vec::new();
  if tab.is_some_and(|t| t.markdown()) {
    let on = tab.is_some_and(|t| t.preview);
    end.push(tool(app, Icon::Eye, "editor:preview", on));
  }
  let (icon, action) = if pane.maximized {
    (Icon::PanelRight, "editor:max")
  } else {
    (Icon::Maximize2, "editor:max")
  };
  end.push(tool(app, icon, action, false));
  end.push(tool(app, Icon::PanelRightClose, "editor:hide", false));
  let mut row = vec![ui::row(0.0, STRIP_H, tabs), ui::spacer()];
  row.push(ui::row(2.0, STRIP_H, end));
  let mut strip = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Center,
      spacing: 0.0,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(chrome(theme)),
    row,
  );
  ui::set_height(&mut strip, STRIP_H);
  let line = {
    let mut l = rect(width, 1.0, c.border);
    if let Widget::Container { width: w, .. } = &mut l {
      *w = None;
    }
    l
  };
  ui::column(0.0, vec![strip, line])
}

/// The path of the document on show, its state, and its actions.
fn breadcrumb(app: &App, t: &EditorTab) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let size = 12.5;
  let mut r = Rich::new();
  let (icon, root) = match &t.kind {
    DocKind::Draft => (Icon::SquarePen, "Message"),
    DocKind::Instructions { .. } => (Icon::NotebookPen, "Instructions"),
    DocKind::Memory { .. } => (Icon::Brain, "Memory"),
    DocKind::File { .. } => (Icon::FolderOpen, project_name(app)),
  };
  r = r
    .icon(icon, doc_color(t))
    .add(&format!(" {root}"), c.text_secondary);
  if t.kind != DocKind::Draft {
    let parts: Vec<&str> = t
      .path
      .split(['/', '\\'])
      .filter(|p| !p.is_empty())
      .collect();
    for (i, part) in parts.iter().enumerate() {
      r = r
        .add("  ", c.text_disabled)
        .icon(Icon::ChevronRight, c.text_disabled);
      if i + 1 == parts.len() {
        r = r.add(" ", c.text).bold(part, c.text);
      } else {
        r = r.add(&format!(" {part}"), c.text_secondary);
      }
    }
  }
  let mut row = vec![r.label(size)];
  if t.loading {
    row.push(
      Rich::new()
        .spinner(c.info)
        .add(" Opening…", c.text_secondary)
        .label(size),
    );
  } else if t.saving && app.model.editor_save_waits(t.key) {
    // The turn has the file tools: the save comes after it.
    row.push(
      Rich::new()
        .icon(Icon::Clock, c.info)
        .add(" Saves after this turn", c.text_secondary)
        .label(size),
    );
  } else if t.saving {
    row.push(
      Rich::new()
        .spinner(c.info)
        .add(" Saving…", c.text_secondary)
        .label(size),
    );
  } else if let Some(why) = &t.read_only {
    let short = ui::fit(why, FontFace::Sans, 12.0, 320.0);
    row.push(
      Rich::new()
        .icon(Icon::Lock, pal().orange)
        .add(" Read-only", pal().orange)
        .add(&format!(" · {short}"), c.text_disabled)
        .label(12.0),
    );
  }
  row.push(ui::spacer());
  match &t.kind {
    DocKind::Draft => {
      row.push(
        super::hint_line(&[("Ctrl+Enter", "sends"), ("Ctrl+S", "back")], theme)
          .label(11.5),
      );
      row.push(small_button(
        app,
        Icon::CornerDownLeft,
        "Back to the message",
        "editor:apply",
        Look::Flat,
      ));
      row.push(small_button(
        app,
        Icon::SendHorizontal,
        "Send",
        "editor:send",
        Look::Primary,
      ));
    }
    _ if t.read_only.is_none() && !t.loading => {
      let look = if t.dirty() { Look::Normal } else { Look::Flat };
      row.push(small_button(app, Icon::Check, "Save", "editor:save", look));
    }
    _ => {}
  }
  let mut w = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 10.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(paper(theme)),
    row,
  );
  if let Widget::Container { padding, .. } = &mut w {
    *padding = 4.0;
  }
  ui::set_height(&mut w, CRUMB_H);
  pad_x(w, 10.0)
}

/// The project's folder name, for the breadcrumb.
fn project_name(app: &App) -> &str {
  app
    .dir
    .as_ref()
    .and_then(|d| d.file_name())
    .and_then(|n| n.to_str())
    .unwrap_or("project")
}

/// A compact button with an icon and text.
fn small_button(
  app: &App,
  icon: Icon,
  text: &str,
  action: &str,
  look: Look,
) -> Widget {
  let label = ui::with_icon(icon, text);
  let w = fonts::measure(FontFace::Sans, 16.0, &label).ceil() * 0.85 + 22.0;
  let mut b = ui::button_sized(&label, action, look, &app.theme, w, 24.0);
  if look == Look::Flat {
    ui::ease_hover(&mut b, app.hover(action));
  }
  b
}

/// `w` with `x` pixels of room left and right.
fn pad_x(w: Widget, x: f32) -> Widget {
  let h = match &w {
    Widget::Container { height, .. } => *height,
    _ => None,
  };
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![rect_gap(x), flexed(w), rect_gap(x)],
  );
  if let Some(h) = h {
    ui::set_height(&mut row, h);
  }
  row
}

fn rect_gap(w: f32) -> Widget {
  let mut s = ui::spacer_fixed(1.0);
  if let Widget::Container { width, height, .. } = &mut s {
    *width = Some(w);
    *height = None;
  }
  s
}

fn flexed(mut w: Widget) -> Widget {
  ui::set_flex(&mut w, 1.0);
  w
}

/// A bar with a message and buttons (unsaved changes, a conflict, a
/// file that could not be read).
fn notice_bar(
  app: &App,
  icon: Icon,
  color: Color,
  text: &str,
  buttons: Vec<Widget>,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut row = vec![
    Rich::new()
      .icon(icon, color)
      .add(&format!("  {text}"), c.text)
      .label(13.0),
    ui::spacer(),
  ];
  row.extend(buttons);
  let mut w = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 8.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    6.0,
    BoxStyle::fill(mix(chrome(theme), color, 0.12)),
    row,
  );
  ui::set_height(&mut w, 36.0);
  pad_x(w, 0.0)
}

/// A one-line field of the bars.
fn bar_field(
  id: &str,
  value: &str,
  placeholder: &str,
  width: f32,
  app: &App,
) -> Widget {
  let theme = &app.theme;
  let mut f = Widget::text_area(id);
  if let Widget::TextArea {
    placeholder: ph,
    max_lines,
    min_lines,
    style,
    value: v,
    width: w,
    submit,
    clear_on_submit,
    font,
    font_size,
    ..
  } = &mut f
  {
    *ph = placeholder.into();
    *max_lines = 1;
    *min_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 5.0;
    style.idle.corner_radii = [4.0; 4];
    style.focused.corner_radii = [4.0; 4];
    *v = value.to_string();
    *w = Some(width);
    *submit = SubmitMode::Enter;
    *clear_on_submit = false;
    *font = Some(fonts::FIRA_CODE.into());
    *font_size = 13.0;
  }
  f
}

/// The find bar (and its replace row).
fn find_bar(app: &App, pane: &EditorPane, width: f32) -> Option<Widget> {
  let f = pane.find.as_ref()?;
  let theme = &app.theme;
  let c = &theme.colors;
  let field_w = (width * 0.4).clamp(180.0, 340.0);
  let count = if let Some(e) = &f.error {
    Rich::new().icon(Icon::CircleAlert, c.error).add(
      &format!(" {}", ui::fit(e, FontFace::Sans, 12.0, 200.0)),
      c.error,
    )
  } else if f.query.text.is_empty() {
    Rich::new().add("", c.text_disabled)
  } else if f.matches.is_empty() {
    Rich::new().add("No results", pal().coral)
  } else {
    let n = f.matches.len();
    let more = if n >= editing::MATCH_LIMIT { "+" } else { "" };
    match f.current {
      Some(i) => {
        Rich::new().add(&format!("{} of {n}{more}", i + 1), c.text_secondary)
      }
      None => Rich::new().add(&format!("{n}{more} found"), c.text_secondary),
    }
  };
  let opt = |label: &str, action: &str, on: bool| {
    let look = if on { Look::Selected } else { Look::Flat };
    let mut b = ui::button_sized(label, action, look, theme, 30.0, 26.0);
    if !on {
      ui::ease_hover(&mut b, app.hover(action));
    }
    b
  };
  let row1 = ui::row(
    4.0,
    30.0,
    vec![
      tool(
        app,
        if f.replacing {
          Icon::ChevronDown
        } else {
          Icon::ChevronRight
        },
        "editor:replace",
        false,
      ),
      bar_field(FIND_ID, &f.query.text, "Find", field_w, app),
      opt("Aa", "editor:find-opt:case", f.query.case),
      opt("ab", "editor:find-opt:word", f.query.word),
      opt(".*", "editor:find-opt:regex", f.query.regex),
      count.label(12.0),
      ui::spacer(),
      tool(app, Icon::ArrowUp, "editor:find-prev", false),
      tool(app, Icon::ArrowDownToLine, "editor:find-next", false),
      tool(app, Icon::X, "editor:find-close", false),
    ],
  );
  let mut rows = vec![row1];
  if f.replacing {
    rows.push(ui::row(
      4.0,
      30.0,
      vec![
        rect_gap(28.0),
        bar_field(REPLACE_ID, &f.replace, "Replace", field_w, app),
        small_button(
          app,
          Icon::Pencil,
          "Replace",
          "editor:replace-one",
          Look::Flat,
        ),
        small_button(
          app,
          Icon::CheckCheck,
          "All",
          "editor:replace-all",
          Look::Flat,
        ),
        ui::spacer(),
      ],
    ));
  }
  let mut w = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 4.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    5.0,
    BoxStyle::fill(chrome(theme)),
    rows,
  );
  ui::set_height(&mut w, if f.replacing { 74.0 } else { 40.0 });
  Some(pad_x(w, 0.0))
}

/// The go-to-line bar.
fn goto_bar(app: &App, pane: &EditorPane) -> Option<Widget> {
  let typed = pane.goto.as_ref()?;
  let t = pane.tab()?;
  let theme = &app.theme;
  let c = &theme.colors;
  let n = editing::line_count(&t.text);
  let row = ui::row(
    8.0,
    30.0,
    vec![
      Rich::new()
        .icon(Icon::ArrowRight, c.text_secondary)
        .add("  Go to line", c.text)
        .label(13.0),
      bar_field(GOTO_ID, typed, "line, or line:column", 200.0, app),
      Rich::new()
        .add(&format!("1 to {n}"), c.text_disabled)
        .label(12.0),
      ui::spacer(),
      tool(app, Icon::X, "editor:find-close", false),
    ],
  );
  let mut w = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    5.0,
    BoxStyle::fill(chrome(theme)),
    vec![row],
  );
  ui::set_height(&mut w, 40.0);
  Some(pad_x(w, 0.0))
}

/// The text field of tab `t`.
fn text_field(app: &App, t: &EditorTab) -> Widget {
  let theme = &app.theme;
  let mut area = Widget::text_area(t.field());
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
    read_only,
    flex,
    ..
  } = &mut area
  {
    *placeholder = match &t.kind {
      DocKind::Draft => "Write your message; Markdown works.",
      _ if t.loading => "",
      _ => "Empty",
    }
    .into();
    *min_lines = 1;
    *max_lines = 1;
    *style = TextAreaStyle::editor(theme);
    style.padding = 8.0;
    *value = t.text.clone();
    *submit = SubmitMode::Never;
    *monospace = true;
    *clear_on_submit = false;
    *font_size = ui::text_sizes().code_px(14.0);
    *read_only = t.read_only.is_some() || t.loading;
    *flex = 1.0;
  }
  let hl = match &t.kind {
    DocKind::File { path } => {
      highlight::file_editor(path, &theme.name, t.window)
    }
    _ => highlight::markdown_editor(&theme.name),
  };
  let indent = if editing::indent_label(&t.text) == "Spaces: 4" {
    4
  } else {
    2
  };
  code_field(app, &mut area, hl, indent);
  if let Widget::TextArea { style, .. } = &mut area {
    // Flat: the surface around it is the frame.
    let bg = paper(theme);
    style.idle = BoxStyle::fill(bg);
    style.focused = BoxStyle::fill(bg);
    style.gutter_background = mix(chrome(theme), bg, 0.5);
  }
  area
}

/// Markdown's preview of `t`, beside the text.
fn preview(app: &App, t: &EditorTab) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let shown = if t.text.trim().is_empty() {
    "*Nothing to show yet.*".to_string()
  } else {
    t.text.clone()
  };
  let md = ui::markdown(
    Some(format!("editor-preview:{}", t.key)),
    &shown,
    small_md(theme, c.text, 14.0),
  );
  let mut card = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    16.0,
    BoxStyle::fill(paper(theme)),
    vec![md],
  );
  if let Widget::Container { scrollable, id, .. } = &mut card {
    *scrollable = true;
    *id = Some(format!("editor-preview-box:{}", t.key));
  }
  ui::set_flex(&mut card, 1.0);
  card
}

/// The status bar of tab `t`.
fn status(app: &App, t: &EditorTab) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let size = 12.0;
  let state = app
    .interaction
    .text_edit(&t.field())
    .filter(|s| s.editor.text() == t.text);
  // Without a state yet the caret is at the end, as gloomy draws it.
  let end = t.text.len();
  let (cursor, anchor) =
    state.map_or((end, end), |s| (s.editor.cursor(), s.editor.anchor()));
  let (line, col) = editing::line_col(&t.text, cursor);
  let mut left = Rich::new();
  left = if t.loading {
    left.add("Opening…", c.text_secondary)
  } else if t.error.is_some() {
    left
      .icon(Icon::CircleAlert, c.error)
      .add(" Not opened", c.error)
  } else if t.read_only.is_some() {
    left
      .icon(Icon::Lock, pal().orange)
      .add(" Read-only", c.text_secondary)
  } else if t.kind == DocKind::Draft {
    let words = t.text.split_whitespace().count();
    left.icon(Icon::SquarePen, c.text_secondary).add(
      &format!(" {words} word{}", if words == 1 { "" } else { "s" }),
      c.text_secondary,
    )
  } else if t.dirty() {
    left
      .add("●", pal().khaki)
      .add(" Unsaved changes", c.text_secondary)
  } else {
    left
      .icon(Icon::Check, c.success)
      .add(" Saved", c.text_secondary)
  };
  let mut pieces: Vec<(String, Option<&str>)> = Vec::new();
  let mut pos = format!("Ln {line}, Col {col}");
  if cursor != anchor {
    let n = editing::chars_between(&t.text, cursor, anchor);
    pos.push_str(&format!(" ({n} selected)"));
  }
  pieces.push((pos, Some("editor:goto")));
  pieces.push((editing::indent_label(&t.text), None));
  pieces.push(("UTF-8".into(), None));
  pieces.push((if t.crlf { "CRLF" } else { "LF" }.into(), None));
  let lang = match &t.kind {
    DocKind::File { path } => highlight::language_name(path),
    _ => "Markdown".into(),
  };
  pieces.push((lang, None));
  let wrap = if app.settings.editor_wrap {
    "Wrap"
  } else {
    "No wrap"
  };
  pieces.push((wrap.into(), Some("editor-opt:wrap")));
  pieces.push((format!("{} %", app.settings.zoom), None));
  let mut row = vec![left.label(size), ui::spacer()];
  for (text, action) in pieces {
    let w = fonts::measure(FontFace::Sans, size, &text).ceil() + 14.0;
    let label = at(
      ui::label(&text, size, c.text_secondary),
      7.0,
      (STATUS_H - size * 1.35) * 0.5,
    );
    let mut parts = Vec::new();
    if let Some(a) = action {
      parts.push(ui::hotspot(a, 0.0, 1.0, w, STATUS_H - 2.0, theme));
    }
    parts.push(label);
    row.push(free(w, STATUS_H, parts));
  }
  let mut w = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 0.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(chrome(theme)),
    row,
  );
  ui::set_height(&mut w, STATUS_H);
  let line = rect(1.0, 1.0, c.border);
  let mut line = line;
  if let Widget::Container { width, .. } = &mut line {
    *width = None;
  }
  ui::column(0.0, vec![line, pad_x(w, 8.0)])
}

/// The editor's surface, `width` wide (None: it takes what the row
/// leaves).
pub fn surface(app: &App, width: f32) -> Option<Widget> {
  let pane = app.editor()?;
  if !app.editor_shown() {
    return None;
  }
  let theme = &app.theme;
  let c = &theme.colors;
  let t = pane.tab()?;
  let mut children = vec![strip(app, pane, width)];
  children.push(breadcrumb(app, t));
  if let Some(key) = pane.confirm_close
    && let Some(ct) = pane.tabs.iter().find(|x| x.key == key)
  {
    children.push(notice_bar(
      app,
      Icon::CircleAlert,
      pal().khaki,
      &format!("“{}” has unsaved changes.", ct.title),
      vec![
        small_button(
          app,
          Icon::Check,
          "Save",
          "editor:save-close",
          Look::Primary,
        ),
        small_button(
          app,
          Icon::Trash2,
          "Discard",
          &format!("editor:discard:{key}"),
          Look::Danger,
        ),
        small_button(app, Icon::X, "Cancel", "editor:keep", Look::Flat),
      ],
    ));
  }
  if t.conflict.is_some() {
    children.push(notice_bar(
      app,
      Icon::TriangleAlert,
      pal().orange,
      "Changed elsewhere since it was opened; nothing was saved.",
      vec![
        small_button(
          app,
          Icon::RotateCcw,
          "Reload",
          "editor:reload",
          Look::Flat,
        ),
        small_button(
          app,
          Icon::Check,
          "Overwrite",
          "editor:overwrite",
          Look::Danger,
        ),
      ],
    ));
  }
  if t.changed.is_some() && t.conflict.is_none() {
    let text = if t.dirty() {
      "Changed on disk while open (your edits are not saved yet)."
    } else {
      "Changed on disk while open."
    };
    children.push(notice_bar(
      app,
      Icon::RefreshCw,
      c.info,
      text,
      vec![
        small_button(
          app,
          Icon::RotateCcw,
          "Reload",
          "editor:reload-changed",
          Look::Flat,
        ),
        small_button(
          app,
          Icon::X,
          "Keep mine",
          "editor:keep-changed",
          Look::Flat,
        ),
      ],
    ));
  }
  if let Some(e) = &t.error {
    children.push(notice_bar(
      app,
      Icon::CircleX,
      c.error,
      &ui::fit(e, FontFace::Sans, 13.0, width - 80.0),
      Vec::new(),
    ));
  }
  if let Some(f) = find_bar(app, pane, width) {
    children.push(f);
  }
  if let Some(g) = goto_bar(app, pane) {
    children.push(g);
  }
  // The field and the marks over it, in a free layout: the app sizes
  // the field to the holder after the layout (see `app/editor.rs`).
  let field = text_field(app, t);
  let mut holder = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(paper(theme)),
    vec![field],
  );
  ui::set_id(&mut holder, BODY_HOLDER);
  ui::set_flex(&mut holder, 1.0);
  let body = if t.preview && t.markdown() {
    let mut row = ui::container(
      Layout {
        direction: Direction::Row,
        align_items: Align::Stretch,
        ..Layout::default()
      },
      0.0,
      BoxStyle::default(),
      vec![holder, rect_v(c.border), preview(app, t)],
    );
    ui::set_flex(&mut row, 1.0);
    row
  } else {
    holder
  };
  children.push(body);
  children.push(status(app, t));
  let mut s = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(paper(theme)),
    children,
  );
  if let Widget::Container { width: w, id, .. } = &mut s {
    *w = Some(width);
    *id = Some(SURFACE_ID.into());
  }
  // The line between the conversation and the editor.
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![rect_v(c.border), s],
  );
  if let Widget::Container { width: w, .. } = &mut row {
    *w = Some(width + 1.0);
  }
  Some(row)
}

/// A vertical line that takes the row's height.
fn rect_v(color: Color) -> Widget {
  let mut r =
    ui::container(Layout::default(), 0.0, BoxStyle::fill(color), Vec::new());
  if let Widget::Container { width, .. } = &mut r {
    *width = Some(1.0);
  }
  r
}
