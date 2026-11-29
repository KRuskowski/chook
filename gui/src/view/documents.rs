//! The Documents panel beside the transcript: the large files the model
//! searches instead of reading whole (this conversation's, the project's
//! and those kept for every project), what each is, how it is searched,
//! and buttons to keep one for the project or every project, or to
//! forget it (after a question).

use super::*;
use crate::model::{extent, scope_label};
use chook_protocol::{DocumentFormat, DocumentScope};

/// The panel's body (the panel itself, with its title, is
/// [`super::panel`]).
pub fn documents_dialog(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(view) = app.model.documents() else {
    return Widget::container();
  };
  let mut children = Vec::new();
  let Some(list) = &view.list else {
    children.push(
      Rich::new()
        .icon(Icon::LoaderCircle, c.info)
        .add("loading…", c.text_secondary)
        .label(13.0),
    );
    return ui::column(8.0, children);
  };
  if !list.enabled {
    let why = list.off.clone().unwrap_or_else(|| "switched off".into());
    children.push(ui::markdown(
      Some("documents-off".into()),
      &format!("{} No documents here: {why}", Icon::ShieldOff),
      small_md(theme, c.text_secondary, 13.5),
    ));
    return ui::column(8.0, children);
  }
  children.push(ui::markdown(
    Some("documents-about".into()),
    "Large text files and PDFs are indexed on this computer. The model \
     gets an outline and searches the passages it needs, citing pages.",
    small_md(theme, c.text_secondary, 12.5),
  ));
  if list.documents.is_empty() {
    children.push(
      Rich::new()
        .icon(Icon::BookOpen, pal().sand)
        .add(
          "No documents yet. Attach a large file and it lands here.",
          c.text_secondary,
        )
        .label(13.0),
    );
    return ui::column(8.0, children);
  }
  let max_rows = ((app.size.y - 420.0) / 30.0).clamp(3.0, 10.0) as usize;
  let start = view
    .selected
    .saturating_sub(max_rows / 2)
    .min(list.documents.len().saturating_sub(max_rows));
  for (i, d) in list.documents.iter().enumerate().skip(start).take(max_rows) {
    let icon = match d.format {
      DocumentFormat::Pdf => Icon::FileText,
      _ => Icon::File,
    };
    let place_color = match d.scope {
      DocumentScope::Conversation => c.text_secondary,
      DocumentScope::Project => pal().lime,
      DocumentScope::Global => pal().turquoise,
    };
    children.push(ui::clickable_row(
      inner,
      28.0,
      vec![
        (10.0, ui::icon(icon, 14.0, c.text_secondary)),
        (
          30.0,
          ui::label_in(
            &ui::fit(&d.name, FontFace::SansBold, 13.5, inner * 0.4),
            13.5,
            c.text,
            Some("bold"),
          ),
        ),
        (
          inner * 0.48,
          ui::label(&extent(d.pages, d.lines), 12.5, c.text_secondary),
        ),
        (
          inner * 0.68,
          ui::label(
            &ui::fit(&scope_label(d), FontFace::Sans, 12.5, inner * 0.3),
            12.5,
            place_color,
          ),
        ),
      ],
      &format!("doc:{i}"),
      i == view.selected,
      theme,
    ));
  }
  if let Some(d) = view.document() {
    let how = if d.vectors {
      "by words and meaning"
    } else if list.meaning {
      "by words; by meaning in a moment"
    } else {
      "by words (meaning once the local model is downloaded)"
    };
    let size = chook_protocol::attach::size_label(d.size);
    children.push(ui::markdown(
      Some("document-about".into()),
      &format!(
        "**{}** · {} · {size}  \n{} passages, {} headings · searched {how}  \n\
         Sent whole it would be about {} tokens; the model reads only what \
         it finds.",
        d.name,
        extent(d.pages, d.lines),
        d.chunks,
        d.headings,
        thousands(d.text_tokens)
      ),
      small_md(theme, c.text_secondary, 13.0),
    ));
    if let Some(e) = &view.error {
      children.push(ui::label(
        &ui::fit(e, FontFace::Sans, 12.5, inner),
        12.5,
        c.error,
      ));
    }
    let buttons = if view.confirm_forget {
      vec![
        ui::label(
          &ui::fit(
            &format!("Delete {} and its index?", d.name),
            FontFace::Sans,
            13.0,
            inner * 0.55,
          ),
          13.0,
          c.text,
        ),
        ui::icon_button(Icon::X, "Keep", "doc-cancel", Look::Normal, theme),
        ui::icon_button(
          Icon::Trash2,
          "Delete",
          "doc-forget",
          Look::Danger,
          theme,
        ),
      ]
    } else {
      let mut b = vec![ui::icon_button(
        Icon::Trash2,
        "",
        "doc-forget",
        Look::Danger,
        theme,
      )];
      if d.scope != DocumentScope::Project
        && app.model.status.as_ref().is_some_and(|s| s.tools)
      {
        b.push(ui::icon_button(
          Icon::FolderOpen,
          "Keep for project",
          "doc-project",
          Look::Normal,
          theme,
        ));
      }
      if d.scope != DocumentScope::Global {
        b.push(ui::icon_button(
          Icon::Globe,
          "Everywhere",
          "doc-global",
          Look::Normal,
          theme,
        ));
      }
      b
    };
    children.push(ui::row_end(8.0, 34.0, buttons));
  }
  ui::column(8.0, children)
}

/// `418,110`.
fn thousands(n: u64) -> String {
  let digits = n.to_string();
  let mut out = String::new();
  for (i, c) in digits.chars().enumerate() {
    if i > 0 && (digits.len() - i).is_multiple_of(3) {
      out.push(',');
    }
    out.push(c);
  }
  out
}
