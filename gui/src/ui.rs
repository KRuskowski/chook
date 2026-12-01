//! Small builders for gloomy widgets: labels measured to their text,
//! coloured rich labels, icons, buttons, containers and clickable rows.

pub use gloomy_core::Icon;
use gloomy_core::fonts::{self, FontFace};
use gloomy_core::layout::{Align, Direction, Justify, Layout};
use gloomy_core::style::{BoxStyle, ButtonStyle};
use gloomy_core::theme::{linear_to_srgb, mix, with_alpha};
use gloomy_core::widget::Color;
use gloomy_core::{MarkdownStyle, Theme, Widget};

use crate::highlight;
use crate::sizes::TextSizes;

/// `#rrggbb` of a linear colour, for rich text markup.
pub fn hex(c: Color) -> String {
  let ch = |v: f32| (linear_to_srgb(v).clamp(0.0, 1.0) * 255.0).round() as u8;
  format!("#{:02x}{:02x}{:02x}", ch(c.0), ch(c.1), ch(c.2))
}

/// Text that cannot be read as rich text markup.
pub fn plain(text: &str) -> String {
  text.replace('<', "‹").replace('>', "›")
}

/// What stands in front of a text: an icon, or the spinner that turns
/// while something loads (gloomy's `spinner`; a still loader icon would
/// look stuck).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
  Icon(Icon),
  Spinner,
}

impl From<Icon> for Sign {
  fn from(icon: Icon) -> Sign {
    Sign::Icon(icon)
  }
}

impl std::fmt::Display for Sign {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Sign::Icon(icon) => write!(f, "{icon}"),
      Sign::Spinner => write!(f, "{}", gloomy_core::spinner::GLYPH),
    }
  }
}

/// A line of coloured pieces, kept with its plain text for measuring.
#[derive(Debug, Clone, Default)]
pub struct Rich {
  markup: String,
  text: String,
}

impl Rich {
  pub fn new() -> Rich {
    Rich::default()
  }

  /// Appends `text` in `color`.
  pub fn add(mut self, text: &str, color: Color) -> Rich {
    let t = plain(text);
    self
      .markup
      .push_str(&format!("<color=\"{}\">{t}</color>", hex(color)));
    self.text.push_str(&t);
    self
  }

  /// Appends `icon` (or a spinner) in `color` and a space after it.
  pub fn icon(self, icon: impl Into<Sign>, color: Color) -> Rich {
    self.add(&format!("{} ", icon.into()), color)
  }

  /// Appends a spinner in `color` and a space after it.
  pub fn spinner(self, color: Color) -> Rich {
    self.icon(Sign::Spinner, color)
  }

  /// Appends `keys` as a keycap (a small bordered box, gloomy's
  /// `<kbd>`) in `color`.
  pub fn kbd(mut self, keys: &str, color: Color) -> Rich {
    let k = plain(keys);
    self
      .markup
      .push_str(&format!("<kbd><color=\"{}\">{k}</color></kbd>", hex(color)));
    self.text.push_str(&k);
    self
  }

  /// Appends `text` in `color`, bold.
  pub fn bold(mut self, text: &str, color: Color) -> Rich {
    let t = plain(text);
    self
      .markup
      .push_str(&format!("<b><color=\"{}\">{t}</color></b>", hex(color)));
    self.text.push_str(&t);
    self
  }

  pub fn is_empty(&self) -> bool {
    self.text.is_empty()
  }

  /// This line followed by `other`.
  pub fn append(mut self, other: Rich) -> Rich {
    self.markup.push_str(&other.markup);
    self.text.push_str(&other.text);
    self
  }

  pub fn text(&self) -> &str {
    &self.text
  }

  /// The width of this line at `size`, as gloomy draws it (keycaps
  /// with their boxes).
  pub fn width(&self, size: f32) -> f32 {
    use gloomy_core::rich_text::{RichText, TextStyle};
    let style = TextStyle {
      font_size: Some(size),
      ..Default::default()
    };
    RichText::parse(&self.markup, style).width(size)
  }

  /// A label of this line at `size`.
  pub fn label(&self, size: f32) -> Widget {
    let mut w = Widget::label(self.markup.clone());
    if let Widget::Label {
      size: s,
      width,
      height,
      ..
    } = &mut w
    {
      *s = size;
      *width = self.width(size).ceil() + 2.0;
      *height = (size * 1.35).ceil();
    }
    w
  }
}

/// A one-line label measured to its text.
pub fn label(text: &str, size: f32, color: Color) -> Widget {
  label_in(text, size, color, None)
}

/// A one-line label in a font (`bold`, `mono`, ...).
pub fn label_in(
  text: &str,
  size: f32,
  color: Color,
  font: Option<&str>,
) -> Widget {
  let face = match font {
    Some("bold") => FontFace::SansBold,
    Some("mono") => FontFace::Mono,
    Some("italic") => FontFace::SansItalic,
    _ => FontFace::Sans,
  };
  let text = plain(text);
  let mut w = Widget::label(text.clone());
  if let Widget::Label {
    size: s,
    color: c,
    width,
    height,
    font: f,
    ..
  } = &mut w
  {
    *s = size;
    *c = color;
    *width = fonts::measure(face, size, &text).ceil() + 2.0;
    *height = (size * 1.35).ceil();
    *f = font.map(str::to_string);
  }
  w
}

/// `icon` (or a spinner) alone, in a square of `size` pixels.
pub fn icon(icon: impl Into<Sign>, size: f32, color: Color) -> Widget {
  match icon.into() {
    Sign::Icon(icon) => gloomy_core::icons::icon_label(icon, size, color),
    Sign::Spinner => Widget::spinner(size, color),
  }
}

/// `text` with `icon` (or a spinner) in front, for buttons.
pub fn with_icon(icon: impl Into<Sign>, text: &str) -> String {
  let icon = icon.into();
  if text.is_empty() {
    icon.to_string()
  } else {
    format!("{icon}  {text}")
  }
}

/// A button with `icon` (or a spinner) in front of `text`, or alone.
pub fn icon_button(
  icon: impl Into<Sign>,
  text: &str,
  action: &str,
  look: Look,
  theme: &Theme,
) -> Widget {
  let label = with_icon(icon, text);
  let width = if text.is_empty() {
    34.0
  } else {
    button_width(&label)
  };
  button_sized(&label, action, look, theme, width, 32.0)
}

/// Fades a button's resting fill towards its hover fill by `hover`
/// (0 to 1), for hover feedback that eases in and out.
pub fn ease_hover(button: &mut Widget, hover: f32) {
  if let Widget::Button { style, .. } = button {
    let idle = style.idle.background.unwrap_or((0.0, 0.0, 0.0, 0.0));
    let over = style.hover.background.unwrap_or(idle);
    let c = (
      idle.0 + (over.0 - idle.0) * hover,
      idle.1 + (over.1 - idle.1) * hover,
      idle.2 + (over.2 - idle.2) * hover,
      idle.3 + (over.3 - idle.3) * hover,
    );
    style.idle.background = Some(c);
    style.hover.background = Some(c);
  }
}

/// [`ease_hover`] for a [`clickable_row`] (its button comes first).
pub fn ease_hover_row(row: &mut Widget, hover: f32) {
  if let Widget::Container { children, .. } = row
    && let Some(b) = children.first_mut()
  {
    ease_hover(b, hover);
  }
}

/// How a button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
  /// The main action: filled with the primary colour.
  Primary,
  /// A plain button on the surface colour.
  Normal,
  /// No fill until hovered.
  Flat,
  /// A destructive action.
  Danger,
  /// A chosen option in a row of options.
  Selected,
}

/// The width a button needs for `text`.
pub fn button_width(text: &str) -> f32 {
  fonts::measure(FontFace::Sans, 16.0, text).ceil() + 28.0
}

/// A button reporting `action`.
pub fn button(text: &str, action: &str, look: Look, theme: &Theme) -> Widget {
  button_sized(text, action, look, theme, button_width(text), 32.0)
}

pub fn button_sized(
  text: &str,
  action: &str,
  look: Look,
  theme: &Theme,
  width: f32,
  height: f32,
) -> Widget {
  let c = &theme.colors;
  let (bg, fg) = match look {
    Look::Primary => (c.primary, c.background),
    Look::Normal => (c.hover, c.text),
    Look::Flat => (with_alpha(c.hover, 0.0), c.text_secondary),
    Look::Danger => (mix(c.error, c.background, 0.55), c.text),
    Look::Selected => (mix(c.hover, c.primary, 0.12), c.text),
  };
  let hover = if look == Look::Flat {
    c.hover
  } else {
    mix(bg, c.text, 0.15)
  };
  Widget::Button {
    text: text.to_string(),
    action: action.to_string(),
    bounds: Default::default(),
    style: ButtonStyle {
      idle: BoxStyle::fill(bg).with_radius(6.0),
      hover: BoxStyle::fill(hover).with_radius(6.0),
      active: BoxStyle::fill(mix(bg, c.text, 0.25)).with_radius(6.0),
      disabled: BoxStyle::fill(c.surface).with_radius(6.0),
      text_color: fg,
    },
    width: Some(width),
    height: Some(height),
    disabled: false,
    layout: Layout::default(),
    flex: 0.0,
    grid_col: None,
    grid_row: None,
    col_span: 1,
    row_span: 1,
    font: (look == Look::Primary).then(|| "bold".to_string()),
  }
}

/// A container with the given layout, padding, style and children.
pub fn container(
  layout: Layout,
  padding: f32,
  style: BoxStyle,
  children: Vec<Widget>,
) -> Widget {
  let mut w = Widget::container();
  if let Widget::Container {
    layout: l,
    padding: p,
    style: s,
    children: c,
    ..
  } = &mut w
  {
    *l = layout;
    *p = padding;
    *s = style;
    *c = children;
  }
  w
}

/// A column whose children take its full width.
pub fn column(spacing: f32, children: Vec<Widget>) -> Widget {
  container(
    Layout {
      direction: Direction::Column,
      spacing,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  )
}

/// A row of fixed `height`, children centred vertically.
pub fn row(spacing: f32, height: f32, children: Vec<Widget>) -> Widget {
  let mut w = container(
    Layout {
      direction: Direction::Row,
      spacing,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  set_height(&mut w, height);
  w
}

/// A row with its children pushed to the end.
pub fn row_end(spacing: f32, height: f32, children: Vec<Widget>) -> Widget {
  let mut w = row(spacing, height, children);
  if let Widget::Container { layout, .. } = &mut w {
    layout.justify_content = Justify::End;
  }
  w
}

pub fn set_height(w: &mut Widget, h: f32) {
  if let Widget::Container { height, .. } = w {
    *height = Some(h);
  }
}

pub fn set_flex(w: &mut Widget, f: f32) {
  match w {
    Widget::Container { flex, .. }
    | Widget::Markdown { flex, .. }
    | Widget::VirtualList { flex, .. }
    | Widget::TextArea { flex, .. }
    | Widget::Spacer { flex, .. }
    | Widget::Label { flex, .. } => *flex = f,
    _ => {}
  }
}

pub fn set_id(w: &mut Widget, new: &str) {
  if let Widget::Container { id, .. } = w {
    *id = Some(new.to_string());
  }
}

/// Empty space `h` high (in a column).
pub fn spacer_fixed(h: f32) -> Widget {
  let mut s =
    container(Layout::default(), 0.0, BoxStyle::default(), Vec::new());
  set_height(&mut s, h);
  s
}

/// Flexible empty space.
pub fn spacer() -> Widget {
  let mut s =
    container(Layout::default(), 0.0, BoxStyle::default(), Vec::new());
  set_flex(&mut s, 1.0);
  s
}

thread_local! {
  /// The text sizes the views build with: the app sets them from its
  /// settings before each rebuild (see `App::rebuild`).
  static TEXT_SIZES: std::cell::Cell<TextSizes> =
    std::cell::Cell::new(TextSizes::default());
}

/// Sets the text sizes the views build with from now on.
pub fn set_text_sizes(sizes: TextSizes) {
  TEXT_SIZES.with(|s| s.set(sizes));
}

/// The text sizes the views build with.
pub fn text_sizes() -> TextSizes {
  TEXT_SIZES.with(|s| s.get())
}

/// The Markdown style of the transcript, from the theme: code at the
/// chosen code size (in proportion to the text around it).
pub fn markdown_style(theme: &Theme) -> MarkdownStyle {
  let mut s = MarkdownStyle::from_theme(theme);
  s.code_block_background = gloomy_core::srgb_hex("#121212");
  s.show_code_language = true;
  // Fira Code's letters are smaller than Liberation Mono's at the same
  // size; at the full size they match the 0.92 the default was made
  // for. The chosen code size scales it.
  s.code_scale = text_sizes().code / crate::sizes::CODE_DEFAULT;
  s
}

/// The style of messages and answers: the text at the chosen
/// conversation size, its code at the chosen code size.
pub fn conversation_style(theme: &Theme) -> MarkdownStyle {
  let sizes = text_sizes();
  let mut s = markdown_style(theme);
  // Code at the code size whatever the text around it.
  let base = s.font_size;
  s.font_size = sizes.conversation_px(base);
  s.code_scale = sizes.code_px(base) / s.font_size;
  s
}

/// A Markdown widget; with an id its text can be selected and copied.
pub fn markdown(
  id: Option<String>,
  source: &str,
  style: MarkdownStyle,
) -> Widget {
  let mut w = Widget::markdown(source);
  if let Widget::Markdown {
    id: i,
    style: s,
    highlighter,
    ..
  } = &mut w
  {
    *i = id;
    *s = style;
    *highlighter = highlight::shared();
  }
  w
}

/// A row of `width` x `height` that reports `action` when clicked
/// anywhere, with `pieces` drawn at their x offsets. `selected` gives it
/// a highlight.
pub fn clickable_row(
  width: f32,
  height: f32,
  pieces: Vec<(f32, Widget)>,
  action: &str,
  selected: bool,
  theme: &Theme,
) -> Widget {
  let c = &theme.colors;
  let bg = if selected {
    mix(c.hover, c.primary, 0.06)
  } else {
    with_alpha(c.background, 0.0)
  };
  let mut children = Vec::new();
  // The button first: its fill is drawn under the text, and the text
  // labels are not hit-tested, so clicks reach it.
  let mut b = button_sized("", action, Look::Flat, theme, width, height);
  if let Widget::Button { style, bounds, .. } = &mut b {
    style.idle = BoxStyle::fill(bg).with_radius(6.0);
    style.hover = BoxStyle::fill(mix(c.hover, bg, 0.3)).with_radius(6.0);
    bounds.width = width;
    bounds.height = height;
  }
  children.push(b);
  for (x, mut piece) in pieces {
    if let Widget::Label {
      x: lx,
      y: ly,
      height: lh,
      ..
    } = &mut piece
    {
      *lx = x;
      *ly = ((height - *lh) * 0.5).max(0.0);
    }
    children.push(piece);
  }
  let mut w = container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container {
    width: w_,
    height: h_,
    ..
  } = &mut w
  {
    *w_ = Some(width);
    *h_ = Some(height);
  }
  w
}

/// A transparent button at `x`, `y` in a free-layout container: it
/// gives what is drawn on top a hover highlight, a tooltip and a click.
pub fn hotspot(
  action: &str,
  x: f32,
  y: f32,
  w: f32,
  h: f32,
  theme: &Theme,
) -> Widget {
  let c = &theme.colors;
  let mut b = button_sized("", action, Look::Flat, theme, w, h);
  if let Widget::Button { style, bounds, .. } = &mut b {
    style.idle = BoxStyle::fill(with_alpha(c.background, 0.0));
    style.hover = BoxStyle::fill(c.hover).with_radius(4.0);
    style.active = style.hover.clone();
    *bounds = gloomy_core::WidgetBounds {
      x,
      y,
      width: w,
      height: h,
    };
  }
  b
}

/// Shortens `text` with an ellipsis to fit `max` pixels.
///
/// The longest start of `text` that fits with the `…`, found by halving
/// (gloomy's `ellipsize` drops one character at a time and measures the
/// rest each time: seconds for a paragraph in a narrow row).
pub fn fit(text: &str, face: FontFace, size: f32, max: f32) -> String {
  use gloomy_core::fonts::measure;
  if measure(face, size, text) <= max {
    return text.to_string();
  }
  // Where each character ends; the text cut there, with the `…`.
  let ends: Vec<usize> =
    text.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
  let cut = |n: usize| -> String {
    let start = if n == 0 { "" } else { &text[..ends[n - 1]] };
    format!("{}…", start.trim_end())
  };
  // The most characters that fit: `lo` fits (or is 0), `hi` does not.
  let (mut lo, mut hi) = (0, ends.len());
  while hi - lo > 1 {
    let mid = (lo + hi) / 2;
    if measure(face, size, &cut(mid)) <= max {
      lo = mid;
    } else {
      hi = mid;
    }
  }
  if lo == 0 && measure(face, size, &cut(0)) > max {
    return String::new();
  }
  cut(lo)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn fit_cuts_where_gloomys_ellipsize_does_and_fast() {
    let text = "Ownership rules for parallel helpers: each helper edits \
                ONLY its own area. Nobody edits bindings/c/ or src/. ";
    for face in [FontFace::Sans, FontFace::SansBold, FontFace::Mono] {
      for max in [0.0, 5.0, 12.0, 40.0, 100.0, 233.0, 400.0, 2000.0] {
        assert_eq!(
          fit(text, face, 13.0, max),
          gloomy_core::tab_bar::ellipsize(text, face, 13.0, max),
          "{face:?} {max}"
        );
      }
    }
    assert_eq!(
      fit("äöü ß 文字", FontFace::Sans, 13.0, 30.0).chars().last(),
      Some('…')
    );
    // A long paragraph in a narrow row: a handful of measurements, not
    // one per character (which took seconds in a debug build).
    let long = text.repeat(40);
    let t = std::time::Instant::now();
    for _ in 0..20 {
      fit(&long, FontFace::Sans, 13.0, 300.0);
    }
    assert!(t.elapsed() < std::time::Duration::from_secs(2));
  }
}
