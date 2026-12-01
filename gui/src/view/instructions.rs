//! The Instructions panel beside the transcript: the user's standing
//! instructions (`CHOOK.md`) for every session, the project's and the
//! folders', and the files of other AI tools chook reads too
//! (`AGENTS.md`, `CLAUDE.md`, ...), each in a Markdown editor (Fira
//! Code, Markdown colours, line numbers) with a Markdown preview, saved
//! with Ctrl+S. A save over a change made elsewhere is refused by
//! chook; the panel then offers to reload the other version or to
//! overwrite it.

use super::*;
use crate::model::InstructionsView;
use chook_protocol::{
  InstructionAuthor, InstructionFileInfo, InstructionScope, InstructionTool,
};

/// The text field of the Instructions panel.
pub const INSTR_ID: &str = "instructions";

/// What a file's button in the scope switch says.
fn scope_label(f: &InstructionFileInfo) -> (Icon, String) {
  if f.tool != InstructionTool::Chook {
    return match f.scope {
      InstructionScope::Global => {
        (Icon::User, format!("{} (you)", f.tool.label()))
      }
      _ => (Icon::Bot, f.id.clone()),
    };
  }
  match f.scope {
    InstructionScope::Global => (Icon::User, "Everywhere (you)".into()),
    InstructionScope::Project if f.id == "CHOOK.md" => {
      (Icon::FolderOpen, "This project".into())
    }
    InstructionScope::Project => (Icon::FolderOpen, f.id.clone()),
    InstructionScope::Folder => {
      let dir = f.id.strip_suffix("/CHOOK.md").unwrap_or(&f.id);
      (Icon::Folder, format!("{dir}/"))
    }
  }
}

/// A size for people: `204 B`, `1.2 KiB`.
fn kib(bytes: u64) -> String {
  if bytes < 1024 {
    format!("{bytes} B")
  } else if bytes.is_multiple_of(1024) {
    format!("{} KiB", bytes / 1024)
  } else {
    format!("{:.1} KiB", bytes as f64 / 1024.0)
  }
}

/// The panel's body (the panel itself, with its title, is
/// [`super::panel`]).
pub fn instructions_dialog(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let Some(view) = app.model.instructions() else {
    return Widget::container();
  };
  let mut children = Vec::new();
  let Some(list) = &view.list else {
    children.push(
      Rich::new()
        .spinner(c.info)
        .add("loading…", c.text_secondary)
        .label(13.0),
    );
    return ui::column(8.0, children);
  };
  if list.files.is_empty() {
    let why = view
      .error
      .clone()
      .or(list.off.clone())
      .unwrap_or_else(|| "no instruction files apply here".into());
    children.push(ui::markdown(
      Some("instr-off".into()),
      &format!("{} {why}", Icon::ShieldOff),
      small_md(theme, c.text_secondary, 13.5),
    ));
    return ui::column(8.0, children);
  }
  let (switch, switch_rows) = scope_switch(app, view, inner);
  children.push(switch);
  if let Some(why) = &list.off {
    children.push(
      Rich::new()
        .icon(Icon::Info, c.text_disabled)
        .add(
          &ui::fit(
            &format!("Not used in this session: {why}"),
            FontFace::Sans,
            12.5,
            inner - 20.0,
          ),
          c.text_disabled,
        )
        .label(12.5),
    );
  }
  let Some(file) = view.file(&view.selected) else {
    return ui::column(8.0, children);
  };
  let mut about = Rich::new().icon(Icon::FileText, c.text_disabled).add(
    &ui::fit(&file.path, FontFace::Sans, 12.5, inner * 0.6),
    c.text_secondary,
  );
  let who = match file.author {
    InstructionAuthor::User => "yours",
    InstructionAuthor::Repository => "from the repository",
  };
  about = about
    .add("  ·  ", c.text_disabled)
    .add(who, c.text_disabled);
  if file.tool != InstructionTool::Chook {
    about = about
      .add("  ·  ", c.text_disabled)
      .add(&format!("for {}", file.tool.label()), c.text_disabled);
  }
  if !file.exists {
    about = about
      .add("  ·  ", c.text_disabled)
      .add("not there yet", c.text_disabled);
  } else if file.loaded {
    about = about.add("  ·  ", c.text_disabled).add("in use", p.green);
  } else {
    about = about
      .add("  ·  ", c.text_disabled)
      .add("not in use", c.text_disabled);
  }
  children.push(about.label(12.5));
  let mut notes = 0.0;
  let unused = file.exists && !file.loaded;
  if let Some(why) = file.not_loaded.as_ref().filter(|_| unused) {
    notes += 22.0;
    children.push(
      Rich::new()
        .icon(Icon::Info, c.text_disabled)
        .add(
          &ui::fit(
            &format!("Not in use: {why}"),
            FontFace::Sans,
            12.5,
            inner - 20.0,
          ),
          c.text_disabled,
        )
        .label(12.5),
    );
  }
  let foreign = !matches!(
    file.tool,
    InstructionTool::Chook | InstructionTool::Agents | InstructionTool::Other
  );
  if foreign {
    notes += 22.0;
    let name = file.tool.label();
    children.push(
      Rich::new()
        .icon(Icon::Bot, c.text_disabled)
        .add(
          &ui::fit(
            &format!(
              "Written for {name}: the tools it names are {name}'s, not \
               chook's."
            ),
            FontFace::Sans,
            12.5,
            inner - 20.0,
          ),
          c.text_disabled,
        )
        .label(12.5),
    );
  }
  if file.author == InstructionAuthor::Repository {
    let mut s = small_md(theme, p.sand, 12.5);
    s.emphasis = Some(p.sand);
    children.push(ui::markdown(
      Some("instr-shared".into()),
      &format!(
        "{} Shared through the repository: everyone who uses it gets \
         these instructions, and chook tells the model they come from the \
         repository, not from you.",
        Icon::Users
      ),
      s,
    ));
  }
  if let Some(why) = view.error.as_ref().or(file.not_editable.as_ref()) {
    children.push(ui::markdown(
      Some("instr-error".into()),
      &format!("{} Cannot be edited here: {why}", Icon::ShieldOff),
      small_md(theme, c.warning, 13.0),
    ));
    return ui::column(8.0, children);
  }
  if view.doc.is_none() {
    children.push(
      Rich::new()
        .spinner(c.info)
        .add("reading…", c.text_secondary)
        .label(13.0),
    );
    return ui::column(8.0, children);
  }
  if let Some(conflict) = &view.conflict {
    children.push(conflict_card(app, &conflict.current, inner));
  }
  // The field takes the room the notes above it leave.
  let mut room = app.size.y - 400.0 - notes - 40.0 * (switch_rows - 1) as f32;
  if list.off.is_some() {
    room -= 22.0;
  }
  if file.author == InstructionAuthor::Repository {
    room -= 46.0;
  }
  if view.conflict.is_some() {
    room -= 112.0;
  }
  // (The row of switches under the field is 6 px taller than text.)
  room -= 6.0;
  // A line of the editor: 19 pixels at the default code size.
  let line_h = ui::text_sizes().code_px(19.0);
  let lines = (room / line_h).clamp(4.0, 30.0) as usize;
  if view.preview {
    let text = app.instr_text.trim();
    let shown = if text.is_empty() {
      "*Nothing to show yet.*".to_string()
    } else {
      app.instr_text.clone()
    };
    let mut preview = ui::markdown(
      Some("instr-preview".into()),
      &shown,
      small_md(theme, c.text, 13.5),
    );
    if let Widget::Markdown { width, .. } = &mut preview {
      *width = Some(inner - 40.0);
    }
    let mut card = ui::container(
      Layout {
        direction: Direction::Column,
        ..Layout::default()
      },
      10.0,
      BoxStyle::fill(c.background)
        .with_radius(8.0)
        .with_border(c.border, 1.0),
      vec![preview],
    );
    if let Widget::Container { height, .. } = &mut card {
      // As tall as the field it stands for, or a hair less: the panel
      // scrolls what does not fit, and a scroll bar for a pixel would
      // only be in the way.
      *height = Some(lines as f32 * line_h + 18.0);
    }
    children.push(card);
  } else {
    let mut field = Widget::text_area(INSTR_ID);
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
    } = &mut field
    {
      *placeholder = "How should chook work? Markdown, for example: \
                      Answer in German."
        .into();
      *min_lines = lines;
      *max_lines = lines;
      *style = TextAreaStyle::from_theme(theme);
      style.padding = 10.0;
      *value = app.instr_text.clone();
      *submit = SubmitMode::Never;
      *monospace = true;
      *clear_on_submit = false;
      *font_size = ui::text_sizes().code_px(14.0);
    }
    super::editor::markdown_field(app, &mut field);
    children.push(field);
  }
  children.push(footer(app, view, inner));
  ui::column(8.0, children)
}

/// One button per file, the one on show selected; a dot marks unsaved
/// changes. As many rows as `inner` needs; returns how many.
fn scope_switch(
  app: &App,
  view: &InstructionsView,
  inner: f32,
) -> (Widget, usize) {
  let theme = &app.theme;
  let mut rows: Vec<Vec<Widget>> = Vec::new();
  let mut buttons = Vec::new();
  let mut used = 0.0;
  for f in view.list.iter().flat_map(|l| &l.files) {
    let (icon, mut text) = scope_label(f);
    let unsaved = if f.id == view.selected {
      view.dirty(&app.instr_text)
    } else {
      view.drafts.contains_key(&f.id)
    };
    if unsaved {
      text.push_str(" •");
    }
    let look = if f.id == view.selected {
      Look::Selected
    } else {
      Look::Flat
    };
    let action = format!("instr-scope:{}", f.id);
    let width = ui::button_width(&ui::with_icon(icon, &text)) + 6.0;
    if used + width > inner && !buttons.is_empty() {
      rows.push(std::mem::take(&mut buttons));
      used = 0.0;
    }
    used += width;
    let mut b = ui::icon_button(icon, &text, &action, look, theme);
    if look == Look::Flat {
      ui::ease_hover(&mut b, app.hover(&action));
    }
    buttons.push(b);
  }
  rows.push(buttons);
  let count = rows.len();
  if count == 1 {
    return (ui::row(6.0, 34.0, rows.remove(0)), 1);
  }
  let rows = rows.into_iter().map(|r| ui::row(6.0, 34.0, r)).collect();
  (ui::column(6.0, rows), count)
}

/// The file changed elsewhere: reload it, or save over it.
fn conflict_card(app: &App, current: &str, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut first: String =
    current.lines().take(3).collect::<Vec<_>>().join(" / ");
  if first.trim().is_empty() {
    first = "(now empty)".into();
  }
  let text = Rich::new()
    .icon(Icon::TriangleAlert, c.warning)
    .bold("Changed elsewhere", c.warning)
    .add(" since you opened it.", c.text)
    .label(13.5);
  let other = Rich::new()
    .add("Now: ", c.text_disabled)
    .add(
      &ui::fit(&first, FontFace::Mono, 12.5, inner - 60.0),
      c.text_secondary,
    )
    .label(12.5);
  let buttons = ui::row_end(
    8.0,
    32.0,
    vec![
      ui::icon_button(
        Icon::RotateCcw,
        "Reload theirs",
        "instr-reload",
        Look::Normal,
        theme,
      ),
      ui::icon_button(
        Icon::Check,
        "Overwrite with mine",
        "instr-overwrite",
        Look::Danger,
        theme,
      ),
    ],
  );
  let mut card = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 6.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    10.0,
    BoxStyle::fill(with_alpha(c.warning, 0.10))
      .with_radius(8.0)
      .with_border(with_alpha(c.warning, 0.6), 1.0),
    vec![text, other, buttons],
  );
  ui::set_id(&mut card, "instr-conflict");
  let shown = app.tween_from("instr-conflict-in", 0.0, 1.0, motion::ARRIVE);
  app.effect(
    "instr-conflict",
    Effect::fade(shown).shifted(0.0, (1.0 - shown) * -8.0),
  );
  card
}

/// The byte counter and the keys, then Preview, Revert and Save.
fn footer(app: &App, view: &InstructionsView, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let used = app.instr_text.len() as u64;
  let limit = view.limit();
  let over = used > limit;
  let count = Rich::new()
    .add(
      &format!("{} of {}", kib(used), kib(limit)),
      if over { c.error } else { c.text_disabled },
    )
    .label(12.0);
  let keys = hint_line(
    &[
      ("Ctrl+S", "saves"),
      ("Ctrl+P", "preview"),
      ("Esc", "closes"),
    ],
    theme,
  )
  .label(12.0);
  let mut info = vec![count, keys];
  if !view.preview {
    // Line numbers and wrapping, small, at the end of the row.
    info.push(ui::spacer());
    info.extend(super::editor::switches(app, true));
  }
  let info = ui::row(14.0, 24.0, info);
  let dirty = view.dirty(&app.instr_text);
  let mut buttons = Vec::new();
  let (icon, text) = if view.preview {
    (Icon::Pencil, "Edit")
  } else {
    (Icon::Eye, "Preview")
  };
  // `/init`: the model proposes the project's file (or improvements).
  let has_project_file = view.list.as_ref().is_some_and(|l| {
    l.files
      .iter()
      .any(|f| matches!(f.id.as_str(), "CHOOK.md" | "AGENTS.md") && f.exists)
  });
  let init = if has_project_file {
    "Improve with chook"
  } else {
    "Write CHOOK.md with chook"
  };
  buttons.push(ui::icon_button(
    Icon::WandSparkles,
    init,
    "instr-init",
    Look::Flat,
    theme,
  ));
  buttons.push(ui::icon_button(
    icon,
    text,
    "instr-preview",
    Look::Flat,
    theme,
  ));
  if dirty {
    buttons.push(ui::icon_button(
      Icon::Undo2,
      "Revert",
      "instr-revert",
      Look::Normal,
      theme,
    ));
  }
  let save = if view.saving {
    ui::icon_button(Sign::Spinner, "Saving", "", Look::Normal, theme)
  } else if view.conflict.is_some() || over {
    ui::icon_button(Icon::Check, "Save", "", Look::Normal, theme)
  } else {
    let look = if dirty { Look::Primary } else { Look::Normal };
    ui::icon_button(Icon::Check, "Save", "instr-save", look, theme)
  };
  buttons.push(save);
  let _ = inner;
  ui::column(6.0, vec![info, ui::row_end(8.0, 34.0, buttons)])
}
