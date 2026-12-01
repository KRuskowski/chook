//! Office documents as text: Word (.docx, .docm, .dotx), Excel (.xlsx,
//! .xlsm, .xlsb, .xls), PowerPoint (.pptx, .pptm) and their OpenDocument
//! counterparts (.odt, .ods, .odp) become Markdown the model can read.
//!
//! [`detect`] tells an Office file by its content (not its name), and
//! [`convert`] turns it into a [`Converted`]: Markdown text with the
//! document's structure, and what the reader should know about it.
//!
//! - **Word** and **Writer** ([`word`], [`odf`]): headings (Heading
//!   styles become `#` levels), lists, tables as Markdown tables,
//!   footnotes and endnotes (`[^1]`), comments (marked in the text,
//!   listed at the end with what they comment on), links, headers and
//!   footers once. Tracked changes are shown accepted (inserted text in,
//!   deleted text out), and the result says that there are some.
//! - **Excel** and **Calc** ([`sheet`], through calamine): per sheet a
//!   table with the row numbers and column letters, so every value has
//!   its cell reference; the header row when there is one; values as last
//!   saved, formulas with them (`=SUM(B2:B9) → 3400`), merged cells,
//!   hidden sheets marked, dates and number formats rendered. Sheets are
//!   cut into blocks of rows (`Sales!A1:F40`), so a large one is indexed
//!   by block and read by range ([`sheet::read_range`]).
//! - **PowerPoint** and **Impress** ([`slides`], [`odf`]): per slide its
//!   title, text, tables and speaker notes; hidden slides marked.
//!
//! Only what is saved in the file is read: a document open in Word or
//! Excel is read as it was last saved, its unsaved changes are not in it
//! (chook does not talk to the running programs). The lock files Office
//! keeps beside an open document (`~$report.docx`, `.~lock.report.odt#`)
//! are not documents ([`is_lock_file`]).
//!
//! Hostile files are safe to read: ZIPs are unpacked within limits
//! ([`package::LIMITS`], no zip bombs), XML is read without its DTD (no
//! external entities, no entity expansion; [`xml`]), sheets are read up to
//! [`sheet::MAX_CELLS`] cells, and password-protected files are refused
//! with a message that says so. Macros are never run: a `.docm` or
//! `.xlsm` is read like any other document.

pub mod package;
pub mod sheet;
pub mod slides;
pub mod word;
pub mod xml;

mod odf;

#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod tests;

use anyhow::{Result, bail};

use package::{Compound, LIMITS, Package};

/// What kind of document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
  Word,
  Spreadsheet,
  Presentation,
}

/// An Office file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
  Docx,
  Docm,
  Dotx,
  Odt,
  Xlsx,
  Xlsm,
  Xlsb,
  Xls,
  Ods,
  Pptx,
  Pptm,
  Odp,
  /// Word 97-2003: recognised, not read.
  Doc,
  /// PowerPoint 97-2003: recognised, not read.
  Ppt,
}

impl Format {
  pub fn kind(self) -> Kind {
    match self {
      Format::Docx
      | Format::Docm
      | Format::Dotx
      | Format::Odt
      | Format::Doc => Kind::Word,
      Format::Xlsx
      | Format::Xlsm
      | Format::Xlsb
      | Format::Xls
      | Format::Ods => Kind::Spreadsheet,
      Format::Pptx | Format::Pptm | Format::Odp | Format::Ppt => {
        Kind::Presentation
      }
    }
  }

  /// The usual extension, without the dot.
  pub fn ext(self) -> &'static str {
    match self {
      Format::Docx => "docx",
      Format::Docm => "docm",
      Format::Dotx => "dotx",
      Format::Odt => "odt",
      Format::Xlsx => "xlsx",
      Format::Xlsm => "xlsm",
      Format::Xlsb => "xlsb",
      Format::Xls => "xls",
      Format::Ods => "ods",
      Format::Pptx => "pptx",
      Format::Pptm => "pptm",
      Format::Odp => "odp",
      Format::Doc => "doc",
      Format::Ppt => "ppt",
    }
  }

  /// `a Word document`, `an Excel workbook`.
  pub fn label(self) -> &'static str {
    match self {
      Format::Docx | Format::Dotx | Format::Doc => "a Word document",
      Format::Docm => "a Word document with macros (not run)",
      Format::Odt => "an OpenDocument text",
      Format::Xlsx | Format::Xlsb | Format::Xls => "an Excel workbook",
      Format::Xlsm => "an Excel workbook with macros (not run)",
      Format::Ods => "an OpenDocument spreadsheet",
      Format::Pptx | Format::Ppt => "a PowerPoint presentation",
      Format::Pptm => "a PowerPoint presentation with macros (not run)",
      Format::Odp => "an OpenDocument presentation",
    }
  }

  /// The program a user edits it in.
  pub fn app(self) -> &'static str {
    match self {
      Format::Docx | Format::Docm | Format::Dotx | Format::Doc => "Word",
      Format::Xlsx | Format::Xlsm | Format::Xlsb | Format::Xls => "Excel",
      Format::Pptx | Format::Pptm | Format::Ppt => "PowerPoint",
      Format::Odt => "LibreOffice Writer",
      Format::Ods => "LibreOffice Calc",
      Format::Odp => "LibreOffice Impress",
    }
  }

  /// The format a file called `name` has by its extension, if Office.
  pub fn of_name(name: &str) -> Option<Format> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
      "docx" => Format::Docx,
      "docm" => Format::Docm,
      "dotx" | "dotm" => Format::Dotx,
      "odt" | "ott" => Format::Odt,
      "xlsx" | "xltx" => Format::Xlsx,
      "xlsm" | "xltm" => Format::Xlsm,
      "xlsb" => Format::Xlsb,
      "xls" | "xlt" => Format::Xls,
      "ods" | "ots" => Format::Ods,
      "pptx" | "potx" | "ppsx" => Format::Pptx,
      "pptm" | "potm" | "ppsm" => Format::Pptm,
      "odp" | "otp" => Format::Odp,
      "doc" | "dot" => Format::Doc,
      "ppt" | "pps" | "pot" => Format::Ppt,
      _ => return None,
    })
  }
}

/// A converted document.
#[derive(Debug, Clone, PartialEq)]
pub struct Converted {
  pub format: Format,
  /// The document as Markdown.
  pub text: String,
  /// What to know about it: tracked changes, comments, hidden sheets,
  /// what was left out.
  pub notes: Vec<String>,
  /// A workbook's sheets.
  pub sheets: Vec<sheet::SheetInfo>,
  /// A presentation's slides.
  pub slides: u32,
}

impl Converted {
  /// The line that says what the text is, for the model and the user:
  /// `[report.docx: a Word document (.docx), converted to text by chook;
  /// the file as last saved ...]`.
  pub fn banner(&self, name: &str) -> String {
    let mut s = format!(
      "[{name}: {} (.{}), converted to text by chook. This is the file as \
       last saved: changes not yet saved in {} are not in it.",
      self.format.label(),
      self.format.ext(),
      self.format.app()
    );
    for n in &self.notes {
      s.push(' ');
      s.push_str(n);
    }
    s.push(']');
    s
  }

  /// The banner, a blank line and the text.
  pub fn with_banner(&self, name: &str) -> String {
    format!("{}\n\n{}", self.banner(name), self.text)
  }
}

/// The note for the editor: `converted from .docx — edit the original in
/// Word; shows the file as last saved`.
pub fn edit_note(format: Format) -> String {
  format!(
    "converted from .{} — edit the original in {}; this shows the file \
     as last saved",
    format.ext(),
    format.app()
  )
}

/// Whether a file of these first bytes may be an Office file and is worth
/// reading whole to [`detect`] it: a ZIP or an OLE compound file.
pub fn maybe(head: &[u8]) -> bool {
  package::is_zip(head) || package::is_cfb(head)
}

/// The Office format of a file called `name` with `bytes`, by its
/// content; none when it is not an Office file chook knows (another ZIP,
/// an OLE file that is not Office). A password-protected file is known
/// by its name's extension only (its content is encrypted).
pub fn detect(name: &str, bytes: &[u8]) -> Option<Format> {
  let by_name = Format::of_name(name);
  if package::is_cfb(bytes) {
    return match package::compound(bytes) {
      Compound::Xls => Some(Format::Xls),
      Compound::Doc => Some(Format::Doc),
      Compound::Ppt => Some(Format::Ppt),
      Compound::Encrypted => by_name.filter(|f| {
        !matches!(f, Format::Doc | Format::Ppt | Format::Xls)
          && !matches!(f, Format::Odt | Format::Ods | Format::Odp)
      }),
      Compound::Other => None,
    };
  }
  if !package::is_zip(bytes) {
    return None;
  }
  let mut pkg = Package::open(bytes, LIMITS).ok()?;
  zip_format(&mut pkg, by_name)
}

/// The format of an Office ZIP, by its main part (or ODF `mimetype`).
fn zip_format(pkg: &mut Package, by_name: Option<Format>) -> Option<Format> {
  let pick = |kind: Kind, default: Format| -> Format {
    match by_name {
      Some(f)
        if f.kind() == kind && !matches!(f, Format::Doc | Format::Ppt) =>
      {
        f
      }
      _ => default,
    }
  };
  if pkg.has("mimetype") {
    let mime = pkg.text("mimetype").ok()??;
    let mime = mime.trim();
    let base = "application/vnd.oasis.opendocument.";
    return match mime.strip_prefix(base) {
      Some("text" | "text-template" | "text-master") => Some(Format::Odt),
      Some("spreadsheet" | "spreadsheet-template") => Some(Format::Ods),
      Some("presentation" | "presentation-template") => Some(Format::Odp),
      _ => None,
    };
  }
  let main = main_part(pkg)?;
  let lower = main.to_lowercase();
  if lower.ends_with(".bin") && lower.starts_with("xl/") {
    return Some(Format::Xlsb);
  }
  if lower.starts_with("word/") {
    return Some(pick(Kind::Word, Format::Docx));
  }
  if lower.starts_with("xl/") {
    let f = pick(Kind::Spreadsheet, Format::Xlsx);
    return Some(if matches!(f, Format::Xls | Format::Ods | Format::Xlsb) {
      Format::Xlsx
    } else {
      f
    });
  }
  if lower.starts_with("ppt/") {
    let f = pick(Kind::Presentation, Format::Pptx);
    return Some(if f == Format::Odp { Format::Pptx } else { f });
  }
  None
}

/// The main part of an Office Open XML package (`word/document.xml`), by
/// its package relationships, else by the usual names.
pub(crate) fn main_part(pkg: &mut Package) -> Option<String> {
  if let Ok(rels) = pkg.rels("")
    && let Some(r) = rels
      .values()
      .filter(|r| r.kind == "officeDocument" && !r.external)
      .min_by(|a, b| a.target.cmp(&b.target))
    && pkg.has(&r.target)
  {
    return Some(r.target.clone());
  }
  [
    "word/document.xml",
    "xl/workbook.xml",
    "xl/workbook.bin",
    "ppt/presentation.xml",
  ]
  .into_iter()
  .find(|n| pkg.has(n))
  .map(str::to_string)
}

/// Converts an Office file; see the module docs. The error says why it
/// cannot be read (password, an old format, damage).
pub fn convert(name: &str, bytes: &[u8]) -> Result<Converted> {
  convert_within(name, bytes, LIMITS)
}

/// [`convert`] with other ZIP limits (tests).
pub fn convert_within(
  name: &str,
  bytes: &[u8],
  limits: package::Limits,
) -> Result<Converted> {
  let by_name = Format::of_name(name);
  if package::is_cfb(bytes) {
    match package::compound(bytes) {
      Compound::Encrypted => bail!(password(name, by_name)),
      Compound::Xls => return sheet::convert_xls(bytes),
      Compound::Doc => bail!(
        "`{name}` is an old Word document (.doc, Word 97-2003); chook reads \
         .docx. Save it as a Word document (.docx) in Word and read that."
      ),
      Compound::Ppt => bail!(
        "`{name}` is an old PowerPoint presentation (.ppt, 97-2003); chook \
         reads .pptx. Save it as .pptx in PowerPoint and read that."
      ),
      Compound::Other => bail!("`{name}` is not an Office document"),
    }
  }
  if !package::is_zip(bytes) {
    bail!("`{name}` is not an Office document");
  }
  let mut pkg = match Package::open(bytes, limits) {
    Ok(p) => p,
    Err(e) if format!("{e}").starts_with("encrypted") => {
      bail!(password(name, by_name))
    }
    Err(e) => bail!("cannot read `{name}`: {e:#}"),
  };
  let Some(format) = zip_format(&mut pkg, by_name) else {
    bail!("`{name}` is a ZIP archive, not an Office document");
  };
  if odf_encrypted(&mut pkg) {
    bail!(password(name, Some(format)));
  }
  let out = match format {
    Format::Docx | Format::Docm | Format::Dotx => word::convert(&mut pkg),
    Format::Odt => odf::convert_text(&mut pkg),
    Format::Pptx | Format::Pptm => slides::convert(&mut pkg),
    Format::Odp => odf::convert_slides(&mut pkg),
    Format::Xlsx | Format::Xlsm | Format::Xlsb | Format::Ods => {
      drop(pkg);
      let mut check = Package::open(bytes, limits)?;
      check
        .check_all()
        .map_err(|e| anyhow::anyhow!("cannot read `{name}`: {e:#}"))?;
      drop(check);
      sheet::convert_zip(bytes, format)
    }
    Format::Xls | Format::Doc | Format::Ppt => unreachable!("not a ZIP"),
  };
  let mut c =
    out.map_err(|e| anyhow::anyhow!("cannot read `{name}`: {e:#}"))?;
  c.format = format;
  Ok(c)
}

/// An OpenDocument file whose parts are encrypted (its manifest says).
fn odf_encrypted(pkg: &mut Package) -> bool {
  if !pkg.has("META-INF/manifest.xml") {
    return false;
  }
  match pkg.text("META-INF/manifest.xml") {
    Ok(Some(t)) => t.contains("encryption-data"),
    _ => false,
  }
}

fn password(name: &str, f: Option<Format>) -> String {
  let app = f.map_or("the program that made it", |f| f.app());
  format!(
    "`{name}` is protected with a password, so chook cannot read it. Open \
     it in {app}, remove the password (or save a copy without one) and \
     read that."
  )
}

/// Whether `name` is a lock file an Office program keeps beside an open
/// document (`~$report.docx`; LibreOffice's `.~lock.report.odt#`): not a
/// document, skipped in listings, searches and indexing.
pub fn is_lock_file(name: &str) -> bool {
  let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
  base.starts_with("~$") || (base.starts_with(".~lock.") && base.ends_with('#'))
}

/// A cell of a Markdown table: `|` escaped, line breaks as `<br>`.
pub(crate) fn cell(s: &str) -> String {
  let t = s.trim();
  let mut out = String::with_capacity(t.len());
  let mut lines = t.lines().map(str::trim).filter(|l| !l.is_empty());
  if let Some(first) = lines.next() {
    out.push_str(first);
  }
  for l in lines {
    out.push_str("<br>");
    out.push_str(l);
  }
  out.replace('|', "\\|")
}

/// A Markdown table of `rows`, the first as its header; rows shorter than
/// the longest are filled. A single cell is its text.
pub(crate) fn md_table(rows: &[Vec<String>]) -> String {
  let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
  if rows.is_empty() || cols == 0 {
    return String::new();
  }
  if rows.len() == 1 && cols == 1 {
    return rows[0][0].trim().to_string();
  }
  let line = |r: &Vec<String>| -> String {
    let mut s = String::from("|");
    for i in 0..cols {
      let c = r.get(i).map(|c| cell(c)).unwrap_or_default();
      s.push(' ');
      s.push_str(&c);
      s.push_str(" |");
    }
    s
  };
  let mut out = line(&rows[0]);
  out.push('\n');
  out.push('|');
  out.push_str(&"---|".repeat(cols));
  for r in &rows[1..] {
    out.push('\n');
    out.push_str(&line(r));
  }
  out
}

/// Blocks of text joined as Markdown: list items one per line, anything
/// else with a blank line between.
pub(crate) fn join_blocks(blocks: &[Block]) -> String {
  let mut out = String::new();
  let mut prev: Option<&Block> = None;
  for b in blocks {
    if b.text.trim().is_empty() {
      continue;
    }
    if !out.is_empty() {
      let same_list =
        prev.is_some_and(|p| p.list && b.list && p.group == b.group);
      out.push_str(if same_list { "\n" } else { "\n\n" });
    }
    out.push_str(b.text.trim_end());
    prev = Some(b);
  }
  out
}

/// A paragraph, heading, list item or table of a converted document.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Block {
  pub text: String,
  /// A list item: joins the item before it without a blank line when
  /// both are of the same list (`group`).
  pub list: bool,
  pub group: String,
}

impl Block {
  pub fn para(text: impl Into<String>) -> Block {
    Block {
      text: text.into(),
      list: false,
      group: String::new(),
    }
  }

  pub fn item(text: impl Into<String>) -> Block {
    Block::item_in(text, "")
  }

  /// An item of the list `group`.
  pub fn item_in(text: impl Into<String>, group: &str) -> Block {
    Block {
      text: text.into(),
      list: true,
      group: group.to_string(),
    }
  }
}

/// Whitespace as Markdown text keeps it: runs of spaces and tabs within
/// a line become one space, lines are trimmed, empty lines dropped.
pub(crate) fn tidy(s: &str) -> String {
  let mut out = String::new();
  for line in s.split('\n') {
    let words: Vec<&str> = line.split([' ', '\t', '\u{a0}']).collect();
    let mut l = String::new();
    for w in words.into_iter().filter(|w| !w.is_empty()) {
      if !l.is_empty() {
        l.push(' ');
      }
      l.push_str(w);
    }
    if l.is_empty() {
      continue;
    }
    if !out.is_empty() {
      out.push('\n');
    }
    out.push_str(&l);
  }
  out
}

/// `1 insertion`, `2 deletions`.
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
  if n == 1 {
    format!("1 {one}")
  } else {
    format!("{n} {many}")
  }
}
