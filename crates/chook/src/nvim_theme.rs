//! Importing a Neovim colour scheme as a chook theme.
//!
//! `chook --import-theme nvim:NAME` starts Neovim headless with the user's
//! own config (so every colour scheme they have installed is found, set up
//! the way they configured it), applies the scheme, and has Neovim write all
//! highlight groups to a temporary JSON file. Those groups are mapped to
//! TextMate scopes and written as `<themes dir>/NAME.tmTheme`.
//!
//! `--nvim-clean` skips the user's config (`-u NONE`) and instead searches
//! the Neovim config and data directories for `colors/NAME.lua|vim`, for
//! configs that misbehave when run headless.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::theme;

/// How long Neovim may take to start, apply the scheme and quit.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Runs inside Neovim. Inputs and output path come from the environment so
/// nothing needs quoting.
const SCRIPT: &str = r#"
local name = os.getenv('CHOOK_NVIM_THEME')
local out = os.getenv('CHOOK_NVIM_OUT')
local result

-- Without the user's config: every plugin directory below the Neovim
-- config and data directories that has colors/NAME.lua or .vim, tried in
-- turn (there may be stale copies), then whatever is on the runtimepath.
local function load_clean()
  local errors = {}
  local seen = {}
  local roots = { vim.fn.stdpath('config'), vim.fn.stdpath('data') }
  for _, root in ipairs(roots) do
    for _, ext in ipairs({ 'lua', 'vim' }) do
      local pattern = '**/colors/' .. name .. '.' .. ext
      for _, f in ipairs(vim.fn.globpath(root, pattern, false, true)) do
        local plugin = vim.fn.fnamemodify(f, ':h:h')
        if not seen[plugin] then
          seen[plugin] = true
          vim.opt.rtp:prepend(plugin)
          local ok, err = pcall(vim.cmd.colorscheme, name)
          if ok then
            return
          end
          vim.opt.rtp:remove(plugin)
          table.insert(errors, plugin .. ': ' .. tostring(err))
        end
      end
    end
  end
  local ok, err = pcall(vim.cmd.colorscheme, name)
  if not ok then
    table.insert(errors, tostring(err))
    error(table.concat(errors, '\n'))
  end
end

local ok, err = pcall(function()
  if vim.api.nvim_get_hl == nil then
    error('Neovim 0.9 or newer is needed')
  end
  vim.o.termguicolors = true
  if os.getenv('CHOOK_NVIM_CLEAN') == '1' then
    load_clean()
  elseif vim.g.colors_name ~= name then
    -- Not already active through the user's config (if it is, applying
    -- it again would drop their own overrides).
    vim.cmd.colorscheme(name)
  end
end)
if ok then
  local groups = {}
  for k, v in pairs(vim.api.nvim_get_hl(0, {})) do
    groups[k] = v
  end
  result = { ok = true, colors_name = vim.g.colors_name, groups = groups }
else
  result = { ok = false, error = tostring(err) }
end
vim.fn.writefile({ vim.json.encode(result) }, out)
vim.cmd('qa!')
"#;

/// One highlight group as `nvim_get_hl` reports it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Group {
  pub fg: Option<u32>,
  pub bg: Option<u32>,
  pub bold: bool,
  pub italic: bool,
  pub underline: bool,
  /// Another group this one takes its looks from.
  pub link: Option<String>,
}

pub type Groups = BTreeMap<String, Group>;

/// Parses the groups from `nvim_get_hl`'s JSON. Neovim encodes an empty
/// group (and an empty table of groups) as `[]`, so arrays count as empty.
pub fn parse_groups(value: &Value) -> Result<Groups> {
  let Some(map) = value.as_object() else {
    if value.as_array().is_some_and(Vec::is_empty) {
      return Ok(Groups::new());
    }
    bail!("highlight groups are not a JSON object");
  };
  let color = |v: &Value, key| {
    v.get(key)
      .and_then(Value::as_u64)
      .map(|c| (c & 0xff_ffff) as u32)
  };
  let flag = |v: &Value, key| v.get(key).and_then(Value::as_bool) == Some(true);
  Ok(
    map
      .iter()
      .map(|(name, v)| {
        let group = Group {
          fg: color(v, "fg"),
          bg: color(v, "bg"),
          bold: flag(v, "bold"),
          italic: flag(v, "italic"),
          underline: flag(v, "underline"),
          link: v.get("link").and_then(Value::as_str).map(str::to_string),
        };
        (name.clone(), group)
      })
      .collect(),
  )
}

/// The looks of group `name` after following its links. None when the
/// group does not exist or its links lead nowhere or in a circle.
pub fn resolve<'a>(groups: &'a Groups, name: &str) -> Option<&'a Group> {
  let mut group = groups.get(name)?;
  // Real schemes link a few levels deep; more than this is a cycle.
  for _ in 0..64 {
    match &group.link {
      Some(next) => group = groups.get(next)?,
      None => return Some(group),
    }
  }
  None
}

/// TextMate scopes and the Neovim groups that colour them, most preferred
/// first (Treesitter `@` groups before the classic ones).
const MAPPING: &[(&str, &[&str])] = &[
  ("comment", &["@comment", "Comment"]),
  ("string", &["@string", "String"]),
  ("constant.numeric", &["@number", "Number"]),
  ("constant", &["@constant", "Constant"]),
  (
    "constant.language",
    &["@boolean", "@constant.builtin", "Boolean", "Constant"],
  ),
  (
    "keyword, keyword.control, storage",
    &["@keyword", "Keyword", "Statement"],
  ),
  // `fn`, `def`, `class`, `struct`: keywords in Neovim, storage.type in
  // TextMate grammars (where a bare storage.type is a type name).
  (
    "storage.type.function, storage.type.class, storage.type.struct, \
     storage.type.enum, storage.type.impl, storage.type.trait",
    &["@keyword.function", "@keyword", "Keyword", "Statement"],
  ),
  (
    "storage.modifier",
    &["@keyword.modifier", "@type.qualifier", "StorageClass"],
  ),
  ("keyword.operator", &["@operator", "Operator"]),
  (
    "entity.name.function, support.function, variable.function, \
     meta.function-call.generic",
    &["@function", "Function"],
  ),
  (
    "support.macro, entity.name.macro",
    &["@function.macro", "Macro"],
  ),
  ("variable", &["@variable", "Identifier"]),
  ("variable.parameter", &["@variable.parameter", "@parameter"]),
  (
    "entity.name.type, entity.name.class, entity.name.struct, \
     entity.name.enum, entity.name.trait, support.type, support.class, \
     storage.type",
    &["@type", "Type"],
  ),
  ("entity.name.namespace", &["@module", "@namespace"]),
  ("meta.preprocessor", &["@keyword.directive", "PreProc"]),
  (
    "constant.character.escape",
    &["@string.escape", "SpecialChar", "Special"],
  ),
  (
    "string.regexp",
    &["@string.regexp", "@string.regex", "Special"],
  ),
  ("entity.name.tag", &["@tag", "Tag"]),
  (
    "entity.other.attribute-name",
    &["@tag.attribute", "@attribute"],
  ),
  (
    "markup.heading, entity.name.section",
    &["@markup.heading", "@text.title", "Title"],
  ),
  ("markup.bold", &["@markup.strong", "@text.strong"]),
  ("markup.italic", &["@markup.italic", "@text.emphasis"]),
  (
    "markup.underline.link, string.other.link",
    &["@markup.link.url", "@text.uri", "Underlined"],
  ),
  (
    "markup.raw",
    &[
      "@markup.raw",
      "@markup.raw.markdown_inline",
      "@text.literal",
      "String",
    ],
  ),
  ("markup.list", &["@markup.list", "Special"]),
  ("markup.quote", &["@markup.quote", "@text.quote"]),
  (
    "markup.inserted",
    &["DiffAdd", "@diff.plus", "Added", "diffAdded"],
  ),
  (
    "markup.deleted",
    &["DiffDelete", "@diff.minus", "Removed", "diffRemoved"],
  ),
  (
    "markup.changed",
    &["DiffChange", "@diff.delta", "Changed", "diffChanged"],
  ),
  ("invalid", &["@error", "Error"]),
];

/// What one tmTheme rule says.
#[derive(Debug, PartialEq)]
struct Rule {
  fg: Option<u32>,
  font_style: String,
}

fn font_style(g: &Group) -> String {
  [
    (g.bold, "bold"),
    (g.italic, "italic"),
    (g.underline, "underline"),
  ]
  .iter()
  .filter(|(on, _)| *on)
  .map(|(_, s)| *s)
  .collect::<Vec<_>>()
  .join(" ")
}

/// The rule for one scope: the first candidate group with a colour, else
/// the first with bold/italic/underline, else nothing.
fn rule_for(groups: &Groups, candidates: &[&str]) -> Option<Rule> {
  let resolved: Vec<&Group> = candidates
    .iter()
    .filter_map(|n| resolve(groups, n))
    .collect();
  if let Some(g) = resolved.iter().find(|g| g.fg.is_some()) {
    return Some(Rule {
      fg: g.fg,
      font_style: font_style(g),
    });
  }
  resolved
    .iter()
    .map(|g| font_style(g))
    .find(|s| !s.is_empty())
    .map(|font_style| Rule {
      fg: None,
      font_style,
    })
}

fn hex(c: u32) -> String {
  format!("#{c:06x}")
}

fn escape(s: &str) -> String {
  s.replace('&', "&amp;")
    .replace('<', "&lt;")
    .replace('>', "&gt;")
    .replace('"', "&quot;")
}

fn key_string(out: &mut String, indent: &str, key: &str, value: &str) {
  let _ = writeln!(
    out,
    "{indent}<key>{key}</key>\n{indent}<string>{}</string>",
    escape(value)
  );
}

/// Converts Neovim highlight groups to a `.tmTheme` document. Fails when
/// the scheme gives nothing a colour (schemes that only set terminal
/// palette colours).
pub fn to_tmtheme(name: &str, groups: &Groups) -> Result<String> {
  let rules: Vec<(&str, Rule)> = MAPPING
    .iter()
    .filter_map(|(scope, cands)| Some((*scope, rule_for(groups, cands)?)))
    .collect();
  if !rules.iter().any(|(_, r)| r.fg.is_some()) {
    bail!(
      "colour scheme `{name}` sets no GUI colours (only terminal palette \
       colours, which chook cannot read)"
    );
  }
  let normal = resolve(groups, "Normal");
  let globals = [
    ("foreground", normal.and_then(|g| g.fg)),
    ("background", normal.and_then(|g| g.bg)),
    ("caret", resolve(groups, "Cursor").and_then(|g| g.bg)),
    ("selection", resolve(groups, "Visual").and_then(|g| g.bg)),
    (
      "lineHighlight",
      resolve(groups, "CursorLine").and_then(|g| g.bg),
    ),
  ];

  let mut out = String::from(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
     \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
     <plist version=\"1.0\">\n<dict>\n",
  );
  key_string(&mut out, "  ", "name", name);
  key_string(
    &mut out,
    "  ",
    "comment",
    &format!(
      "Converted from the Neovim colour scheme {name} by chook \
       --import-theme"
    ),
  );
  out.push_str("  <key>settings</key>\n  <array>\n");
  out.push_str("    <dict>\n      <key>settings</key>\n      <dict>\n");
  for (key, color) in globals {
    if let Some(c) = color {
      key_string(&mut out, "        ", key, &hex(c));
    }
  }
  out.push_str("      </dict>\n    </dict>\n");
  for (scope, rule) in &rules {
    out.push_str("    <dict>\n");
    key_string(&mut out, "      ", "scope", scope);
    out.push_str("      <key>settings</key>\n      <dict>\n");
    if let Some(c) = rule.fg {
      key_string(&mut out, "        ", "foreground", &hex(c));
    }
    // Written even when empty, so a rule does not inherit bold or italic
    // from a broader one (storage.type from storage, for example).
    key_string(&mut out, "        ", "fontStyle", &rule.font_style);
    out.push_str("      </dict>\n    </dict>\n");
  }
  out.push_str("  </array>\n</dict>\n</plist>\n");
  Ok(out)
}

/// A private temporary directory, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
  fn new() -> Result<TempDir> {
    let nanos = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.subsec_nanos())
      .unwrap_or(0);
    let dir = std::env::temp_dir()
      .join(format!("chook-nvim-{}-{nanos}", std::process::id()));
    std::fs::create_dir(&dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    Ok(TempDir(dir))
  }
}

impl Drop for TempDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

/// The last lines of Neovim's output, for error messages.
fn log_tail(path: &Path) -> String {
  let text = std::fs::read_to_string(path).unwrap_or_default();
  let lines: Vec<&str> =
    text.lines().filter(|l| !l.trim().is_empty()).collect();
  let tail = &lines[lines.len().saturating_sub(10)..];
  if tail.is_empty() {
    String::new()
  } else {
    format!("\nNeovim said:\n  {}", tail.join("\n  "))
  }
}

/// Drops the "/tmp/.../export.lua:12: " prefix Lua puts on errors raised
/// in chook's script; it only names a file that no longer exists.
fn strip_script_location(err: &str) -> &str {
  let Some(at) = err.find("export.lua:") else {
    return err;
  };
  let rest =
    err[at + "export.lua:".len()..].trim_start_matches(char::is_numeric);
  rest.strip_prefix(": ").unwrap_or(err)
}

/// Runs Neovim and returns the highlight groups of colour scheme `name`.
pub fn extract(name: &str, clean: bool) -> Result<Groups> {
  let tmp = TempDir::new()?;
  let script = tmp.0.join("export.lua");
  let out = tmp.0.join("groups.json");
  let log = tmp.0.join("nvim.log");
  std::fs::write(&script, SCRIPT).context("cannot write the Neovim script")?;
  let log_file = std::fs::File::create(&log)?;

  let mut cmd = Command::new("nvim");
  cmd.args(["--headless", "-i", "NONE", "-n"]);
  if clean {
    cmd.args(["-u", "NONE"]);
  }
  cmd
    .args([
      "-c",
      "lua dofile(os.getenv('CHOOK_NVIM_SCRIPT'))",
      "-c",
      "qa!",
    ])
    .env("CHOOK_NVIM_SCRIPT", &script)
    .env("CHOOK_NVIM_THEME", name)
    .env("CHOOK_NVIM_OUT", &out)
    .env("CHOOK_NVIM_CLEAN", if clean { "1" } else { "0" })
    .stdin(Stdio::null())
    .stdout(log_file.try_clone()?)
    .stderr(log_file);
  let mut child = cmd.spawn().map_err(|e| {
    if e.kind() == std::io::ErrorKind::NotFound {
      anyhow!("cannot find `nvim`; is Neovim installed and on PATH?")
    } else {
      anyhow!("cannot start nvim: {e}")
    }
  })?;
  let started = Instant::now();
  loop {
    if child.try_wait()?.is_some() {
      break;
    }
    if started.elapsed() > TIMEOUT {
      let _ = child.kill();
      let _ = child.wait();
      bail!(
        "Neovim did not finish within {} s{}{}",
        TIMEOUT.as_secs(),
        log_tail(&log),
        if clean {
          ""
        } else {
          "\nTry again with --nvim-clean to skip your Neovim config."
        }
      );
    }
    std::thread::sleep(Duration::from_millis(50));
  }

  let text = std::fs::read_to_string(&out).map_err(|_| {
    anyhow!(
      "Neovim exited without exporting the colours{}",
      log_tail(&log)
    )
  })?;
  let result: Value =
    serde_json::from_str(&text).context("cannot read Neovim's export")?;
  if result.get("ok").and_then(Value::as_bool) != Some(true) {
    let err = result
      .get("error")
      .and_then(Value::as_str)
      .map(strip_script_location)
      .unwrap_or("unknown error");
    let hint = if clean {
      ""
    } else {
      "\nIs it installed? If your Neovim config is the problem, try \
       --nvim-clean."
    };
    bail!("Neovim cannot load colour scheme `{name}`: {err}{hint}");
  }
  parse_groups(result.get("groups").unwrap_or(&Value::Null))
}

/// Rejects names that would not make a plain file name.
fn check_name(name: &str) -> Result<()> {
  let bad = name.is_empty()
    || name.starts_with('.')
    || name
      .chars()
      .any(|c| matches!(c, '/' | '\\' | ':') || c.is_control());
  if bad {
    bail!("`{name}` cannot be used as a theme name; pick another with --as");
  }
  Ok(())
}

/// `--import-theme nvim:NAME [--as OUT] [--nvim-clean]`.
pub fn import_command(
  spec: &str,
  save_as: Option<&str>,
  clean: bool,
) -> Result<()> {
  let Some(name) = spec.strip_prefix("nvim:").filter(|n| !n.is_empty()) else {
    bail!(
      "--import-theme expects nvim:NAME, e.g. nvim:tokyonight (a .tmTheme \
       file needs no import: use its path, or copy it into the themes \
       directory, see --themes)"
    );
  };
  let out_name = save_as.unwrap_or(name);
  check_name(out_name)?;
  if theme::is_builtin(out_name) && save_as.is_none() {
    bail!(
      "`{out_name}` is already built into chook (--theme {out_name}); to \
       import your own set-up of it anyway, add --as NAME"
    );
  }
  if theme::is_builtin(out_name) {
    bail!(
      "`{out_name}` is the name of a built-in theme, which would always \
       win; save it under another name with --as"
    );
  }
  let dir =
    theme::themes_dir().context("no config directory on this system")?;

  let groups = extract(name, clean)?;
  let xml = to_tmtheme(name, &groups)?;
  theme::parse_tmtheme(&xml).context("the converted theme does not load")?;

  std::fs::create_dir_all(&dir)
    .with_context(|| format!("cannot create {}", dir.display()))?;
  let path = dir.join(format!("{out_name}.{}", theme::EXTENSION));
  let verb = if path.exists() { "replaced" } else { "wrote" };
  std::fs::write(&path, xml)
    .with_context(|| format!("cannot write {}", path.display()))?;
  println!("{verb} {}", path.display());
  println!(
    "Use it with theme = \"{out_name}\" in the config file, or try it \
     first with --theme {out_name}."
  );
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use syntect::highlighting::{FontStyle, Highlighter};
  use syntect::parsing::ScopeStack;

  fn groups(json: &str) -> Groups {
    parse_groups(&serde_json::from_str(json).unwrap()).unwrap()
  }

  /// A small scheme shaped like `nvim_get_hl` output.
  const SAMPLE: &str = r##"{
    "Normal": {"fg": 16186106, "bg": 1052688},
    "Comment": {"fg": 10395294, "italic": true, "cterm": {"italic": true}},
    "@comment": {"link": "Comment"},
    "String": {"fg": 16370514},
    "Keyword": {"fg": 10082877, "bold": true},
    "Statement": {"link": "Keyword"},
    "@keyword": {"link": "Statement"},
    "Title": {"fg": 14738154, "bold": true},
    "@markup.heading": {"link": "Title"},
    "@markup.raw": [],
    "@markup.strong": {"bold": true},
    "Special": {"fg": 9238775},
    "DiffAdd": {"bg": 1234},
    "Added": {"fg": 7327525},
    "Visual": {"bg": 3026478},
    "Loop1": {"link": "Loop2"},
    "Loop2": {"link": "Loop1"},
    "Dangling": {"link": "Nowhere"},
    "Cterm": {"ctermfg": 3}
  }"##;

  #[test]
  fn links_are_followed() {
    let g = groups(SAMPLE);
    let kw = resolve(&g, "@keyword").unwrap();
    assert_eq!(kw.fg, Some(0x99da3d));
    assert!(kw.bold);
    assert_eq!(resolve(&g, "@comment").unwrap().fg, Some(0x9e9e9e));
  }

  #[test]
  fn broken_links_resolve_to_nothing() {
    let g = groups(SAMPLE);
    assert_eq!(resolve(&g, "Loop1"), None);
    assert_eq!(resolve(&g, "Dangling"), None);
    assert_eq!(resolve(&g, "Missing"), None);
  }

  #[test]
  fn empty_groups_parse_as_arrays_or_objects() {
    let g = groups(SAMPLE);
    assert_eq!(resolve(&g, "@markup.raw"), Some(&Group::default()));
    assert!(groups("[]").is_empty());
    assert_eq!(resolve(&g, "Cterm").unwrap().fg, None);
  }

  #[test]
  fn candidates_without_colour_are_skipped() {
    let g = groups(SAMPLE);
    // @markup.raw is empty: falls back to String.
    let raw = rule_for(&g, &["@markup.raw", "String"]).unwrap();
    assert_eq!(raw.fg, Some(0xf9cb52));
    // DiffAdd has only a background: Added gives the colour.
    let add = rule_for(&g, &["DiffAdd", "Added"]).unwrap();
    assert_eq!(add.fg, Some(0x6fcf25));
    // Bold without a colour is kept as a font style only.
    let bold = rule_for(&g, &["@markup.strong"]).unwrap();
    assert_eq!((bold.fg, bold.font_style.as_str()), (None, "bold"));
    // Nothing at all: no rule.
    assert_eq!(rule_for(&g, &["Cterm", "Missing", "Loop1"]), None);
  }

  fn style(theme: &syntect::highlighting::Theme, stack: &str) -> (u32, u8) {
    let stack: ScopeStack = stack.parse().unwrap();
    let s = Highlighter::new(theme).style_for_stack(stack.as_slice());
    let c = s.foreground;
    (
      (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b),
      s.font_style.bits(),
    )
  }

  #[test]
  fn tmtheme_round_trips_through_syntect() {
    let xml = to_tmtheme("sample <&>", &groups(SAMPLE)).unwrap();
    let t = theme::parse_tmtheme(&xml).unwrap();
    assert_eq!(t.name.as_deref(), Some("sample <&>"));
    let s = &t.settings;
    assert_eq!(
      s.foreground.map(|c| (c.r, c.g, c.b)),
      Some((0xf6, 0xfa, 0xfa))
    );
    assert_eq!(
      s.background.map(|c| (c.r, c.g, c.b)),
      Some((0x10, 0x10, 0x10))
    );
    assert_eq!(
      s.selection.map(|c| (c.r, c.g, c.b)),
      Some((0x2e, 0x2e, 0x2e))
    );
    let bold = FontStyle::BOLD.bits();
    let italic = FontStyle::ITALIC.bits();
    assert_eq!(
      style(&t, "source.python keyword.control.flow.return.python"),
      (0x99da3d, bold)
    );
    assert_eq!(
      style(&t, "source.rust storage.type.function.rust"),
      (0x99da3d, bold)
    );
    assert_eq!(
      style(&t, "source.rust string.quoted.double.rust"),
      (0xf9cb52, 0)
    );
    assert_eq!(
      style(&t, "source.rust comment.line.double-slash.rust"),
      (0x9e9e9e, italic)
    );
    assert_eq!(
      style(&t, "text.html.markdown markup.heading.1.markdown"),
      (0xe0e2ea, bold)
    );
    assert_eq!(
      style(&t, "text.html.markdown markup.raw.inline.markdown"),
      (0xf9cb52, 0)
    );
    assert_eq!(
      style(&t, "text.html.markdown markup.list.unnumbered.markdown"),
      (0x8cf8f7, 0)
    );
    assert_eq!(style(&t, "source.diff markup.inserted.diff"), (0x6fcf25, 0));
    // No Type group in the sample: storage.type has no rule and so is not
    // written as black; it inherits the keyword rule for `storage`.
    assert_eq!(style(&t, "source.rust storage.type.rust"), (0x99da3d, bold));
  }

  #[test]
  fn scheme_without_gui_colours_is_rejected() {
    let err = to_tmtheme("x", &groups(r#"{"Normal": {"ctermfg": 7}}"#))
      .unwrap_err()
      .to_string();
    assert!(err.contains("no GUI colours"), "{err}");
  }

  #[test]
  fn lua_error_locations_are_dropped() {
    assert_eq!(
      strip_script_location(
        "/tmp/chook-nvim-1-2/export.lua:48: Vim:E185: Cannot find color \
         scheme 'x'"
      ),
      "Vim:E185: Cannot find color scheme 'x'"
    );
    assert_eq!(strip_script_location("plain"), "plain");
  }

  #[test]
  fn theme_names_must_be_file_names() {
    assert!(check_name("tokyonight-storm").is_ok());
    for bad in ["", ".hidden", "a/b", "a\\b", "c:x"] {
      assert!(check_name(bad).is_err(), "{bad}");
    }
  }
}
