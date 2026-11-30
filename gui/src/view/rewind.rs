//! The Rewind dialog: the conversation's questions with the files each
//! turn changed, what to take back (the files, the conversation or
//! both), what that does to each file, and, when something else changed
//! a file since, whether to overwrite or skip it.

use super::*;
use crate::model::RewindView;
use chook_protocol::{
  CheckpointTurn, RewindAction, RewindOutcome, RewindScope, Rewound,
};

/// Questions listed at most (the newest).
const SHOWN: usize = 8;

/// The dialog's body, `width` wide.
pub fn rewind_dialog(app: &App, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(Dialog::Rewind(view)) = &app.model.dialog else {
    return Widget::container();
  };
  let mut children = vec![popover_title(
    Icon::History,
    "Rewind",
    &[("Esc", "closes")],
    theme,
  )];
  let Some(list) = &view.list else {
    children.push(
      Rich::new()
        .icon(Icon::LoaderCircle, c.info)
        .add("loading…", c.text_secondary)
        .label(13.0),
    );
    return ui::column(8.0, children);
  };
  if list.turns.is_empty() {
    children.push(ui::label(
      "There is nothing to rewind: no question yet.",
      13.0,
      c.text_secondary,
    ));
    children.push(ui::row_end(
      8.0,
      34.0,
      vec![ui::button("Close", "rewind:cancel", Look::Normal, theme)],
    ));
    return ui::column(8.0, children);
  }
  children.push(ui::markdown(
    Some("rewind-about".into()),
    "Go back to before a question. chook puts back what its turn and the \
     ones after it changed, and can take the conversation back too.",
    small_md(theme, c.text_secondary, 12.5),
  ));
  if let Some(why) = &list.unavailable {
    children.push(ui::markdown(
      Some("rewind-off".into()),
      &format!(
        "{} Files cannot be put back here: {why}. Only the conversation \
         goes back.",
        Icon::ShieldOff
      ),
      small_md(theme, c.text_secondary, 12.5),
    ));
  }
  let inner = width - 40.0;
  for t in list.turns.iter().rev().take(SHOWN) {
    children.push(turn_row(t, view.selected == Some(t.turn), inner, theme));
  }
  if view.changes_files() {
    let scopes = [
      (RewindScope::Both, "Files and conversation", "both"),
      (RewindScope::Files, "Files only", "files"),
      (
        RewindScope::Conversation,
        "Conversation only",
        "conversation",
      ),
    ];
    let buttons = scopes
      .iter()
      .map(|(scope, text, id)| {
        let look = if view.scope == *scope {
          Look::Selected
        } else {
          Look::Flat
        };
        ui::button(text, &format!("rewind-scope:{id}"), look, theme)
      })
      .collect();
    children.push(ui::row(6.0, 34.0, buttons));
  }
  let shown = view.conflicts.as_ref().or(view.plan.as_ref());
  if view.effective_scope() != RewindScope::Conversation {
    match shown {
      Some(r) => children.extend(file_lines(r, inner, theme)),
      None => children.push(
        Rich::new()
          .icon(Icon::LoaderCircle, c.info)
          .add("looking at the files…", c.text_secondary)
          .label(12.5),
      ),
    }
  }
  // The engine takes it back once the running turn is over.
  if view.busy
    && app
      .model
      .waits_for_turn(chook_protocol::method::SESSION_REWIND)
  {
    children.push(
      Rich::new()
        .icon(Icon::LoaderCircle, theme.colors.info)
        .add("Rewinds after this turn.", theme.colors.text_secondary)
        .label(13.0),
    );
  }
  children.push(actions(view, theme));
  ui::column(8.0, children)
}

/// One question: its number and start, and the files its turn changed.
fn turn_row(
  t: &CheckpointTurn,
  selected: bool,
  inner: f32,
  theme: &Theme,
) -> Widget {
  let files = match t.files.len() {
    0 if t.merges.is_empty() => "no file changes".to_string(),
    0 => "a helper's merge".to_string(),
    1 => format!("1 file: {}", t.files[0].path),
    n => format!("{n} files: {}, …", t.files[0].path),
  };
  let text = ui::fit(
    &format!("#{}  {}  ·  {files}", t.number, t.question),
    FontFace::Sans,
    13.0,
    inner - 24.0,
  );
  let look = if selected { Look::Selected } else { Look::Flat };
  ui::button_sized(
    &text,
    &format!("rewind-turn:{}", t.turn),
    look,
    theme,
    inner,
    30.0,
  )
}

/// What happens to each file, the conflicts in the warning colour.
fn file_lines(r: &Rewound, inner: f32, theme: &Theme) -> Vec<Widget> {
  let c = &theme.colors;
  let mut out = Vec::new();
  for f in &r.files {
    let action = match f.action {
      RewindAction::Restore => "restore",
      RewindAction::Recreate => "bring back",
      RewindAction::Remove => "remove",
      RewindAction::RemoveFolder => "remove the folder",
      RewindAction::RecreateFolder => "bring back the folder",
      RewindAction::Nothing => continue,
    };
    let (icon, color) = match f.outcome {
      RewindOutcome::Done => (Icon::Undo2, c.text_secondary),
      RewindOutcome::Conflict => (Icon::TriangleAlert, c.warning),
      RewindOutcome::Failed => (Icon::X, c.error),
    };
    let mut line = format!("{action} {}", f.path);
    if f.outcome != RewindOutcome::Done
      && let Some(why) = &f.detail
    {
      line.push_str(&format!(" — {why}"));
    }
    let line = ui::fit(&line, FontFace::Mono, 12.0, inner - 24.0);
    out.push(ui::row(
      6.0,
      20.0,
      vec![ui::icon(icon, 13.0, color), ui::label(&line, 12.0, color)],
    ));
  }
  if out.is_empty() {
    out.push(ui::label(
      "The files already are as they were.",
      12.5,
      c.text_secondary,
    ));
  }
  for n in &r.notices {
    out.push(ui::markdown(
      None,
      &n.text,
      small_md(theme, c.text_secondary, 12.0),
    ));
  }
  out
}

/// Cancel and go, or what to do with files changed elsewhere.
fn actions(view: &RewindView, theme: &Theme) -> Widget {
  let busy = view.busy;
  let go = |text: &str, action: &str, look: Look| {
    if busy {
      ui::icon_button(Icon::LoaderCircle, text, "", Look::Normal, theme)
    } else {
      ui::button(text, action, look, theme)
    }
  };
  let mut buttons =
    vec![ui::button("Cancel", "rewind:cancel", Look::Normal, theme)];
  match &view.conflicts {
    Some(r) => {
      let them = if r.conflicts == 1 { "it" } else { "them" };
      buttons.push(go(&format!("Skip {them}"), "rewind:skip", Look::Normal));
      buttons.push(go(
        &format!("Overwrite {them} too"),
        "rewind:overwrite",
        Look::Primary,
      ));
    }
    None if view.selected.is_some() => {
      buttons.push(go("Rewind", "rewind:go", Look::Primary))
    }
    None => {}
  }
  ui::row_end(8.0, 34.0, buttons)
}
