//! Attachments on screen: the chips of the files for the next message
//! (above the composer, with the paperclip and the screenshot button
//! beside it), the pictures and files of the conversation in its cards,
//! the lightbox that shows a picture larger, and the hint while files
//! are dragged over the window.

use super::*;
use crate::attach::{self, Draft};
use chook_protocol::{Attachment, AttachmentKind};

/// Tallest picture in a question's card.
const CARD_PICTURE_H: f32 = 132.0;
/// Widest picture in a card.
const CARD_PICTURE_W: f32 = 240.0;
/// Tallest picture under a tool's line.
const TOOL_PICTURE_H: f32 = 96.0;
/// Height of a chip.
const CHIP_H: f32 = 40.0;

/// An image widget showing the picture `key`, `w` x `h`.
pub fn picture(key: &str, w: f32, h: f32) -> Widget {
  Widget::Image {
    id: None,
    path: key.to_string(),
    bounds: gloomy_core::WidgetBounds::default(),
    width: w,
    height: h,
    flex: 0.0,
    grid_col: None,
    grid_row: None,
    col_span: 1,
    row_span: 1,
  }
}

/// A picture with a click: a frame that lights up under the pointer,
/// the picture on top.
fn clickable_picture(
  key: &str,
  w: f32,
  h: f32,
  action: &str,
  theme: &Theme,
) -> Widget {
  let c = &theme.colors;
  let mut frame = ui::hotspot(action, 0.0, 0.0, w + 6.0, h + 6.0, theme);
  if let Widget::Button { style, .. } = &mut frame {
    style.idle = BoxStyle::fill(c.surface)
      .with_radius(6.0)
      .with_border(c.border, 1.0);
    style.hover = BoxStyle::fill(c.hover)
      .with_radius(6.0)
      .with_border(c.primary, 1.5);
    style.active = style.hover.clone();
  }
  let mut pic = picture(key, w, h);
  set_bounds(&mut pic, 3.0, 3.0, w, h);
  let mut holder = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![frame, pic],
  );
  if let Widget::Container { width, height, .. } = &mut holder {
    *width = Some(w + 6.0);
    *height = Some(h + 6.0);
  }
  holder
}

/// A file of the conversation that is not a picture: its icon, name,
/// what it is and its size.
fn file_line(a: &Attachment, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let icon = match a.kind {
    AttachmentKind::Pdf => Icon::FileText,
    AttachmentKind::Text => Icon::File,
    AttachmentKind::Image => Icon::Image,
  };
  let mut r = Rich::new()
    .icon(icon, c.text_secondary)
    .add(&attach::describe(a), c.text_secondary);
  if let Some(d) = &a.document {
    // An indexed document: its line opens the Documents panel on it.
    let line = r.label(12.5);
    let open = ui::icon_button(
      Icon::BookOpen,
      "Documents",
      &format!("doc-open:{}", d.id),
      Look::Flat,
      theme,
    );
    return ui::row(8.0, 26.0, vec![line, open]);
  }
  if let Some(note) = &a.note {
    r = r.add(&format!("  ·  {note}"), c.text_disabled);
  }
  r.label(12.5)
}

/// The files of a card: pictures in a row (each opens larger), the
/// other files a line each. `entry` is the card's id, for the clicks.
pub fn card_files(
  entry: u64,
  files: &[Attachment],
  tool: bool,
  theme: &Theme,
) -> Option<Widget> {
  if files.is_empty() {
    return None;
  }
  let max_h = if tool { TOOL_PICTURE_H } else { CARD_PICTURE_H };
  let mut pictures = Vec::new();
  let mut lines = Vec::new();
  for (n, a) in files.iter().enumerate() {
    match attach::thumbnail_key(a) {
      Some((key, size)) => {
        // The thumbnail is at most 256 px; the image as sent decides the
        // shape.
        let shape = match (a.width, a.height) {
          (Some(w), Some(h)) => (w, h),
          _ => size,
        };
        let (w, h) = gloomy_core::images::fit(shape, CARD_PICTURE_W, max_h);
        pictures.push(clickable_picture(
          &key,
          w.round(),
          h.round(),
          &format!("picture:{entry}:{n}"),
          theme,
        ));
      }
      None => lines.push(file_line(a, theme)),
    }
  }
  let mut children = Vec::new();
  if !pictures.is_empty() {
    let h = pictures
      .iter()
      .filter_map(|p| match p {
        Widget::Container { height, .. } => *height,
        _ => None,
      })
      .fold(0.0f32, f32::max);
    let mut row = ui::row(8.0, h, pictures);
    if !tool && let Widget::Container { layout, .. } = &mut row {
      layout.justify_content = Justify::End;
    }
    children.push(row);
  }
  children.extend(lines);
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 6.0,
      align_items: if tool { Align::Start } else { Align::End },
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  ui::set_id(&mut col, &format!("e{entry}-files"));
  Some(col)
}

/// `~1.2k tokens`.
fn tokens_label(n: u64) -> String {
  if n >= 1000 {
    format!("~{:.1}k tokens", n as f64 / 1000.0)
  } else {
    format!("~{n} tokens")
  }
}

/// One chip: the thumbnail or the file's icon, the name, what it is,
/// its size and tokens, and a × that removes it.
fn chip(app: &App, i: usize, d: &Draft, model: &str) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let vision = app.model.vision();
  let blind = d.is_image() && vision == Some(false);
  let mut children = Vec::new();
  match &d.thumb {
    Some(key) => {
      let size = gloomy_core::images::size(key).unwrap_or((32, 32));
      let (w, h) = gloomy_core::images::fit(size, 30.0, 30.0);
      children.push(picture(key, w.round(), h.round()));
    }
    None => {
      let icon = match d.kind {
        attach::Kind::Pdf { .. } | attach::Kind::Office { .. } => {
          Icon::FileText
        }
        _ => Icon::File,
      };
      children.push(ui::icon(icon, 18.0, c.text_secondary));
    }
  }
  let documents = app
    .model
    .server
    .as_ref()
    .is_some_and(|s| s.capabilities.documents);
  let cost = if d.indexed(model, documents) {
    "will be indexed".to_string()
  } else {
    tokens_label(d.tokens(model, vision))
  };
  let mut text = Rich::new()
    .bold(&ui::fit(&d.name, FontFace::SansBold, 13.0, 220.0), c.text)
    .add(
      &format!(
        "  {}  ·  {}  ·  {cost}",
        d.what(),
        chook_protocol::attach::size_label(d.bytes.len() as u64),
      ),
      c.text_secondary,
    );
  if blind {
    text = text
      .add("  ·  ", c.text_disabled)
      .icon(Icon::EyeOff, c.warning);
  }
  children.push(text.label(12.5));
  let action = format!("detach:{i}");
  let mut x = ui::icon_button(Icon::X, "", &action, Look::Flat, theme);
  ui::ease_hover(&mut x, app.hover(&action));
  if let Widget::Button { bounds, .. } = &mut x {
    bounds.width = 26.0;
    bounds.height = 26.0;
  }
  children.push(x);
  let border = if blind {
    with_alpha(c.warning, 0.7)
  } else {
    c.border
  };
  let mut chip = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 8.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    5.0,
    BoxStyle::fill(c.surface)
      .with_radius(8.0)
      .with_border(border, 1.0),
    children,
  );
  ui::set_height(&mut chip, CHIP_H);
  ui::set_id(&mut chip, &format!("chip:{i}"));
  chip
}

/// The chips of the files for the next message, and a line when the
/// model does not see images; None without files (or in a helper's
/// view, where files do not go).
pub fn chips(app: &App) -> Option<Widget> {
  if app.drafts.is_empty() || app.model.tab != Tab::Main {
    return None;
  }
  let theme = &app.theme;
  let c = &theme.colors;
  let model = app
    .model
    .status
    .as_ref()
    .map(|s| s.model.clone())
    .unwrap_or_default();
  let mut chips: Vec<Widget> = app
    .drafts
    .iter()
    .enumerate()
    .map(|(i, d)| chip(app, i, d, &model))
    .collect();
  // Three chips a row.
  let mut rows = Vec::new();
  while !chips.is_empty() {
    let rest = chips.split_off(chips.len().min(3));
    rows.push(ui::row(8.0, CHIP_H, std::mem::replace(&mut chips, rest)));
  }
  let mut block = ui::column(6.0, rows);
  ui::set_id(&mut block, "chips");
  let mut children = vec![block];
  if app.drafts.iter().any(Draft::is_image) && app.model.vision() == Some(false)
  {
    children.push(
      Rich::new()
        .icon(Icon::EyeOff, c.warning)
        .add(
          &format!(
            "{model} does not see images: chook asks before sending \
             without them (Ctrl+M picks another model)"
          ),
          c.warning,
        )
        .label(12.5),
    );
  }
  Some(ui::column(6.0, children))
}

/// The paperclip and the screenshot button left of the composer, and
/// the editor (Ctrl+G).
pub fn composer_tools(app: &App) -> Vec<Widget> {
  let theme = &app.theme;
  let mut out = Vec::new();
  let main = app.model.tab == Tab::Main;
  for (icon, action, show) in [
    (Icon::Paperclip, "attach:pick", main),
    (Icon::Camera, "attach:screenshot", main),
    (Icon::Maximize2, "editor:open", true),
  ] {
    if !show {
      continue;
    }
    // As high as the field on one line and the Send button: their icons
    // sit on the field's middle, and on its last line when it grows (the
    // row lines them up at the bottom).
    let label = ui::with_icon(icon, "");
    let mut b = ui::button_sized(
      &label,
      action,
      Look::Flat,
      theme,
      36.0,
      crate::view::MORPH_H,
    );
    ui::ease_hover(&mut b, app.hover(action));
    out.push(b);
  }
  out
}

/// The tooltips of the composer's buttons.
pub fn tooltips() -> Vec<(&'static str, &'static str)> {
  vec![
    (
      "attach:pick",
      "Attach files: images, PDFs, text. Dropping them on the window or \
       pasting them (<kbd>Ctrl+V</kbd>) works too",
    ),
    (
      "attach:screenshot",
      "Take a screenshot and attach it: your desktop asks what to take",
    ),
    (
      "editor:open",
      "Write the message in the editor <kbd>Ctrl+G</kbd>",
    ),
  ]
}

/// A picture over the whole window, dimmed around it; a click anywhere
/// or Esc closes it.
pub fn lightbox(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let size = app.size;
  let Some((key, about)) = &app.lightbox else {
    return Widget::container();
  };
  let mut scrim =
    ui::hotspot("lightbox:close", 0.0, 0.0, size.x, size.y, theme);
  if let Widget::Button { style, .. } = &mut scrim {
    let dim = BoxStyle::fill((0.0, 0.0, 0.0, 0.82));
    style.idle = dim.clone();
    style.hover = dim.clone();
    style.active = dim;
  }
  let mut children = vec![scrim];
  let shape = gloomy_core::images::size(key).unwrap_or((1, 1));
  let (w, h) = gloomy_core::images::fit(shape, size.x - 120.0, size.y - 160.0);
  let (w, h) = (w.round(), h.round());
  let x = ((size.x - w) * 0.5).round();
  let y = ((size.y - 40.0 - h) * 0.5).round().max(20.0);
  let mut pic = picture(key, w, h);
  set_bounds(&mut pic, x, y, w, h);
  children.push(pic);
  let mut caption = Rich::new()
    .icon(Icon::Image, c.text_secondary)
    .add(about, c.text)
    .add("  ·  as the model got it  ·  ", c.text_secondary)
    .add("Esc", c.text_disabled)
    .label(13.0);
  let cw = (size.x - 40.0).max(100.0);
  if let Widget::Label {
    x: lx,
    y: ly,
    width,
    text_align,
    ..
  } = &mut caption
  {
    *lx = 20.0;
    *ly = y + h + 12.0;
    *width = cw;
    *text_align = gloomy_core::widget::TextAlign::Center;
  }
  children.push(caption);
  let mut close =
    ui::icon_button(Icon::X, "", "lightbox:close", Look::Normal, theme);
  set_bounds(&mut close, size.x - 50.0, 16.0, 34.0, 32.0);
  children.push(close);
  let mut root = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  size_root(&mut root, size);
  ui::set_id(&mut root, "lightbox");
  let shown = app.tween_from("lightbox-in", 0.0, 1.0, motion::POP);
  app.effect("lightbox", Effect::fade(shown));
  root
}

/// While files are dragged over the window: a hint over everything.
pub fn drop_layer(app: &App) -> Option<Widget> {
  if !app.drop_hover {
    return None;
  }
  let theme = &app.theme;
  let c = &theme.colors;
  let size = app.size;
  let text = Rich::new()
    .icon(Icon::Paperclip, c.primary)
    .bold("Drop to attach", c.text)
    .add("  ·  images, PDFs, text files", c.text_secondary)
    .label(16.0);
  let mut card = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Center,
      justify_content: Justify::Center,
      ..Layout::default()
    },
    20.0,
    BoxStyle::fill(with_alpha(c.background, 0.88))
      .with_radius(16.0)
      .with_border(c.primary, 2.0),
    vec![text],
  );
  set_bounds(&mut card, 24.0, 24.0, size.x - 48.0, size.y - 48.0);
  if let Widget::Container { width, height, .. } = &mut card {
    *width = Some(size.x - 48.0);
    *height = Some(size.y - 48.0);
  }
  let mut root = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![card],
  );
  size_root(&mut root, size);
  Some(root)
}
