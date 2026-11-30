//! The sandbox piece of the status line and its popover: what holds the
//! session and its commands in, in plain words, and the controls for
//! this session (the commands' network, the commands that get HTTPS
//! with it off, the protection of `.git`, another folder, and "Use for
//! new sessions"). See `model/sandbox.rs`.

use super::*;
use crate::model::{NETWORKS, SandboxRow, network_name};
use chook_protocol::{CommandNetwork, SandboxFolderKind};

/// The field for another command of the list.
pub const SANDBOX_CMD_ID: &str = "sandbox-cmd";

/// Folders listed at most; the rest as "and N more".
const FOLDERS_SHOWN: usize = 4;

/// A level's name in the window.
fn level_name(n: CommandNetwork) -> &'static str {
  match n {
    CommandNetwork::None => "Off",
    CommandNetwork::Listed => "Listed commands only",
    CommandNetwork::Provider => "HTTPS",
    CommandNetwork::Any => "Everything",
  }
}

/// What a level gives commands, in a few words.
fn level_blurb(n: CommandNetwork) -> &'static str {
  match n {
    CommandNetwork::None => "no network for any command",
    CommandNetwork::Listed => "off, but HTTPS for the commands below",
    CommandNetwork::Provider => "HTTPS and DNS: port 443 of any site",
    CommandNetwork::Any => "every host and port, SSH and local servers",
  }
}

fn level_icon(n: CommandNetwork) -> Icon {
  match n {
    CommandNetwork::None => Icon::Ban,
    CommandNetwork::Listed => Icon::ListChecks,
    CommandNetwork::Provider => Icon::Globe,
    CommandNetwork::Any => Icon::TriangleAlert,
  }
}

/// The piece of the status line: `sandboxed · HTTPS`, `sandboxed ·
/// offline`, `no sandbox` (in the warning colour), and its tooltip.
/// Without the engine's sandbox status (an older chook), as before:
/// `sandboxed` or `not sandboxed`.
pub fn sandbox_chip(m: &Model, theme: &Theme) -> Option<(Rich, String)> {
  let c = &theme.colors;
  let p = pal();
  let report = &m.server.as_ref()?.sandbox;
  let Some(s) = m.sandbox() else {
    let (text, color, icon) = if report.locked {
      ("sandboxed", p.green, Icon::Lock)
    } else if report.root.is_some() {
      ("not sandboxed", p.coral, Icon::LockOpen)
    } else {
      ("chat only", c.text_secondary, Icon::MessageCircle)
    };
    let mut tip = report.lock.clone();
    if let Some(n) = &report.network {
      tip.push_str(&format!("  ·  {n}"));
    }
    return Some((Rich::new().icon(icon, color).add(text, color), tip));
  };
  let commands = s.commands.as_ref();
  let confined = commands.map_or(s.locked, |c| c.confined);
  if !confined {
    let tip = "Not sandboxed: chook asks before each command  ·  click for \
               the details"
      .to_string();
    let rich = Rich::new()
      .icon(Icon::LockOpen, c.warning)
      .add("no sandbox", c.warning);
    return Some((rich, tip));
  }
  let (suffix, color) = match commands.map(|c| c.network) {
    Some(CommandNetwork::None) => (" · offline", p.green),
    Some(CommandNetwork::Listed) => (" · listed only", p.green),
    Some(CommandNetwork::Provider) => (" · HTTPS", p.green),
    Some(CommandNetwork::Any) => (" · open network", p.khaki),
    None => ("", p.green),
  };
  let mut tip = match commands {
    Some(cmd) => format!(
      "Commands: {}  ·  {}",
      cmd.layers.join(", "),
      cmd.network_text
    ),
    None => s.lock.clone(),
  };
  tip.push_str("  ·  click to see and change it");
  let rich = Rich::new()
    .icon(Icon::Lock, color)
    .add("sandboxed", color)
    .add(suffix, color);
  Some((rich, tip))
}

/// A warning in the warning colour that wraps, `width` wide.
fn warning(text: &str, theme: &Theme, width: f32) -> Widget {
  let c = &theme.colors;
  let mut md =
    ui::markdown(None, text, small_md(theme, c.text_secondary, 12.0));
  if let Widget::Markdown { flex, .. } = &mut md {
    *flex = 1.0;
  }
  let mut w = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 6.0,
      align_items: Align::Start,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![ui::icon(Icon::TriangleAlert, 13.0, c.warning), md],
  );
  if let Widget::Container { width: w_, .. } = &mut w {
    *w_ = Some(width);
  }
  w
}

/// A small heading of a part of the popover.
fn heading(text: &str, note: &str, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let mut r = Rich::new().bold(text, c.text_secondary);
  if !note.is_empty() {
    r = r.add(&format!("  ·  {note}"), c.text_disabled);
  }
  r.label(12.0)
}

/// The popover (see the module docs), `inner` wide.
pub fn sandbox_popover(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let m = &app.model;
  let Some(view) = m.sandbox_view() else {
    return Widget::container();
  };
  let rows = m.sandbox_rows();
  let selected = rows.get(view.selected).copied();
  let mut children = vec![popover_title(
    Icon::Shield,
    "Sandbox",
    &[("↑↓", ""), ("Enter", ""), ("Esc", "")],
    theme,
  )];
  let report = m.server.as_ref().map(|s| &s.sandbox);
  let Some(s) = m.sandbox() else {
    // An older chook: its report only.
    if let Some(r) = report {
      children.push(Rich::new().add(&r.lock, c.text).label(12.5));
      if let Some(n) = &r.network {
        children.push(Rich::new().add(n, c.text_secondary).label(12.0));
      }
    }
    return ui::column(6.0, children);
  };
  let commands = s.commands.as_ref();
  // How strong it is.
  match commands {
    Some(cmd) if cmd.confined => children.push(
      Rich::new()
        .icon(Icon::ShieldCheck, p.green)
        .add("Commands run in ", c.text_secondary)
        .bold(&cmd.layers.join(" · "), c.text)
        .label(13.0),
    ),
    Some(_) => children.push(
      Rich::new()
        .icon(Icon::ShieldAlert, c.warning)
        .bold("Not sandboxed", c.warning)
        .add(": chook asks before each command", c.text_secondary)
        .label(13.0),
    ),
    None => children.push(
      Rich::new()
        .icon(Icon::Terminal, c.text_disabled)
        .add(
          &format!(
            "No commands ({})",
            s.commands_off.as_deref().unwrap_or("off")
          ),
          c.text_secondary,
        )
        .label(12.5),
    ),
  }
  let mut own = format!("chook itself: {}", s.lock);
  match &s.network {
    Some(n) => own.push_str(&format!(" · {n}")),
    None => own.push_str(" · network not restricted"),
  }
  let own = ui::fit(&own, FontFace::Sans, 12.0, inner);
  children.push(Rich::new().add(&own, c.text_disabled).label(12.0));
  // The folders.
  children.push(ui::spacer_fixed(2.0));
  children.push(heading("Folders", "everything else is out of reach", theme));
  for f in s.folders.iter().take(FOLDERS_SHOWN) {
    let (icon, access, color) = if f.writable {
      (Icon::Folder, "read & write", p.khaki)
    } else {
      (Icon::Eye, "read only", c.text_secondary)
    };
    let kind = match f.kind {
      SandboxFolderKind::Project => "",
      SandboxFolderKind::Extra => "  ·  extra",
      SandboxFolderKind::Commands => "  ·  commands only",
    };
    let path = ui::fit(&f.path, FontFace::Sans, 12.5, inner * 0.62);
    children.push(
      Rich::new()
        .icon(icon, color)
        .add(&path, c.text)
        .add(&format!("  {access}{kind}"), c.text_disabled)
        .label(12.5),
    );
  }
  if s.folders.len() > FOLDERS_SHOWN {
    let more = s.folders.len() - FOLDERS_SHOWN;
    children.push(
      Rich::new()
        .add(&format!("and {more} more"), c.text_disabled)
        .label(12.0),
    );
  }
  if rows.contains(&SandboxRow::Folder) {
    let action = "sandbox-folder";
    let pieces = vec![
      (10.0, ui::icon(Icon::Plus, 15.0, c.text_secondary)),
      (
        34.0,
        ui::label_in("Add a folder…", 13.0, c.text, Some("bold")),
      ),
      (
        150.0,
        ui::label("chook starts again with it", 12.0, c.text_disabled),
      ),
    ];
    let mut row = ui::clickable_row(
      inner,
      28.0,
      pieces,
      action,
      selected == Some(SandboxRow::Folder),
      theme,
    );
    ui::ease_hover_row(&mut row, app.hover(action));
    children.push(row);
  }
  let Some(cmd) = commands.filter(|c| c.confined) else {
    return ui::column(4.0, children);
  };
  // The network of the commands.
  children.push(ui::spacer_fixed(2.0));
  let note = if cmd.network_live {
    "from the next command on"
  } else {
    "a change restarts chook"
  };
  children.push(heading("Network for commands", note, theme));
  for n in NETWORKS {
    let action = format!("sandbox-net:{}", network_name(n));
    let blocked = m.network_blocked(n).is_some();
    let (name_color, blurb_color, icon_color) = if blocked {
      (c.text_disabled, c.text_disabled, c.text_disabled)
    } else if n == CommandNetwork::Any {
      (c.text, c.text_secondary, c.warning)
    } else {
      (c.text, c.text_secondary, c.text_secondary)
    };
    let mut pieces = vec![
      (10.0, ui::icon(level_icon(n), 15.0, icon_color)),
      (
        34.0,
        ui::label_in(level_name(n), 13.5, name_color, Some("bold")),
      ),
      (190.0, ui::label(level_blurb(n), 12.0, blurb_color)),
    ];
    if cmd.network == n {
      pieces.push((inner - 24.0, ui::icon(Icon::Check, 14.0, c.success)));
    }
    let mut row = ui::clickable_row(
      inner,
      28.0,
      pieces,
      &action,
      selected == Some(SandboxRow::Net(n)),
      theme,
    );
    ui::ease_hover_row(&mut row, app.hover(&action));
    children.push(row);
  }
  if let Some(why) = NETWORKS.iter().find_map(|n| m.network_blocked(*n)) {
    children.push(
      Rich::new()
        .icon(Icon::Lock, c.text_disabled)
        .add(
          &ui::fit(&why, FontFace::Sans, 12.0, inner - 20.0),
          c.text_disabled,
        )
        .label(12.0),
    );
  }
  if cmd.network == CommandNetwork::Any {
    children.push(warning(
      "Commands can reach every host and port: SSH, local servers, \
       anything on your network.",
      theme,
      inner,
    ));
  }
  if cmd.network == CommandNetwork::Listed {
    children.push(command_list(app, cmd, view, inner));
  }
  // `.git`.
  children.push(ui::spacer_fixed(2.0));
  let git_on = cmd.protect_git;
  let mark = if git_on {
    Icon::ShieldCheck
  } else {
    Icon::ShieldOff
  };
  let git_color = if m.git_blocked().is_some() {
    c.text_disabled
  } else {
    c.text
  };
  let action = "sandbox-git";
  let mut row = ui::clickable_row(
    inner,
    28.0,
    vec![
      (10.0, ui::icon(mark, 15.0, git_color)),
      (
        34.0,
        ui::label_in(
          "Protect git's hooks and settings",
          13.5,
          git_color,
          Some("bold"),
        ),
      ),
      (
        262.0,
        ui::label("a change restarts chook", 12.0, c.text_disabled),
      ),
    ],
    action,
    selected == Some(SandboxRow::Git),
    theme,
  );
  ui::ease_hover_row(&mut row, app.hover(action));
  children.push(row);
  if let Some(why) = m.git_blocked() {
    children.push(
      Rich::new()
        .icon(Icon::Lock, c.text_disabled)
        .add(
          &ui::fit(&why, FontFace::Sans, 12.0, inner - 20.0),
          c.text_disabled,
        )
        .label(12.0),
    );
  } else if !git_on {
    children.push(warning(
      "Off: a command could leave a git hook or setting that runs outside \
       the sandbox the next time git runs.",
      theme,
      inner,
    ));
  }
  children.push(
    Rich::new()
      .icon(Icon::Clock, c.text_disabled)
      .add(
        &format!(
          "Time limit {} s per command, at most {} s",
          cmd.timeout_secs, cmd.max_timeout_secs
        ),
        c.text_disabled,
      )
      .label(12.0),
  );
  // What does not hold here.
  for gap in &cmd.gaps {
    children.push(warning(gap, theme, inner));
  }
  // For new sessions too.
  match app.sandbox_is_default() {
    Some(true) => children.push(
      Rich::new()
        .icon(Icon::Check, c.text_disabled)
        .add("New sessions start with this too", c.text_disabled)
        .label(12.0),
    ),
    _ => {
      let look = if selected == Some(SandboxRow::Default) {
        Look::Selected
      } else {
        Look::Normal
      };
      let mut b = ui::icon_button(
        Icon::Star,
        "Use for new sessions",
        "sandbox-default",
        look,
        theme,
      );
      ui::ease_hover(&mut b, app.hover("sandbox-default"));
      children.push(ui::row(0.0, 34.0, vec![b]));
    }
  }
  ui::column(4.0, children)
}

/// The commands that get HTTPS with the network off, each with a button
/// to take it off, and a field to add one.
fn command_list(
  app: &App,
  cmd: &chook_protocol::CommandSandbox,
  view: &crate::model::SandboxView,
  inner: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut children = Vec::new();
  for (i, glob) in cmd.network_commands.iter().enumerate() {
    let glob = ui::fit(glob, FontFace::Mono, 12.5, inner - 80.0);
    let mut remove = ui::icon_button(
      Icon::X,
      "",
      &format!("sandbox-cmd-remove:{i}"),
      Look::Flat,
      theme,
    );
    ui::set_flex(&mut remove, 0.0);
    children.push(ui::row(
      8.0,
      26.0,
      vec![
        ui::icon(Icon::Terminal, 13.0, c.text_secondary),
        ui::label_in(&glob, 12.5, c.text, Some("mono")),
        ui::spacer(),
        remove,
      ],
    ));
  }
  let mut field = Widget::text_area(SANDBOX_CMD_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    flex,
    value,
    ..
  } = &mut field
  {
    *placeholder = "another command, e.g. npm install*".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 6.0;
    *flex = 1.0;
    *value = view.input.clone();
  }
  children.push(ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 8.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![
      field,
      ui::icon_button(
        Icon::Plus,
        "Add",
        "sandbox-cmd-add",
        Look::Normal,
        theme,
      ),
    ],
  ));
  ui::column(2.0, children)
}
