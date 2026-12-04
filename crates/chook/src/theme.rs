//! Colour themes.
//!
//! A theme is a TextMate theme (`.tmTheme`, the format Sublime Text, bat and
//! syntect use). It colours code blocks directly, and the rest of the
//! interface is derived from it by asking the theme for the colours of a few
//! scopes, so any `.tmTheme` drives the whole interface:
//!
//! | Role          | Scope asked for            | Falls back to          |
//! |---------------|----------------------------|------------------------|
//! | heading       | `markup.heading`           | keyword, then text     |
//! | inline code   | `markup.raw.inline`        | string                 |
//! | list marker   | `markup.list`              | keyword                |
//! | quote         | `markup.quote`             | comment                |
//! | dim / footer  | `comment`                  | the terminal's dim     |
//! | diff added    | `markup.inserted`          | terminal green         |
//! | diff removed  | `markup.deleted`           | terminal red           |
//!
//! A few more colours are derived from these roles (see [`Palette`]):
//! the effort meter goes from diff added (low) over inline code (medium)
//! to diff removed (xhigh, max), and the model tiers use the list marker
//! (light), the heading (standard) and diff removed (frontier). The
//! built-in psychotropic theme sets them to its own palette instead.
//!
//! Backgrounds are never painted, with one exception: the highlighted row
//! of a list gets the theme's selection colour, where the theme has one.
//!
//! The active theme is chosen at startup (`--theme`, `CHOOK_THEME`,
//! `theme = "..."` in the config file, else [`DEFAULT`]) and installed with
//! [`install`]; `/theme` in the chat switches it with [`switch`].
//! Everything that prints in colour reads it through [`current`]. For example, a diff view colours its lines with
//!
//! ```ignore
//! let t = crate::theme::current();
//! println!("{}+{line}{}", t.diff_added, anstyle::Reset);
//! ```
//!
//! Callers still decide whether to use colour at all (`NO_COLOR`, not a
//! terminal; see `chat::stdout_colors`).

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{LazyLock, Mutex, RwLock};

use anstyle::{AnsiColor, Color, Effects, Reset, RgbColor, Style};
use anyhow::{Context, Result, anyhow, bail};
use syntect::highlighting::{self as hl, FontStyle, Highlighter, ThemeSet};
use syntect::parsing::ScopeStack;

use crate::config;

/// The theme used when none is configured.
pub const DEFAULT: &str = "psychotropic";

/// Extension of theme files in the themes directory.
pub const EXTENSION: &str = "tmTheme";

/// psychotropic.nvim by Karl Ruskowski (MIT), converted with
/// `chook --import-theme nvim:psychotropic`.
const PSYCHOTROPIC: &str = include_str!("../../../themes/psychotropic.tmTheme");

/// Where a built-in theme comes from.
enum Source {
  /// A `.tmTheme` compiled into chook.
  Embedded(&'static str),
  /// One of the themes that ship with syntect, by its syntect name.
  Syntect(&'static str),
}

/// A theme that ships with chook and is listed by `--themes`.
struct Builtin {
  name: &'static str,
  about: &'static str,
  source: Source,
  /// Keep chook's original terminal-palette colours for headings, inline
  /// code and list markers instead of deriving them from the theme.
  classic_ui: bool,
}

const BUILTINS: &[Builtin] = &[
  Builtin {
    name: "psychotropic",
    about: "dark, high contrast",
    source: Source::Embedded(PSYCHOTROPIC),
    classic_ui: false,
  },
  Builtin {
    name: "ocean",
    about: "dark, chook's original colours",
    source: Source::Syntect("base16-ocean.dark"),
    classic_ui: true,
  },
  Builtin {
    name: "solarized",
    about: "dark, Solarized",
    source: Source::Syntect("Solarized (dark)"),
    classic_ui: false,
  },
  Builtin {
    name: "github",
    about: "light, for light terminals",
    source: Source::Syntect("InspiredGitHub"),
    classic_ui: false,
  },
];

/// syntect's own themes, loaded only when one of them is asked for.
static SYNTECT_THEMES: LazyLock<ThemeSet> =
  LazyLock::new(ThemeSet::load_defaults);

/// The active theme. Themes are leaked so that [`current`] can hand out
/// `'static` references; switching themes leaks the old one, which is a
/// few kilobytes per switch.
static ACTIVE: RwLock<Option<&'static Theme>> = RwLock::new(None);

/// The name the active theme was chosen by.
static ACTIVE_NAME: Mutex<String> = Mutex::new(String::new());

/// Colours for code and for the interface.
#[derive(Debug, Clone)]
pub struct Theme {
  /// Colours code blocks.
  pub code: hl::Theme,
  pub heading: Style,
  pub inline_code: Style,
  pub list_marker: Style,
  /// Text of a `>` quote.
  pub quote: Style,
  /// Secondary text: code fences, quote bars, reasoning, the footer.
  pub dim: Style,
  pub diff_added: Style,
  pub diff_removed: Style,
  /// Colours for lists, the effort meter and model tiers.
  pub ui: Palette,
}

/// Colours beyond the Markdown roles.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
  /// Background of the highlighted row in a list (the theme's selection
  /// colour); None leaves the terminal's own.
  pub selection: Option<Color>,
  /// The effort meter, from low to max.
  pub effort: [Style; 5],
  pub tier_light: Style,
  pub tier_standard: Style,
  pub tier_frontier: Style,
  /// The `●` in front of the item in use.
  pub current: Style,
}

impl Palette {
  /// Derived from the roles of a theme.
  fn derive(
    heading: Style,
    inline_code: Style,
    list_marker: Style,
    diff_added: Style,
    diff_removed: Style,
    selection: Option<Color>,
  ) -> Palette {
    // Between medium and xhigh: inline code mixed with diff removed where
    // both are RGB colours, else inline code.
    let high = match (inline_code.get_fg_color(), diff_removed.get_fg_color()) {
      (Some(Color::Rgb(a)), Some(Color::Rgb(b))) => {
        let m = |x: u8, y: u8| ((u16::from(x) + u16::from(y)) / 2) as u8;
        Style::new().fg_color(Some(Color::Rgb(RgbColor(
          m(a.0, b.0),
          m(a.1, b.1),
          m(a.2, b.2),
        ))))
      }
      _ => inline_code,
    };
    let plain = |s: Style| Style::new().fg_color(s.get_fg_color());
    Palette {
      selection,
      effort: [
        plain(diff_added),
        plain(inline_code),
        plain(high),
        plain(diff_removed),
        plain(diff_removed).effects(Effects::BOLD),
      ],
      tier_light: plain(list_marker),
      tier_standard: plain(heading),
      tier_frontier: plain(diff_removed).effects(Effects::BOLD),
      current: plain(diff_added),
    }
  }

  /// psychotropic's own colours.
  fn psychotropic() -> Palette {
    let c = |hex: u32| {
      Style::new().fg_color(Some(Color::Rgb(RgbColor(
        (hex >> 16) as u8,
        (hex >> 8) as u8,
        hex as u8,
      ))))
    };
    Palette {
      selection: Some(Color::Rgb(RgbColor(0x2e, 0x2e, 0x2e))),
      effort: [
        c(0x99da3d),
        c(0xf9cb52),
        c(0xde935f),
        c(0xf09479),
        c(0xff7d7d).effects(Effects::BOLD),
      ],
      tier_light: c(0x7fd3a5),
      tier_standard: c(0x4db9f4),
      tier_frontier: c(0xf09479).effects(Effects::BOLD),
      current: c(0x99da3d),
    }
  }
}

/// The active theme: the one [`install`]ed at startup or [`switch`]ed to
/// later, else [`DEFAULT`].
/// The colour of an effort meter, from the theme: lime for low over khaki
/// and orange to coral, bold at `max`.
pub fn effort_style(e: crate::effort::Effort, t: &Theme) -> Style {
  t.ui.effort[e as usize]
}

pub fn current() -> &'static Theme {
  if let Some(theme) = *ACTIVE.read().expect("theme lock") {
    return theme;
  }
  let mut active = ACTIVE.write().expect("theme lock");
  active.get_or_insert_with(|| Box::leak(Box::new(default_theme())))
}

/// Makes `theme` the one [`current`] returns. Only the first call has an
/// effect, so install before anything is printed.
pub fn install(theme: Theme) {
  let mut active = ACTIVE.write().expect("theme lock");
  if active.is_none() {
    *active = Some(Box::leak(Box::new(theme)));
  }
}

/// Loads the theme `name` refers to and makes it the active one; text
/// printed from now on uses it.
pub fn switch(name: &str) -> Result<()> {
  let theme = load(name)?;
  *ACTIVE.write().expect("theme lock") = Some(Box::leak(Box::new(theme)));
  *ACTIVE_NAME.lock().expect("theme name") = canonical(name);
  Ok(())
}

/// The name of the active theme.
pub fn active_name() -> String {
  let name = ACTIVE_NAME.lock().expect("theme name").clone();
  if name.is_empty() {
    DEFAULT.to_string()
  } else {
    name
  }
}

/// A built-in theme's own spelling, else `name` as given.
fn canonical(name: &str) -> String {
  find_builtin(name).map_or_else(|| name.to_string(), |b| b.name.to_string())
}

/// The themes to choose from: the built-in ones and the installed ones,
/// with a short description each.
pub fn choices() -> Vec<(String, String)> {
  let mut list: Vec<(String, String)> = BUILTINS
    .iter()
    .map(|b| (b.name.to_string(), b.about.to_string()))
    .collect();
  for name in installed(themes_dir().as_deref()) {
    if !is_builtin(&name) {
      list.push((name, "installed".to_string()));
    }
  }
  list
}

fn default_theme() -> Theme {
  load_builtin(&BUILTINS[0]).expect("the default theme is valid")
}

impl Theme {
  /// A theme whose interface colours are derived from `code`.
  pub fn from_code(code: hl::Theme) -> Theme {
    let hl = Highlighter::new(&code);
    let fg = code.settings.foreground.map(rgb);
    let text = Style::new().fg_color(fg);
    let keyword = lookup(&hl, &[KEYWORD]);
    let comment = lookup(&hl, &[COMMENT]);
    let heading = lookup(&hl, &[HEADING, HEADING_TEXT])
      .or(keyword)
      .unwrap_or(text);
    let inline_code =
      lookup(&hl, &[RAW_INLINE, RAW_BLOCK, STRING]).unwrap_or(text);
    let list_marker = lookup(&hl, &[LIST_MARKER]).or(keyword).unwrap_or(text);
    let quote = lookup(&hl, &[QUOTE]).or(comment).unwrap_or(text);
    let dim = comment
      .and_then(|c| c.get_fg_color())
      .map(|c| Style::new().fg_color(Some(c)))
      .unwrap_or(DIM);
    let diff_added = lookup(&hl, &[INSERTED]).unwrap_or(GREEN);
    let diff_removed = lookup(&hl, &[DELETED]).unwrap_or(RED);
    let selection = code.settings.selection.map(rgb);
    Theme {
      ui: Palette::derive(
        heading,
        inline_code,
        list_marker,
        diff_added,
        diff_removed,
        selection,
      ),
      heading: heading.effects(heading.get_effects() | Effects::BOLD),
      inline_code,
      list_marker,
      quote: quote.effects(quote.get_effects() | Effects::ITALIC),
      dim,
      diff_added,
      diff_removed,
      code,
    }
  }

  /// `code` for code blocks, chook's original palette for everything else.
  fn classic(code: hl::Theme) -> Theme {
    let derived = Theme::from_code(code);
    let heading = Style::new()
      .fg_color(Some(Color::Ansi(AnsiColor::BrightBlue)))
      .effects(Effects::BOLD);
    let inline_code =
      Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
    let list_marker = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan)));
    Theme {
      ui: Palette::derive(
        heading,
        inline_code,
        list_marker,
        GREEN,
        RED,
        derived.ui.selection,
      ),
      heading,
      inline_code,
      list_marker,
      quote: Style::new().effects(Effects::ITALIC),
      dim: DIM,
      diff_added: GREEN,
      diff_removed: RED,
      ..derived
    }
  }

  /// How the user's own messages stand out (see `ui::echo`): the
  /// prompt mark in the heading colour, and the text in the theme's own
  /// foreground on a tint of its background (a tenth of the way to the
  /// foreground: a light band on a dark theme, a grey one on a light
  /// theme), where the theme has both colours and the terminal shows
  /// more than 16 colours (`depth`).
  pub fn user(&self, depth: Depth) -> UserLook {
    let marker = Style::new()
      .fg_color(self.heading.get_fg_color())
      .effects(Effects::BOLD);
    let settings = &self.code.settings;
    let tint = match (settings.background, settings.foreground) {
      (Some(bg), Some(fg)) => {
        let m = |b: u8, f: u8| {
          (f32::from(b) + (f32::from(f) - f32::from(b)) * 0.1).round() as u8
        };
        let band = RgbColor(m(bg.r, fg.r), m(bg.g, fg.g), m(bg.b, fg.b));
        depth
          .color(band)
          .map(|c| (c, depth.color(RgbColor(fg.r, fg.g, fg.b))))
      }
      _ => None,
    };
    match tint {
      Some((bg, fg)) => UserLook {
        marker: marker.bg_color(Some(bg)),
        text: Style::new().fg_color(fg).bg_color(Some(bg)),
        background: Some(bg),
      },
      None => UserLook {
        marker,
        text: Style::new(),
        background: None,
      },
    }
  }

  /// Terminal style for a fragment of highlighted code: its colour and
  /// bold/italic/underline, never its background.
  pub fn code_style(&self, style: &hl::Style) -> Style {
    let settings = &self.code.settings;
    // Without a theme foreground, syntect falls back to black; leave such
    // text in the terminal's own colour instead.
    let fg = match settings.foreground {
      None if style.foreground == hl::Color::BLACK => None,
      _ => Some(rgb(blend(style.foreground, settings.background))),
    };
    Style::new().fg_color(fg).effects(effects(style.font_style))
  }
}

/// The styles of the user's own messages (see [`Theme::user`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UserLook {
  /// The `›` in front of the message.
  pub marker: Style,
  /// The message.
  pub text: Style,
  /// The tint behind the whole row, if any.
  pub background: Option<Color>,
}

/// How many colours the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
  /// The 16 colours of the terminal's palette: no tints.
  Ansi16,
  /// The 256 indexed colours: tints become the nearest of them.
  Ansi256,
  /// Any RGB colour.
  Rgb,
}

impl Depth {
  /// What the terminal says of itself: `COLORTERM=truecolor` (or
  /// `24bit`), terminals known to show RGB colours, `TERM` with `256`
  /// in it; else 16 colours.
  pub fn of_terminal() -> Depth {
    let var = |k: &str| std::env::var(k).unwrap_or_default().to_lowercase();
    let colorterm = var("COLORTERM");
    let term = var("TERM");
    let program = var("TERM_PROGRAM");
    if colorterm.contains("truecolor")
      || colorterm.contains("24bit")
      || std::env::var_os("WT_SESSION").is_some()
      || ["kitty", "wezterm", "alacritty", "foot", "ghostty"]
        .iter()
        .any(|t| term.contains(t))
      || ["iterm.app", "wezterm", "vscode", "ghostty"]
        .contains(&program.as_str())
    {
      Depth::Rgb
    } else if term.contains("256") {
      Depth::Ansi256
    } else {
      Depth::Ansi16
    }
  }

  /// `rgb` as this terminal can show it; none with 16 colours.
  pub fn color(self, rgb: RgbColor) -> Option<Color> {
    match self {
      Depth::Rgb => Some(Color::Rgb(rgb)),
      Depth::Ansi256 => {
        Some(Color::Ansi256(anstyle::Ansi256Color(nearest_256(rgb))))
      }
      Depth::Ansi16 => None,
    }
  }
}

/// The index of the xterm 256-colour palette nearest to `c`: from the
/// 6×6×6 cube or the grey ramp.
fn nearest_256(c: RgbColor) -> u8 {
  const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
  let level = |v: u8| {
    (0..6)
      .min_by_key(|&i| (i32::from(LEVELS[i]) - i32::from(v)).abs())
      .unwrap_or(0)
  };
  let (r, g, b) = (level(c.0), level(c.1), level(c.2));
  let cube = (LEVELS[r], LEVELS[g], LEVELS[b]);
  let dist = |x: (u8, u8, u8)| {
    let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
    d(x.0, c.0) + d(x.1, c.1) + d(x.2, c.2)
  };
  let avg = (u32::from(c.0) + u32::from(c.1) + u32::from(c.2)) / 3;
  let grey_i = ((avg.saturating_sub(8)) / 10).min(23) as u8;
  let grey_v = 8 + 10 * grey_i;
  if dist((grey_v, grey_v, grey_v)) < dist(cube) {
    232 + grey_i
  } else {
    16 + 36 * r as u8 + 6 * g as u8 + b as u8
  }
}

const DIM: Style = Style::new().effects(Effects::DIMMED);
const GREEN: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green)));
const RED: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red)));

// Scope stacks as syntect's Markdown, Rust and Diff syntaxes produce them,
// so rules written for a specific language (`markup.heading.markdown`) or
// for a context (`text.html.markdown markup.raw`) match as well.
const HEADING: &str = "text.html.markdown meta.block-level.markdown \
  markup.heading.1.markdown entity.name.section.markdown";
const HEADING_TEXT: &str =
  "text.html.markdown markup.heading.markdown entity.name.section.markdown";
const RAW_INLINE: &str =
  "text.html.markdown meta.paragraph.markdown markup.raw.inline.markdown";
const RAW_BLOCK: &str = "text.html.markdown markup.raw.block.markdown";
const LIST_MARKER: &str = "text.html.markdown \
  markup.list.unnumbered.bullet.markdown \
  punctuation.definition.list_item.markdown";
const QUOTE: &str = "text.html.markdown markup.quote.markdown";
const STRING: &str = "source.rust string.quoted.double.rust";
const KEYWORD: &str = "source.rust keyword.control.rust";
const COMMENT: &str = "source.rust comment.line.double-slash.rust";
const INSERTED: &str = "source.diff markup.inserted.diff";
const DELETED: &str = "source.diff markup.deleted.diff";

/// The style of the first scope stack in `stacks` that the theme gives a
/// colour, with its bold/italic/underline.
fn lookup(hl: &Highlighter, stacks: &[&str]) -> Option<Style> {
  stacks.iter().find_map(|stack| {
    let stack = ScopeStack::from_str(stack).expect("valid scope stack");
    let m = hl.style_mod_for_stack(stack.as_slice());
    m.foreground.map(|fg| {
      Style::new()
        .fg_color(Some(rgb(fg)))
        .effects(effects(m.font_style.unwrap_or_else(FontStyle::empty)))
    })
  })
}

fn rgb(c: hl::Color) -> Color {
  Color::Rgb(RgbColor(c.r, c.g, c.b))
}

/// Mixes a translucent colour with the theme background, as syntect does.
fn blend(fg: hl::Color, bg: Option<hl::Color>) -> hl::Color {
  let Some(bg) = bg.filter(|_| fg.a != 0xff) else {
    return hl::Color { a: 0xff, ..fg };
  };
  let mix = |f: u8, b: u8| {
    let a = u32::from(fg.a);
    ((u32::from(f) * a + u32::from(b) * (255 - a)) / 255) as u8
  };
  hl::Color {
    r: mix(fg.r, bg.r),
    g: mix(fg.g, bg.g),
    b: mix(fg.b, bg.b),
    a: 0xff,
  }
}

fn effects(fs: FontStyle) -> Effects {
  let mut e = Effects::new();
  if fs.contains(FontStyle::BOLD) {
    e |= Effects::BOLD;
  }
  if fs.contains(FontStyle::ITALIC) {
    e |= Effects::ITALIC;
  }
  if fs.contains(FontStyle::UNDERLINE) {
    e |= Effects::UNDERLINE;
  }
  e
}

/// Parses a `.tmTheme` document.
pub fn parse_tmtheme(text: &str) -> Result<hl::Theme> {
  ThemeSet::load_from_reader(&mut Cursor::new(text.as_bytes()))
    .map_err(|e| anyhow!("not a valid .tmTheme: {e}"))
}

fn load_builtin(b: &Builtin) -> Result<Theme> {
  let code = match b.source {
    Source::Embedded(text) => parse_tmtheme(text)?,
    Source::Syntect(name) => SYNTECT_THEMES.themes[name].clone(),
  };
  let mut theme = if b.classic_ui {
    Theme::classic(code)
  } else {
    Theme::from_code(code)
  };
  if b.name == DEFAULT {
    theme.ui = Palette::psychotropic();
  }
  Ok(theme)
}

/// Where user themes live: `themes/` next to the config file, normally
/// `<config dir>/chook/themes`.
pub fn themes_dir() -> Option<PathBuf> {
  config::config_path().and_then(|p| p.parent().map(|d| d.join("themes")))
}

/// Names of the `.tmTheme` files in `dir`, sorted.
pub fn installed(dir: Option<&Path>) -> Vec<String> {
  let Some(entries) = dir.and_then(|d| std::fs::read_dir(d).ok()) else {
    return Vec::new();
  };
  let mut names: Vec<String> = entries
    .flatten()
    .map(|e| e.path())
    .filter(|p| p.extension().is_some_and(|x| x == EXTENSION))
    .filter_map(|p| Some(p.file_stem()?.to_string_lossy().into_owned()))
    .collect();
  names.sort();
  names
}

/// Is `name` one of chook's built-in themes (case-insensitive)?
pub fn is_builtin(name: &str) -> bool {
  find_builtin(name).is_some()
}

fn find_builtin(name: &str) -> Option<&'static Builtin> {
  BUILTINS.iter().find(|b| b.name.eq_ignore_ascii_case(name))
}

/// What a theme name refers to.
#[derive(Debug, PartialEq)]
enum Found {
  Builtin(&'static str),
  Syntect(String),
  File(PathBuf),
}

/// Resolves a theme name: a built-in theme, else one of syntect's themes by
/// its exact name, else `<dir>/NAME.tmTheme`, else a path to a file.
fn resolve(name: &str, dir: Option<&Path>) -> Result<Found> {
  if let Some(b) = find_builtin(name) {
    return Ok(Found::Builtin(b.name));
  }
  if SYNTECT_THEMES.themes.contains_key(name) {
    return Ok(Found::Syntect(name.to_string()));
  }
  let looks_like_path = name.contains('/')
    || name.contains('\\')
    || name.ends_with(&format!(".{EXTENSION}"));
  if !looks_like_path && let Some(dir) = dir {
    let file = dir.join(format!("{name}.{EXTENSION}"));
    if file.is_file() {
      return Ok(Found::File(file));
    }
  }
  let path = config::expand_tilde(name);
  if looks_like_path && path.is_file() {
    return Ok(Found::File(path));
  }
  let mut names: Vec<String> =
    BUILTINS.iter().map(|b| b.name.to_string()).collect();
  names.extend(installed(dir));
  let hint = config::closest(name, names.iter().map(String::as_str))
    .map(|n| format!("did you mean `{n}`? "))
    .unwrap_or_default();
  if looks_like_path {
    bail!("theme file {} does not exist", path.display());
  }
  bail!(
    "unknown theme `{name}`; {hint}available: {} (see `chook --themes`)",
    names.join(", ")
  )
}

/// Loads the theme `name` refers to (see [`resolve`]).
pub fn load(name: &str) -> Result<Theme> {
  load_from(name, themes_dir().as_deref())
}

fn load_from(name: &str, dir: Option<&Path>) -> Result<Theme> {
  match resolve(name, dir)? {
    Found::Builtin(n) => load_builtin(find_builtin(n).expect("built-in")),
    Found::Syntect(n) => {
      Ok(Theme::from_code(SYNTECT_THEMES.themes[&n].clone()))
    }
    Found::File(path) => {
      let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
      let code = parse_tmtheme(&text)
        .with_context(|| format!("theme file {}", path.display()))?;
      Ok(Theme::from_code(code))
    }
  }
}

/// The configured theme name and where it was set: the flag or
/// `CHOOK_THEME` (clap merges them), else the config file, else
/// [`DEFAULT`].
fn configured(flag: Option<&str>) -> Result<(String, &'static str)> {
  if let Some(name) = flag.filter(|n| !n.trim().is_empty()) {
    return Ok((name.to_string(), "--theme or $CHOOK_THEME"));
  }
  if let Some(name) = config::load_file_config()?.theme {
    return Ok((name, "the config file"));
  }
  Ok((DEFAULT.to_string(), "default"))
}

/// Loads the configured theme and makes it [`current`].
pub fn select(flag: Option<&str>) -> Result<()> {
  let (name, origin) = configured(flag)?;
  let theme = load(&name).with_context(|| format!("theme from {origin}"))?;
  install(theme);
  *ACTIVE_NAME.lock().expect("theme name") = canonical(&name);
  Ok(())
}

/// Theme options on the command line.
#[derive(Debug, Default, clap::Args)]
#[command(next_help_heading = "Colour themes")]
pub struct ThemeArgs {
  /// Colour theme for answers (see --themes).
  #[arg(long, env = "CHOOK_THEME", value_name = "NAME")]
  pub theme: Option<String>,

  /// List the colour themes.
  #[arg(long)]
  pub themes: bool,

  /// Turn a Neovim colour scheme into a chook theme.
  #[arg(long, value_name = "nvim:NAME")]
  pub import_theme: Option<String>,

  /// Save the imported theme under this name.
  #[arg(long = "as", value_name = "NAME", requires = "import_theme")]
  pub import_as: Option<String>,

  /// Import without loading your Neovim config: only look for the colour
  /// scheme's files (use when your config misbehaves when run headless).
  #[arg(long, requires = "import_theme")]
  pub nvim_clean: bool,
}

/// Handles `--themes` and `--import-theme` (returns true: done), otherwise
/// selects the configured theme for this run (returns false).
pub fn run(args: &ThemeArgs) -> Result<bool> {
  if let Some(spec) = &args.import_theme {
    crate::nvim_theme::import_command(
      spec,
      args.import_as.as_deref(),
      args.nvim_clean,
    )?;
    return Ok(true);
  }
  if args.themes {
    print_list(args.theme.as_deref())?;
    return Ok(true);
  }
  select(args.theme.as_deref())?;
  Ok(false)
}

/// A short sample line in the theme's interface colours.
fn preview(t: &Theme) -> String {
  format!(
    "{}Heading{Reset} {}code{Reset} {}•{Reset} {}quote{Reset} \
     {}+added{Reset} {}-removed{Reset} {}footer{Reset}",
    t.heading,
    t.inline_code,
    t.list_marker,
    t.quote,
    t.diff_added,
    t.diff_removed,
    t.dim
  )
}

/// `--themes`: built-in and installed themes, the active one marked `*`.
fn print_list(flag: Option<&str>) -> Result<()> {
  let (active, origin) = configured(flag)?;
  let dir = themes_dir();
  let colors = crate::chat::stdout_colors();
  let mut rows: Vec<(String, String)> = BUILTINS
    .iter()
    .map(|b| {
      let about = if b.name == DEFAULT {
        format!("{}, default", b.about)
      } else {
        b.about.to_string()
      };
      (b.name.to_string(), about)
    })
    .collect();
  for name in installed(dir.as_deref()) {
    if !is_builtin(&name) {
      rows.push((name, "installed".into()));
    }
  }
  let active_known = rows
    .iter()
    .any(|(n, _)| n == &active || find_builtin(&active).is_some());
  if !active_known {
    let state = match load_from(&active, dir.as_deref()) {
      Ok(_) => "",
      Err(_) => ", not found",
    };
    rows.push((active.clone(), format!("from {origin}{state}")));
  }
  let width = rows.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
  let about_width = rows.iter().map(|(_, a)| a.len()).max().unwrap_or(0);
  for (name, about) in &rows {
    let is_active = find_builtin(&active)
      .map(|b| b.name == name)
      .unwrap_or(name == &active);
    let mark = if is_active { '*' } else { ' ' };
    let line = format!("{mark} {name:width$}  {about:about_width$}");
    if colors {
      match load_from(name, dir.as_deref()) {
        Ok(t) => println!("{line}  {}", preview(&t)),
        Err(e) => println!("{line}  (cannot load: {e:#})"),
      }
    } else {
      println!("{}", line.trim_end());
    }
  }
  println!();
  match &dir {
    Some(d) => {
      let file = d.join(format!("NAME.{EXTENSION}"));
      println!("Your own themes: {}", file.display());
    }
    None => println!("No config directory for your own themes."),
  }
  println!(
    "Choose one with theme = \"NAME\" in the config file, --theme NAME or \
     CHOOK_THEME=NAME."
  );
  println!("Import from Neovim: chook --import-theme nvim:NAME");
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn colours_go_from_lime_to_coral() {
    use anstyle::{Color, Effects, RgbColor};
    // The default theme, psychotropic.
    let t = current();
    use crate::effort::Effort;
    let fg = |e: Effort| effort_style(e, t).get_fg_color();
    let rgb = |r, g, b| Some(Color::Rgb(RgbColor(r, g, b)));
    assert_eq!(fg(Effort::Low), rgb(0x99, 0xda, 0x3d));
    assert_eq!(fg(Effort::Medium), rgb(0xf9, 0xcb, 0x52));
    assert_eq!(fg(Effort::High), rgb(0xde, 0x93, 0x5f));
    assert_eq!(fg(Effort::XHigh), rgb(0xf0, 0x94, 0x79));
    assert!(
      effort_style(Effort::Max, t)
        .get_effects()
        .contains(Effects::BOLD)
    );
  }

  fn fg(s: Style) -> Option<Color> {
    s.get_fg_color()
  }

  fn rgb_hex(hex: u32) -> Option<Color> {
    Some(Color::Rgb(RgbColor(
      (hex >> 16) as u8,
      (hex >> 8) as u8,
      hex as u8,
    )))
  }

  fn style_for(theme: &hl::Theme, stack: &str) -> hl::Style {
    let stack = ScopeStack::from_str(stack).unwrap();
    Highlighter::new(theme).style_for_stack(stack.as_slice())
  }

  #[test]
  fn embedded_psychotropic_parses_with_expected_colours() {
    let code = parse_tmtheme(PSYCHOTROPIC).unwrap();
    let check = |stack: &str, rgb: (u8, u8, u8), fs: FontStyle| {
      let s = style_for(&code, stack);
      let got = (s.foreground.r, s.foreground.g, s.foreground.b);
      assert_eq!(got, rgb, "colour of {stack}");
      assert_eq!(s.font_style, fs, "font style of {stack}");
    };
    check(
      "source.python keyword.control.flow.return.python",
      (0x99, 0xda, 0x3d),
      FontStyle::BOLD,
    );
    check(STRING, (0xf9, 0xcb, 0x52), FontStyle::empty());
    check(COMMENT, (0x9e, 0x9e, 0x9e), FontStyle::ITALIC);
    check(HEADING, (0xe0, 0xe2, 0xea), FontStyle::BOLD);
  }

  #[test]
  fn default_theme_is_psychotropic_everywhere() {
    let t = default_theme();
    assert_eq!(fg(t.heading), rgb_hex(0xe0e2ea));
    assert!(t.heading.get_effects().contains(Effects::BOLD));
    // No markup.raw in the Neovim theme: the importer wrote String there.
    assert_eq!(fg(t.inline_code), rgb_hex(0xf9cb52));
    assert_eq!(fg(t.list_marker), rgb_hex(0x8cf8f7));
    assert_eq!(fg(t.dim), rgb_hex(0x9e9e9e));
    assert_eq!(fg(t.diff_added), rgb_hex(0x6fcf25));
    assert_eq!(fg(t.diff_removed), rgb_hex(0xff5454));
  }

  /// A minimal theme with just the given `(scope, colour, fontStyle)`
  /// rules.
  fn theme(fg: Option<&str>, rules: &[(&str, &str, &str)]) -> hl::Theme {
    let mut xml = String::from(
      "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\
       <dict><key>settings</key><array><dict><key>settings</key><dict>",
    );
    if let Some(fg) = fg {
      xml.push_str(&format!("<key>foreground</key><string>{fg}</string>"));
    }
    xml.push_str("</dict></dict>");
    for (scope, color, font) in rules {
      xml.push_str(&format!(
        "<dict><key>scope</key><string>{scope}</string><key>settings</key>\
         <dict><key>foreground</key><string>{color}</string>\
         <key>fontStyle</key><string>{font}</string></dict></dict>"
      ));
    }
    xml.push_str("</array></dict></plist>");
    parse_tmtheme(&xml).unwrap()
  }

  #[test]
  fn roles_come_from_their_own_scopes() {
    let t = Theme::from_code(theme(
      Some("#ffffff"),
      &[
        ("markup.heading", "#010101", ""),
        ("markup.raw.inline", "#020202", ""),
        ("markup.list", "#030303", ""),
        ("markup.quote", "#040404", ""),
        ("comment", "#050505", "italic"),
        ("markup.inserted", "#060606", ""),
        ("markup.deleted", "#070707", ""),
        ("string", "#080808", ""),
        ("keyword", "#090909", ""),
      ],
    ));
    assert_eq!(fg(t.heading), rgb_hex(0x010101));
    assert_eq!(fg(t.inline_code), rgb_hex(0x020202));
    assert_eq!(fg(t.list_marker), rgb_hex(0x030303));
    assert_eq!(fg(t.quote), rgb_hex(0x040404));
    // The footer takes the comment colour but not its italics.
    assert_eq!(fg(t.dim), rgb_hex(0x050505));
    assert_eq!(t.dim.get_effects(), Effects::new());
    assert_eq!(fg(t.diff_added), rgb_hex(0x060606));
    assert_eq!(fg(t.diff_removed), rgb_hex(0x070707));
  }

  #[test]
  fn language_specific_rules_match_too() {
    let t = Theme::from_code(theme(
      None,
      &[
        ("markup.heading.markdown", "#0a0a0a", ""),
        ("text.html.markdown markup.raw", "#0b0b0b", ""),
      ],
    ));
    assert_eq!(fg(t.heading), rgb_hex(0x0a0a0a));
    assert_eq!(fg(t.inline_code), rgb_hex(0x0b0b0b));
  }

  #[test]
  fn missing_roles_fall_back() {
    let t = Theme::from_code(theme(
      Some("#ffffff"),
      &[
        ("string", "#080808", ""),
        ("keyword", "#090909", "bold"),
        ("comment", "#050505", ""),
      ],
    ));
    // heading → keyword (always bold), raw → string, list → keyword,
    // quote → comment (always italic).
    assert_eq!(fg(t.heading), rgb_hex(0x090909));
    assert!(t.heading.get_effects().contains(Effects::BOLD));
    assert_eq!(fg(t.inline_code), rgb_hex(0x080808));
    assert_eq!(fg(t.list_marker), rgb_hex(0x090909));
    assert_eq!(fg(t.quote), rgb_hex(0x050505));
    assert!(t.quote.get_effects().contains(Effects::ITALIC));
    assert_eq!(t.diff_added, GREEN);
    assert_eq!(t.diff_removed, RED);
  }

  #[test]
  fn empty_theme_falls_back_to_the_terminal() {
    let t = Theme::from_code(theme(None, &[]));
    assert_eq!(fg(t.heading), None);
    assert_eq!(fg(t.inline_code), None);
    assert_eq!(t.dim, DIM);
    // Code without a theme foreground is left in the terminal's colour.
    let plain = style_for(&t.code, "source.rust");
    assert_eq!(fg(t.code_style(&plain)), None);
  }

  #[test]
  fn code_style_has_colour_and_font_but_no_background() {
    let t = Theme::from_code(theme(
      Some("#ffffff"),
      &[("keyword", "#99da3d", "bold italic")],
    ));
    let s = t.code_style(&style_for(&t.code, KEYWORD));
    assert_eq!(fg(s), rgb_hex(0x99da3d));
    assert_eq!(s.get_effects(), Effects::BOLD | Effects::ITALIC);
    assert_eq!(s.get_bg_color(), None);
  }

  #[test]
  fn ocean_keeps_the_original_interface_colours() {
    let t = load_from("ocean", None).unwrap();
    assert_eq!(fg(t.heading), Some(Color::Ansi(AnsiColor::BrightBlue)));
    assert_eq!(fg(t.inline_code), Some(Color::Ansi(AnsiColor::Yellow)));
    assert_eq!(fg(t.list_marker), Some(Color::Ansi(AnsiColor::Cyan)));
    assert_eq!(t.dim, DIM);
  }

  #[test]
  fn all_builtins_load() {
    for b in BUILTINS {
      load_builtin(b).unwrap();
    }
  }

  #[test]
  fn name_resolution_order() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str| {
      let path = dir.path().join(format!("{name}.tmTheme"));
      std::fs::write(&path, PSYCHOTROPIC).unwrap();
      path
    };
    let d = Some(dir.path());
    // Built-in first, even over an installed file of the same name.
    write("ocean");
    assert_eq!(resolve("ocean", d).unwrap(), Found::Builtin("ocean"));
    assert_eq!(resolve("Ocean", d).unwrap(), Found::Builtin("ocean"));
    // syntect's own themes by their exact name.
    assert_eq!(
      resolve("base16-mocha.dark", d).unwrap(),
      Found::Syntect("base16-mocha.dark".into())
    );
    // Then the themes directory.
    let mine = write("mine");
    assert_eq!(resolve("mine", d).unwrap(), Found::File(mine.clone()));
    // Then a path.
    let path = mine.to_string_lossy().into_owned();
    assert_eq!(resolve(&path, None).unwrap(), Found::File(mine));
  }

  #[test]
  fn unknown_names_list_the_choices() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("mine.tmTheme"), PSYCHOTROPIC).unwrap();
    let err = resolve("ocaen", Some(dir.path())).unwrap_err().to_string();
    assert!(err.contains("did you mean `ocean`?"), "{err}");
    assert!(
      err.contains("psychotropic, ocean, solarized, github, mine"),
      "{err}"
    );
    let err = resolve("/no/such.tmTheme", None).unwrap_err().to_string();
    assert!(err.contains("does not exist"), "{err}");
  }

  #[test]
  fn installed_lists_only_theme_files() {
    let dir = tempfile::tempdir().unwrap();
    for f in ["b.tmTheme", "a.tmTheme", "notes.txt"] {
      std::fs::write(dir.path().join(f), "").unwrap();
    }
    assert_eq!(installed(Some(dir.path())), ["a", "b"]);
    assert!(installed(None).is_empty());
  }
}
