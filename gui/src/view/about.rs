//! Settings › About: the app's version and build, the chook it talks
//! to (and a warning when the two differ), the protocol, gloomy, the
//! platform, how chook was installed, the licence, updates with "Check
//! for updates", links, chook's folders and "Copy details". Also the
//! dim version line of the start screen. See `app/about.rs`.

use super::*;
use crate::about;

/// A label column `width` wide.
fn fixed(w: Widget, width: f32) -> Widget {
  let mut holder = ui::column(0.0, vec![w]);
  if let Widget::Container { width: ww, .. } = &mut holder {
    *ww = Some(width);
  }
  ui::set_flex(&mut holder, 0.0);
  holder
}

/// One fact: its name on the left, dim, and its value.
fn fact(name: &str, value: Rich, theme: &Theme) -> Widget {
  let c = &theme.colors;
  ui::row(
    12.0,
    24.0,
    vec![
      fixed(ui::label(name, 13.0, c.text_secondary), 130.0),
      value.label(13.0),
    ],
  )
}

/// A version with its build words after it, dim.
fn version_rich(version: &str, words: Option<String>, theme: &Theme) -> Rich {
  let c = &theme.colors;
  let mut r = Rich::new().bold(version, c.text);
  if let Some(w) = words {
    r = r.add(&format!("   {w}"), c.text_disabled);
  }
  r
}

/// A button with an icon and an eased hover.
fn button(app: &App, icon: Icon, text: &str, action: &str) -> Widget {
  let mut b = ui::icon_button(icon, text, action, Look::Normal, &app.theme);
  ui::ease_hover(&mut b, app.hover(action));
  b
}

fn boxed(app: &App, children: Vec<Widget>) -> Widget {
  let c = &app.theme.colors;
  card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    children,
  )
}

/// The section's widgets, `width` wide.
pub fn section(app: &App, width: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let g = &app.gui_build;
  let a = &app.about;
  let mut out = Vec::new();

  // Who: the chick, the name, the version; Copy details.
  let title = Rich::new()
    .bold("chook", c.text)
    .add(&format!("  {}", g.version), c.text_disabled)
    .label(20.0);
  let copy = button(app, Icon::Copy, "Copy details", "about-copy");
  out.push(boxed(
    app,
    vec![
      ui::row(
        10.0,
        40.0,
        vec![mascot_sized(app, 26.0), title, ui::spacer(), copy],
      ),
      ui::markdown(
        None,
        "Talks to AI models from your folders, in the terminal and on the \
         desktop. Free software under the MIT licence.",
        small_md(theme, c.text_secondary, 12.5),
      ),
    ],
  ));

  if let Some(text) = app.version_mismatch() {
    out.push(settings::callout(
      app,
      Icon::TriangleAlert,
      "The app and chook are different versions",
      &text,
      width,
      Vec::new(),
    ));
  }

  // The versions and the build.
  let mut facts = vec![fact(
    "Desktop app",
    version_rich(
      &g.version,
      about::build_words(g.commit.as_deref(), g.date.as_deref()),
      theme,
    ),
    theme,
  )];
  let engine = match app.engine_version() {
    Some((v, build)) => {
      let words = build.as_ref().and_then(|b| {
        about::build_words(b.commit.as_deref(), b.date.as_deref())
      });
      let mut r = version_rich(&v, words, theme);
      if about::mismatch(&g.version, &v) {
        r = r.add("   ", c.text).icon(Icon::TriangleAlert, c.warning);
      }
      r
    }
    None if a.loading => Rich::new()
      .spinner(c.text_secondary)
      .add("asking chook…", c.text_secondary),
    None => Rich::new().add("not known", c.text_disabled),
  };
  facts.push(fact("chook (engine)", engine, theme));
  facts.push(fact(
    "Protocol",
    Rich::new().add(
      &format!("version {}", chook_protocol::PROTOCOL_VERSION),
      c.text,
    ),
    theme,
  ));
  if let Some(v) = &g.gloomy {
    facts.push(fact(
      "gloomy",
      Rich::new()
        .add(v, c.text)
        .add("   the toolkit the app draws with", c.text_disabled),
      theme,
    ));
  }
  facts.push(fact("Built for", Rich::new().add(&g.target, c.text), theme));
  if let Some(r) = &a.report {
    facts.push(fact(
      "Installed as",
      Rich::new().add(
        &about::install_words(&r.install.kind, &r.install.label),
        c.text,
      ),
      theme,
    ));
  }
  facts.push(fact("Licence", Rich::new().add("MIT", c.text), theme));
  if let Some(e) = &a.error {
    facts.push(
      Rich::new()
        .icon(Icon::TriangleAlert, c.warning)
        .add(&format!("chook could not be asked: {e}"), c.text_secondary)
        .label(12.5),
    );
  }
  out.push(boxed(app, facts));

  out.push(updates(app));

  // Links.
  out.push(ui::row(
    8.0,
    34.0,
    vec![
      button(app, Icon::Globe, "GitHub", "about-link:github"),
      button(
        app,
        Icon::FileText,
        &format!("What's new in {}", g.version),
        "about-link:changelog",
      ),
      button(app, Icon::BookOpen, "Documentation", "about-link:docs"),
    ],
  ));

  // Where chook keeps its files.
  if let Some(r) = &a.report {
    let mut lines = Vec::new();
    if let Some(f) = &r.config_file {
      lines.push(format!("Config file: `{f}`"));
    }
    if let Some(d) = &r.data_dir {
      lines.push(format!("Data folder: `{d}`"));
    }
    if !lines.is_empty() {
      out.push(ui::markdown(
        None,
        &lines.join("  \n"),
        small_md(theme, c.text_disabled, 12.0),
      ));
    }
  }
  out
}

/// The updates card: what is known, Check for updates, the release page.
fn updates(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let a = &app.about;
  let mut children = Vec::new();
  let known = app.update_known();
  let status = if a.checking {
    Rich::new()
      .spinner(c.text_secondary)
      .add("Looking for a new version…", c.text_secondary)
  } else if let Some((v, _, _)) = &known {
    Rich::new()
      .icon(Icon::Sparkles, pal().khaki)
      .bold(&format!("chook {v} is out"), c.text)
  } else {
    let when = a
      .report
      .as_ref()
      .and_then(|r| r.update.checked_at.as_deref())
      .and_then(rfc3339_secs)
      .map(|t| age((app.now_secs() - t).max(0)));
    match when {
      Some(when) => Rich::new()
        .icon(Icon::CircleCheck, c.success)
        .add("You have the newest version", c.text)
        .add(&format!("   last looked {when}"), c.text_disabled),
      None if a.report.is_some() => Rich::new()
        .icon(Icon::Clock, c.text_secondary)
        .add("Not looked for updates yet", c.text_secondary),
      None => Rich::new().add("Updates: not known yet", c.text_disabled),
    }
  };
  children.push(status.label(14.0));
  if let Some((_, _, Some(note))) = &known {
    children.push(ui::markdown(
      None,
      note,
      small_md(theme, c.text_secondary, 12.5),
    ));
  }
  if let Some(e) = a.report.as_ref().and_then(|r| r.update.error.as_ref()) {
    children.push(
      Rich::new()
        .icon(Icon::TriangleAlert, c.warning)
        .add(&format!("Looking just now failed: {e}"), c.text_secondary)
        .label(12.5),
    );
  }
  if let Some(r) = &a.report {
    let how = match &r.update.off_because {
      Some(why) => format!(
        "The daily look is off ({why}); this button still asks. Installed \
         as {}.",
        about::install_words(&r.install.kind, &r.install.label)
      ),
      None if r.install.automatic => "chook looks once a day and installs \
                                      a new version at the next start."
        .to_string(),
      None => "chook looks once a day and says when there is a new \
               version."
        .to_string(),
    };
    children.push(ui::markdown(
      None,
      &how,
      small_md(theme, c.text_disabled, 12.0),
    ));
  }
  let mut check =
    button(app, Icon::RefreshCw, "Check for updates", "about-check");
  if let Widget::Button { disabled, .. } = &mut check {
    *disabled = a.checking;
  }
  let mut buttons = vec![check];
  if known.is_some() {
    buttons.push(button(
      app,
      Icon::ExternalLink,
      "Release page",
      "about-release",
    ));
  }
  children.push(ui::row(8.0, 34.0, buttons));
  boxed(app, children)
}

/// The start screen's footer: the version, dim, a click away from
/// About; a warning mark when chook is another version.
pub fn footer(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let g = &app.gui_build;
  let mut r = Rich::new().add(&format!("chook {}", g.version), c.text_disabled);
  if let Some(w) = about::build_words(g.commit.as_deref(), None) {
    r = r.add(&format!("  ·  {w}"), c.text_disabled);
  }
  if app.version_mismatch().is_some() {
    r = r
      .add("  ·  ", c.text_disabled)
      .icon(Icon::TriangleAlert, c.warning)
      .add("chook is another version", c.warning);
  }
  r = r.add("  ·  About", c.text_disabled);
  let label = r.label(11.5);
  let w = match &label {
    Widget::Label { width, .. } => *width,
    _ => 200.0,
  };
  let action = "settings:about";
  let mut spot = ui::hotspot(action, 0.0, 0.0, w, 20.0, theme);
  ui::ease_hover(&mut spot, app.hover(action));
  let mut holder = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![spot, label],
  );
  if let Widget::Container { width, height, .. } = &mut holder {
    *width = Some(w);
    *height = Some(20.0);
  }
  ui::row(0.0, 28.0, vec![ui::spacer(), holder, ui::spacer()])
}
