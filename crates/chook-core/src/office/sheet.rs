//! Workbooks (.xlsx, .xlsm, .xlsb, .xls, .ods) as Markdown, read with
//! calamine; see the module docs of [`super`].
//!
//! Each sheet becomes a section:
//!
//! ```text
//! ## Sheet "Sales" (A1:D9; header row 1: Region, Q1, Q2, Total)
//!
//! ### Sales!A1:D9
//!
//! | Row | A: Region | B: Q1 | C: Q2 | D: Total |
//! |---|---|---|---|---|
//! | 2 | North | 100 | 200 | =SUM(B2:C2) → 300 |
//! ```
//!
//! The row numbers and column letters give every value its cell
//! reference. The header row (the first row, when it is all short
//! distinct labels above more rows) names the columns. Values are those
//! last saved; a formula comes with its value. Dates and times are
//! written as dates (`2024-03-15`, `14:30`), numbers in their cell's
//! format where it says percent, decimals, thousands or a currency
//! (`12.5%`, `1,234.50 €`), else without float noise. A merged cell is
//! marked in its top-left cell. Hidden sheets are marked; chart sheets
//! are listed. Only columns and rows with values are written.
//!
//! The rows are cut into blocks of about one passage each
//! (`### Sales!A41:D80`, the column labels repeated), so a large sheet
//! is indexed by block, and [`read_range`] reads a range back from the
//! text (`Sales!A1:F200`).
//!
//! At most [`MAX_CELLS`] cells are read from a workbook; xlsx and xlsb
//! sheets are streamed. Before calamine builds a sheet as a whole (xls,
//! ods) its size is checked from the file ([`xls_boxes`], [`ods_boxes`]),
//! so a small hostile file cannot make it allocate gigabytes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;

use anyhow::{Result, anyhow, bail};
use calamine::{
  Data, DataRef, Dimensions, ExcelDateTime, Ods, Reader, SheetType,
  SheetVisible, Xls, Xlsb, Xlsx,
};

use super::{Converted, Format};

/// The most cells read from one workbook.
pub const MAX_CELLS: usize = 1_000_000;
/// The largest sheet (rows × columns of its used area) calamine may
/// build whole (xls, ods): about 100 MB.
const MAX_BOX: u64 = 3_000_000;
/// The most columns written per sheet.
const MAX_COLUMNS: usize = 256;
/// About how many bytes of rows a block holds.
const BLOCK_BYTES: usize = 2400;
/// The longest text of one cell written.
const MAX_CELL_CHARS: usize = 2000;

/// What a sheet holds, for outlines.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SheetInfo {
  pub name: String,
  /// The used range, `A1:F200`; none for an empty sheet.
  pub range: Option<String>,
  /// Rows and columns with values.
  pub rows: u32,
  pub cols: u32,
  /// The header row's number, and its labels.
  pub header: Option<u32>,
  pub labels: Vec<String>,
  pub hidden: bool,
  /// A chart (or another sheet without cells).
  pub chart: bool,
  /// Not all of it was read ([`MAX_CELLS`]).
  pub cut: bool,
  pub formulas: u32,
}

impl SheetInfo {
  /// `Sales: A1:F200, 200 rows × 6 columns, header row 1 (Region, Q1, …)`.
  pub fn line(&self) -> String {
    let mut s = format!("\"{}\"", self.name);
    if self.chart {
      s.push_str(": a chart");
    } else {
      match &self.range {
        Some(r) => s.push_str(&format!(
          ": {r}, {} × {}",
          super::count(self.rows as usize, "row", "rows"),
          super::count(self.cols as usize, "column", "columns")
        )),
        None => s.push_str(": empty"),
      }
      if let Some(h) = self.header {
        let labels: Vec<&str> =
          self.labels.iter().take(12).map(String::as_str).collect();
        let more = if self.labels.len() > 12 { ", …" } else { "" };
        s.push_str(&format!(", header row {h} ({}{more})", labels.join(", ")));
      }
      if self.formulas > 0 {
        s.push_str(&format!(
          ", {}",
          super::count(self.formulas as usize, "formula", "formulas")
        ));
      }
    }
    if self.hidden {
      s.push_str(" (hidden)");
    }
    if self.cut {
      s.push_str(" (cut: too many cells)");
    }
    s
  }
}

/// A cell's value.
#[derive(Debug, Clone, PartialEq)]
enum Value {
  Empty,
  Text(String),
  Number(f64),
  Bool(bool),
  /// Already written: a date, a time, an error, an ISO value.
  Shown(String),
}

#[derive(Debug, Clone, PartialEq)]
struct CellData {
  value: Value,
  formula: Option<String>,
  /// The cell's number format code.
  format: Option<String>,
}

/// A sheet as read: its cells by (row, column), from 0.
#[derive(Debug, Default)]
struct SheetData {
  name: String,
  hidden: bool,
  chart: bool,
  cut: bool,
  /// Too large to read at all: its rows × columns.
  too_large: Option<u64>,
  cells: BTreeMap<(u32, u32), CellData>,
  merged: Vec<Dimensions>,
}

fn value_of(d: &DataRef) -> Value {
  match d {
    DataRef::Empty => Value::Empty,
    DataRef::String(s) => Value::Text(s.clone()),
    DataRef::SharedString(s) => Value::Text(s.to_string()),
    DataRef::Int(i) => Value::Number(*i as f64),
    DataRef::Float(f) => Value::Number(*f),
    DataRef::Bool(b) => Value::Bool(*b),
    DataRef::DateTime(dt) => Value::Shown(date(dt)),
    DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => Value::Shown(iso(s)),
    DataRef::Error(e) => Value::Shown(e.to_string()),
  }
}

fn value_of_data(d: &Data) -> Value {
  match d {
    Data::Empty => Value::Empty,
    Data::String(s) => Value::Text(s.clone()),
    Data::Int(i) => Value::Number(*i as f64),
    Data::Float(f) => Value::Number(*f),
    Data::Bool(b) => Value::Bool(*b),
    Data::DateTime(dt) => Value::Shown(date(dt)),
    Data::DateTimeIso(s) | Data::DurationIso(s) => Value::Shown(iso(s)),
    Data::Error(e) => Value::Shown(e.to_string()),
  }
}

/// An ISO date as written by LibreOffice, shortened: `2024-03-15T00:00:00`
/// → `2024-03-15`.
fn iso(s: &str) -> String {
  s.strip_suffix("T00:00:00").unwrap_or(s).to_string()
}

/// A date, time or duration as people read it.
fn date(dt: &ExcelDateTime) -> String {
  let v = dt.as_f64();
  if dt.is_duration() {
    let secs = (v * 86_400.0).round() as i64;
    let sign = if secs < 0 { "-" } else { "" };
    let secs = secs.abs();
    return format!(
      "{sign}{}:{:02}:{:02}",
      secs / 3600,
      secs / 60 % 60,
      secs % 60
    );
  }
  let (y, mo, d, h, mi, s, ms) = dt.to_ymd_hms_milli();
  let time = if s == 0 && ms == 0 {
    format!("{h:02}:{mi:02}")
  } else {
    format!("{h:02}:{mi:02}:{s:02}")
  };
  if (0.0..1.0).contains(&v) {
    return time;
  }
  let day = format!("{y:04}-{mo:02}-{d:02}");
  if h == 0 && mi == 0 && s == 0 && ms == 0 {
    day
  } else {
    format!("{day} {time}")
  }
}

/// A number without float noise: integers as they are, others to ten
/// significant digits.
fn general(v: f64) -> String {
  if !v.is_finite() {
    return v.to_string();
  }
  if v.fract() == 0.0 && v.abs() < 1e15 {
    return format!("{}", v as i64);
  }
  let a = v.abs();
  if !(1e-6..1e15).contains(&a) {
    return format!("{v:e}");
  }
  let int_digits = a.log10().floor() as i32 + 1;
  let decimals = (10 - int_digits).clamp(0, 15) as usize;
  trim_zeros(&format!("{v:.decimals$}"))
}

fn trim_zeros(s: &str) -> String {
  if s.contains('.') {
    s.trim_end_matches('0').trim_end_matches('.').to_string()
  } else {
    s.to_string()
  }
}

/// `1234567.5` with thousands → `1,234,567.5`.
fn group(s: &str) -> String {
  let (sign, rest) = match s.strip_prefix('-') {
    Some(r) => ("-", r),
    None => ("", s),
  };
  let (int, frac) = match rest.split_once('.') {
    Some((i, f)) => (i, Some(f)),
    None => (rest, None),
  };
  let mut out = String::new();
  for (i, c) in int.chars().enumerate() {
    if i > 0 && (int.len() - i) % 3 == 0 {
      out.push(',');
    }
    out.push(c);
  }
  match frac {
    Some(f) => format!("{sign}{out}.{f}"),
    None => format!("{sign}{out}"),
  }
}

/// A number in its cell's format: percent, fixed decimals, thousands,
/// a currency symbol; anything else as [`general`].
fn formatted(v: f64, code: &str) -> String {
  // The section for positive numbers (and the others, without a
  // section of their own).
  let section = code.split(';').next().unwrap_or(code);
  let lower = section.to_lowercase();
  if lower == "general" || lower.is_empty() || section == "@" {
    return general(v);
  }
  // Text in quotes, escaped characters and [$€-407] locale currency.
  let mut symbol = String::new();
  let mut plain = String::new();
  let mut chars = section.chars().peekable();
  let mut before_digits = true;
  let mut symbol_first = false;
  while let Some(c) = chars.next() {
    match c {
      '"' => {
        let mut lit = String::new();
        for d in chars.by_ref() {
          if d == '"' {
            break;
          }
          lit.push(d);
        }
        if symbol.is_empty() && !lit.trim().is_empty() {
          symbol = lit.trim().to_string();
          symbol_first = before_digits;
        }
      }
      '\\' => {
        if let Some(d) = chars.next()
          && symbol.is_empty()
          && !d.is_whitespace()
        {
          symbol = d.to_string();
          symbol_first = before_digits;
        }
      }
      '[' => {
        let mut inner = String::new();
        for d in chars.by_ref() {
          if d == ']' {
            break;
          }
          inner.push(d);
        }
        if let Some(cur) = inner.strip_prefix('$') {
          let cur = cur.split('-').next().unwrap_or("");
          if symbol.is_empty() && !cur.is_empty() {
            symbol = cur.to_string();
            symbol_first = before_digits;
          }
        }
      }
      '$' | '€' | '£' | '¥' => {
        if symbol.is_empty() {
          symbol = c.to_string();
          symbol_first = before_digits;
        }
      }
      '_' | '*' => {
        chars.next();
      }
      '0' | '#' | '?' => {
        before_digits = false;
        plain.push(c);
      }
      _ => plain.push(c),
    }
  }
  if plain.contains('/') || plain.to_lowercase().contains('e') {
    // Fractions and scientific notation: plainly.
    return general(v);
  }
  let percent = plain.contains('%');
  let decimals = plain
    .split_once('.')
    .map(|(_, f)| f.chars().filter(|c| matches!(c, '0' | '#' | '?')).count())
    .unwrap_or(0)
    .min(15);
  let thousands = plain
    .split('.')
    .next()
    .is_some_and(|i| i.contains(',') && i.contains(['0', '#']));
  if !percent
    && symbol.is_empty()
    && !thousands
    && !plain.contains('.')
    && !plain.contains(['0', '#'])
  {
    return general(v);
  }
  let x = if percent { v * 100.0 } else { v };
  let mut s = format!("{x:.decimals$}");
  if s.starts_with('-') && s.trim_start_matches(['-', '0', '.']).is_empty() {
    s = s.trim_start_matches('-').to_string();
  }
  if thousands {
    s = group(&s);
  }
  if percent {
    s.push('%');
  }
  if !symbol.is_empty() {
    if symbol_first {
      s = format!("{symbol}{s}");
    } else {
      s = format!("{s} {symbol}");
    }
  }
  s
}

impl CellData {
  fn shown(&self) -> String {
    let v = match &self.value {
      Value::Empty => String::new(),
      Value::Text(t) => t.clone(),
      Value::Number(n) => match &self.format {
        Some(f) => formatted(*n, f),
        None => general(*n),
      },
      Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
      Value::Shown(s) => s.clone(),
    };
    let v = if v.chars().count() > MAX_CELL_CHARS {
      let mut s: String = v.chars().take(MAX_CELL_CHARS).collect();
      s.push('…');
      s
    } else {
      v
    };
    match &self.formula {
      Some(f) if v.is_empty() => format!("={f}"),
      Some(f) => format!("={f} → {v}"),
      None => v,
    }
  }
}

/// `0` → `A`, `27` → `AB`.
pub fn column_name(mut c: u32) -> String {
  let mut s = Vec::new();
  loop {
    s.push(b'A' + (c % 26) as u8);
    if c < 26 {
      break;
    }
    c = c / 26 - 1;
  }
  s.reverse();
  String::from_utf8(s).unwrap_or_default()
}

/// `AB` → 27.
pub fn column_index(s: &str) -> Option<u32> {
  if s.is_empty() || s.len() > 3 {
    return None;
  }
  let mut n: u32 = 0;
  for b in s.bytes() {
    let b = b.to_ascii_uppercase();
    if !b.is_ascii_uppercase() {
      return None;
    }
    n = n * 26 + (b - b'A' + 1) as u32;
  }
  Some(n - 1)
}

/// A sheet's name as a reference prefix: `Sales`, `'Q1 2024'`.
pub fn sheet_ref(name: &str) -> String {
  if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
    name.to_string()
  } else {
    format!("'{}'", name.replace('\'', "''"))
  }
}

/// Reads the workbook of `format` (a ZIP: xlsx, xlsm, xlsb, ods) whose
/// archive was checked against the limits.
pub fn convert_zip(bytes: &[u8], format: Format) -> Result<Converted> {
  let sheets = match format {
    Format::Xlsx | Format::Xlsm => read_xlsx(bytes)?,
    Format::Xlsb => read_xlsb(bytes)?,
    Format::Ods => {
      let boxes = ods_boxes(bytes)?;
      let wb: Ods<_> = Ods::new(Cursor::new(bytes))
        .map_err(|e| anyhow!("the spreadsheet is damaged: {e}"))?;
      read_whole(wb, &boxes, |_, _| Vec::new())?
    }
    _ => bail!("not a workbook"),
  };
  Ok(render(sheets, format))
}

/// Reads an Excel 97-2003 workbook.
pub fn convert_xls(bytes: &[u8]) -> Result<Converted> {
  let boxes = xls_boxes(bytes)?;
  let wb: Xls<_> = Xls::new(Cursor::new(bytes)).map_err(|e| match e {
    calamine::XlsError::Password => anyhow!(
      "the workbook is protected with a password, so chook cannot read it. \
       Open it in Excel, remove the password (or save a copy without one) \
       and read that."
    ),
    e => anyhow!("the workbook is damaged: {e}"),
  })?;
  let sheets = read_whole(wb, &boxes, |wb, name| {
    wb.merge_cells_by_sheet_name(name).unwrap_or_default()
  })?;
  Ok(render(sheets, Format::Xls))
}

fn sheet_kind(typ: SheetType) -> bool {
  !matches!(typ, SheetType::WorkSheet)
}

fn read_xlsx(bytes: &[u8]) -> Result<Vec<SheetData>> {
  let mut wb: Xlsx<_> = Xlsx::new(Cursor::new(bytes))
    .map_err(|e| anyhow!("the workbook is damaged: {e}"))?;
  let meta = wb.sheets_metadata().to_vec();
  let mut out = Vec::new();
  let mut total = 0usize;
  for m in meta {
    let mut s = SheetData {
      name: m.name.clone(),
      hidden: m.visible != SheetVisible::Visible,
      chart: sheet_kind(m.typ),
      ..SheetData::default()
    };
    if s.chart {
      out.push(s);
      continue;
    }
    {
      let mut r = wb
        .worksheet_cells_reader(&m.name)
        .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?;
      loop {
        let Some(c) = r
          .next_cell_with_formula()
          .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?
        else {
          break;
        };
        let value = value_of(&c.value);
        let formula = c.formula.filter(|f| !f.is_empty());
        if value == Value::Empty && formula.is_none() {
          continue;
        }
        if total >= MAX_CELLS {
          s.cut = true;
          break;
        }
        total += 1;
        s.cells.insert(
          c.pos,
          CellData {
            value,
            formula,
            format: None,
          },
        );
      }
    }
    // The number formats of the numbers.
    {
      let mut r = wb
        .worksheet_cells_reader(&m.name)
        .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?;
      let mut ids: Vec<((u32, u32), usize)> = Vec::new();
      while let Ok(Some((c, id))) = r.next_cell_with_style_id() {
        if id != 0
          && let Some(cell) = s.cells.get(&c.get_position())
          && matches!(cell.value, Value::Number(_))
        {
          ids.push((c.get_position(), id));
        }
      }
      let styles = r.styles().to_vec();
      drop(r);
      for (pos, id) in ids {
        let code = styles
          .get(id)
          .and_then(|st| st.number_format.as_ref())
          .map(|f| f.format_code.clone())
          .filter(|f| f != "General");
        if let (Some(code), Some(cell)) = (code, s.cells.get_mut(&pos)) {
          cell.format = Some(code);
        }
      }
    }
    s.merged = wb.merge_cells_by_sheet_name(&m.name).unwrap_or_default();
    out.push(s);
  }
  Ok(out)
}

fn read_xlsb(bytes: &[u8]) -> Result<Vec<SheetData>> {
  let mut wb: Xlsb<_> = Xlsb::new(Cursor::new(bytes))
    .map_err(|e| anyhow!("the workbook is damaged: {e}"))?;
  let meta = wb.sheets_metadata().to_vec();
  let mut out = Vec::new();
  let mut total = 0usize;
  for m in meta {
    let mut s = SheetData {
      name: m.name.clone(),
      hidden: m.visible != SheetVisible::Visible,
      chart: sheet_kind(m.typ),
      ..SheetData::default()
    };
    if s.chart {
      out.push(s);
      continue;
    }
    {
      let mut r = wb
        .worksheet_cells_reader(&m.name)
        .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?;
      while let Some(c) = r
        .next_cell()
        .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?
      {
        let value = value_of(c.get_value());
        if value == Value::Empty {
          continue;
        }
        if total >= MAX_CELLS {
          s.cut = true;
          break;
        }
        total += 1;
        s.cells.insert(
          c.get_position(),
          CellData {
            value,
            formula: None,
            format: None,
          },
        );
      }
    }
    {
      let mut r = wb
        .worksheet_cells_reader(&m.name)
        .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?;
      while let Ok(Some(f)) = r.next_formula() {
        let text = f.get_value().clone();
        if text.is_empty() {
          continue;
        }
        if let Some(cell) = s.cells.get_mut(&f.get_position()) {
          cell.formula = Some(text);
        }
      }
    }
    s.merged = wb.merge_cells_by_sheet_name(&m.name).unwrap_or_default();
    out.push(s);
  }
  Ok(out)
}

/// Reads a workbook that calamine builds sheet by sheet as a whole (xls,
/// ods), after checking each sheet's size in `boxes` (by position).
fn read_whole<RS, R, F>(
  mut wb: R,
  boxes: &[u64],
  merged: F,
) -> Result<Vec<SheetData>>
where
  RS: std::io::Read + std::io::Seek,
  R: Reader<RS>,
  R::Error: std::fmt::Display,
  F: Fn(&R, &str) -> Vec<Dimensions>,
{
  let meta = wb.sheets_metadata().to_vec();
  let largest = boxes.iter().copied().max().unwrap_or(0);
  let mut out = Vec::new();
  let mut total = 0usize;
  for (i, m) in meta.iter().enumerate() {
    let mut s = SheetData {
      name: m.name.clone(),
      hidden: m.visible != SheetVisible::Visible,
      chart: sheet_kind(m.typ),
      ..SheetData::default()
    };
    if s.chart {
      out.push(s);
      continue;
    }
    // Sheets and boxes in the same order; when they do not match up,
    // every sheet counts as large as the largest.
    let size = if boxes.len() == meta.len() {
      boxes[i]
    } else {
      largest
    };
    if size > MAX_BOX {
      s.too_large = Some(size);
      out.push(s);
      continue;
    }
    let range = wb
      .worksheet_range(&m.name)
      .map_err(|e| anyhow!("sheet \"{}\": {e}", m.name))?;
    let (r0, c0) = range.start().unwrap_or((0, 0));
    for (r, c, v) in range.used_cells() {
      let value = value_of_data(v);
      if value == Value::Empty {
        continue;
      }
      if total >= MAX_CELLS {
        s.cut = true;
        break;
      }
      total += 1;
      s.cells.insert(
        (r0 + r as u32, c0 + c as u32),
        CellData {
          value,
          formula: None,
          format: None,
        },
      );
    }
    drop(range);
    if let Ok(formulas) = wb.worksheet_formula(&m.name) {
      let (r0, c0) = formulas.start().unwrap_or((0, 0));
      for (r, c, f) in formulas.used_cells() {
        let f = clean_formula(f);
        if f.is_empty() {
          continue;
        }
        let pos = (r0 + r as u32, c0 + c as u32);
        if let Some(cell) = s.cells.get_mut(&pos) {
          cell.formula = Some(f);
        } else if total < MAX_CELLS {
          total += 1;
          s.cells.insert(
            pos,
            CellData {
              value: Value::Empty,
              formula: Some(f),
              format: None,
            },
          );
        }
      }
    }
    s.merged = merged(&wb, &m.name);
    out.push(s);
  }
  Ok(out)
}

/// A formula without the `=` and, for OpenDocument, its own notation:
/// `of:=SUM([.B2:.B9])` → `SUM(B2:B9)`.
fn clean_formula(f: &str) -> String {
  let f = f.trim();
  let f = f.strip_prefix("of:").unwrap_or(f);
  let f = f.strip_prefix('=').unwrap_or(f);
  if f.contains("[.") || f.contains("[$") {
    f.replace("[.", "")
      .replace(":.", ":")
      .replace(['[', ']'], "")
  } else {
    f.to_string()
  }
}

/// The sizes (rows × columns of the area with values) of the sheets of
/// an OpenDocument spreadsheet, from its content.xml, in order: what
/// calamine would build. Repeated rows and cells count as often as they
/// are repeated.
pub fn ods_boxes(bytes: &[u8]) -> Result<Vec<u64>> {
  use quick_xml::events::{BytesStart, Event};
  let mut pkg = super::package::Package::open(bytes, super::package::LIMITS)?;
  let Some(xml) = pkg.text("content.xml")? else {
    bail!("the spreadsheet (content.xml) is missing");
  };
  let mut reader = quick_xml::Reader::from_str(&xml);
  let num = |e: &BytesStart, name: &str| -> u64 {
    e.attributes()
      .with_checks(false)
      .flatten()
      .find(|a| a.key.local_name().as_ref() == name)
      .and_then(|a| a.value.trim().parse::<u64>().ok())
      .unwrap_or(1)
      .max(1)
  };
  let has = |e: &BytesStart, name: &str| -> bool {
    e.attributes()
      .with_checks(false)
      .flatten()
      .any(|a| a.key.local_name().as_ref() == name)
  };
  let mut out = Vec::new();
  // Within a table: the row it is at, the repeat of the row open now,
  // the column, and the far corner of the values.
  let mut depth = 0usize;
  let (mut row, mut rep, mut col, mut max_r, mut max_c) =
    (0u64, 1u64, 0u64, 0u64, 0u64);
  loop {
    let event = reader
      .read_event()
      .map_err(|e| anyhow!("the spreadsheet is damaged: {e}"))?;
    let (e, empty) = match &event {
      Event::Start(e) => (Some(e), false),
      Event::Empty(e) => (Some(e), true),
      Event::End(e) => {
        match e.local_name().as_ref() {
          "table-row" if depth == 1 => {
            row = row.saturating_add(rep);
          }
          "table" => {
            if depth == 1 {
              out.push(max_r.saturating_mul(max_c));
            }
            depth = depth.saturating_sub(1);
          }
          _ => {}
        }
        (None, false)
      }
      Event::Eof => break,
      _ => (None, false),
    };
    let Some(e) = e else { continue };
    match e.local_name().as_ref() {
      "table" => {
        if empty {
          if depth == 0 {
            out.push(0);
          }
        } else {
          depth += 1;
          if depth == 1 {
            (row, rep, col, max_r, max_c) = (0, 1, 0, 0, 0);
          }
        }
      }
      "table-row" if depth == 1 => {
        rep = num(e, "number-rows-repeated");
        col = 0;
        if empty {
          row = row.saturating_add(rep);
        }
      }
      "table-cell" | "covered-table-cell" if depth == 1 => {
        let crep = num(e, "number-columns-repeated");
        if !empty || has(e, "value-type") || has(e, "formula") {
          max_r = max_r.max(row.saturating_add(rep));
          max_c = max_c.max(col.saturating_add(crep));
        }
        col = col.saturating_add(crep);
      }
      _ => {}
    }
  }
  Ok(out)
}

/// The sizes of the sheets of an Excel 97-2003 workbook, from its cell
/// records, in order. A workbook encrypted with a password is refused
/// here.
pub fn xls_boxes(bytes: &[u8]) -> Result<Vec<u64>> {
  let limit = 256 * 1024 * 1024;
  let data = super::package::stream(bytes, "Workbook", limit)
    .or_else(|_| super::package::stream(bytes, "Book", limit))?;
  let mut out = Vec::new();
  // BOF kinds open now; the corners of the worksheet's cells.
  let mut open: Vec<u16> = Vec::new();
  let mut corner: Option<(u32, u32, u32, u32)> = None;
  let mut pos = 0usize;
  let u16_at = |d: &[u8], i: usize| -> Option<u16> {
    Some(u16::from_le_bytes([*d.get(i)?, *d.get(i + 1)?]))
  };
  while pos + 4 <= data.len() {
    let typ = u16::from_le_bytes([data[pos], data[pos + 1]]);
    let len = u16::from_le_bytes([data[pos + 2], data[pos + 3]]) as usize;
    let rec = &data[pos + 4..(pos + 4 + len).min(data.len())];
    pos += 4 + len;
    match typ {
      // BOF: what starts (0x0010 a worksheet).
      0x0809 | 0x0409 | 0x0209 | 0x0009 => {
        open.push(u16_at(rec, 2).unwrap_or(0));
        if open.last() == Some(&0x0010) && open.len() == 1 {
          corner = None;
        }
      }
      // EOF.
      0x000A => {
        if open.pop() == Some(0x0010) && open.is_empty() {
          out.push(match corner {
            Some((r0, r1, c0, c1)) => {
              (r1 - r0 + 1) as u64 * (c1 - c0 + 1) as u64
            }
            None => 0,
          });
        }
      }
      // FILEPASS: the rest is encrypted.
      0x002F => bail!(
        "the workbook is protected with a password, so chook cannot read \
         it. Open it in Excel, remove the password (or save a copy without \
         one) and read that."
      ),
      // NUMBER, LABEL, LABELSST, RK, BOOLERR, FORMULA, RSTRING; MULRK.
      0x0203 | 0x0204 | 0x00FD | 0x027E | 0x0205 | 0x0006 | 0x00D6 | 0x00BD
        if open.last() == Some(&0x0010) =>
      {
        let (Some(r), Some(c)) = (u16_at(rec, 0), u16_at(rec, 2)) else {
          continue;
        };
        let last = if typ == 0x00BD {
          u16_at(rec, rec.len().saturating_sub(2)).unwrap_or(c)
        } else {
          c
        };
        let (r, c, last) = (r as u32, c as u32, (last as u32).max(c as u32));
        corner = Some(match corner {
          None => (r, r, c, last),
          Some((r0, r1, c0, c1)) => {
            (r0.min(r), r1.max(r), c0.min(c), c1.max(last))
          }
        });
      }
      _ => {}
    }
  }
  Ok(out)
}

/// The Markdown of the sheets; see the module docs.
fn render(sheets: Vec<SheetData>, format: Format) -> Converted {
  let mut parts = Vec::new();
  let mut infos = Vec::new();
  for s in &sheets {
    let (text, info) = render_sheet(s);
    parts.push(text);
    infos.push(info);
  }
  let mut notes = Vec::new();
  let hidden: Vec<String> = infos
    .iter()
    .filter(|i| i.hidden)
    .map(|i| format!("\"{}\"", i.name))
    .collect();
  if !hidden.is_empty() {
    notes.push(format!(
      "Hidden sheets ({}) are included, marked (hidden).",
      hidden.join(", ")
    ));
  }
  if infos.iter().any(|i| i.cut) || sheets.iter().any(|s| s.too_large.is_some())
  {
    notes.push(format!(
      "It is too large to read whole: chook reads at most {} cells, and \
       the sheets marked (cut) or (too large) are not all here.",
      group(&MAX_CELLS.to_string())
    ));
  }
  if infos.iter().any(|i| i.formulas > 0) {
    notes.push(
      "Formulas are shown with the value they had when the file was last \
       saved (=SUM(B2:B9) → 3400)."
        .into(),
    );
  }
  let summary: Vec<String> =
    infos.iter().map(|i| format!("- {}", i.line())).collect();
  let mut text = format!("Sheets ({}):\n{}", infos.len(), summary.join("\n"));
  for p in parts {
    text.push_str("\n\n");
    text.push_str(&p);
  }
  Converted {
    format,
    text,
    notes,
    sheets: infos,
    slides: 0,
  }
}

/// A short label for a heading: at most 30 characters, on one line.
fn short(s: &str) -> String {
  let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
  if one.chars().count() > 30 {
    let mut t: String = one.chars().take(29).collect();
    t.push('…');
    t
  } else {
    one
  }
}

fn render_sheet(s: &SheetData) -> (String, SheetInfo) {
  let mut info = SheetInfo {
    name: s.name.clone(),
    hidden: s.hidden,
    chart: s.chart,
    cut: s.cut || s.too_large.is_some(),
    ..SheetInfo::default()
  };
  let hidden = if s.hidden { ", hidden" } else { "" };
  let title = format!("## Sheet \"{}\"", s.name);
  if s.chart {
    return (format!("{title} (a chart{hidden})"), info);
  }
  if let Some(size) = s.too_large {
    return (
      format!(
        "{title} (too large to read{hidden}: about {} cells)",
        group(&size.to_string())
      ),
      info,
    );
  }
  if s.cells.is_empty() {
    return (format!("{title} (empty{hidden})"), info);
  }
  let rows: BTreeSet<u32> = s.cells.keys().map(|(r, _)| *r).collect();
  let all_cols: BTreeSet<u32> = s.cells.keys().map(|(_, c)| *c).collect();
  let cols: Vec<u32> = all_cols.iter().copied().take(MAX_COLUMNS).collect();
  let cols_cut = all_cols.len() > cols.len();
  let (r_min, r_max) =
    (*rows.first().unwrap_or(&0), *rows.last().unwrap_or(&0));
  let (c_min, c_max) =
    (*cols.first().unwrap_or(&0), *cols.last().unwrap_or(&0));
  let range = format!(
    "{}{}:{}{}",
    column_name(c_min),
    r_min + 1,
    column_name(c_max),
    r_max + 1
  );
  info.range = Some(range.clone());
  info.rows = rows.len() as u32;
  info.cols = all_cols.len() as u32;
  info.formulas =
    s.cells.values().filter(|c| c.formula.is_some()).count() as u32;

  // Merged cells: their top-left cell says so.
  let mut merged: HashMap<(u32, u32), String> = HashMap::new();
  for m in &s.merged {
    let label = format!(
      "{}{}:{}{}",
      column_name(m.start.1),
      m.start.0 + 1,
      column_name(m.end.1),
      m.end.0 + 1
    );
    merged.insert(m.start, label);
  }

  // The header row: the first row, all short distinct labels, above
  // more rows.
  let first: Vec<(&u32, &CellData)> = s
    .cells
    .range((r_min, 0)..(r_min + 1, 0))
    .map(|((_, c), d)| (c, d))
    .collect();
  let header = rows.len() > 1 && !first.is_empty() && {
    let mut seen = BTreeSet::new();
    first.iter().all(|(_, d)| {
      d.formula.is_none()
        && matches!(&d.value, Value::Text(t)
          if !t.trim().is_empty() && t.chars().count() <= 60
            && seen.insert(t.trim().to_lowercase()))
    })
  };
  let mut labels: HashMap<u32, String> = HashMap::new();
  if header {
    for (c, d) in &first {
      if let Value::Text(t) = &d.value {
        labels.insert(**c, t.trim().to_string());
      }
    }
    info.header = Some(r_min + 1);
    info.labels = cols.iter().filter_map(|c| labels.get(c).cloned()).collect();
  }
  let head_line = {
    let mut l = String::from("| Row |");
    for c in &cols {
      let name = column_name(*c);
      match labels.get(c) {
        Some(lab) => l.push_str(&format!(" {name}: {} |", super::cell(lab))),
        None => l.push_str(&format!(" {name} |")),
      }
    }
    l.push('\n');
    l.push('|');
    l.push_str(&"---|".repeat(cols.len() + 1));
    l
  };

  let mut out = title;
  let mut about = vec![range.clone()];
  if header {
    let ls: Vec<String> =
      info.labels.iter().take(8).map(|l| short(l)).collect();
    let more = if info.labels.len() > 8 { ", …" } else { "" };
    about.push(format!("header row {}: {}{more}", r_min + 1, ls.join(", ")));
  }
  out.push_str(&format!(" ({}{hidden})", about.join("; ")));
  let mut details = Vec::new();
  details.push(format!(
    "{} × {} with values",
    super::count(rows.len(), "row", "rows"),
    super::count(all_cols.len(), "column", "columns")
  ));
  if info.formulas > 0 {
    details.push(super::count(info.formulas as usize, "formula", "formulas"));
  }
  if !merged.is_empty() {
    let mut ms: Vec<&String> = merged.values().collect();
    ms.sort();
    let shown: Vec<&str> = ms.iter().take(20).map(|s| s.as_str()).collect();
    let more = if ms.len() > 20 { ", …" } else { "" };
    details.push(format!("merged cells: {}{more}", shown.join(", ")));
  }
  if s.cut {
    details.push(format!(
      "cut: only the first {} cells of the workbook are read",
      group(&MAX_CELLS.to_string())
    ));
  }
  if cols_cut {
    details.push(format!(
      "only the first {MAX_COLUMNS} of its {} columns are shown",
      all_cols.len()
    ));
  }
  out.push_str(&format!("\n\n{}.", details.join("; ")));

  // The rows, in blocks.
  let line_of = |r: u32| -> String {
    let mut l = format!("| {} |", r + 1);
    for c in &cols {
      let mut v = s
        .cells
        .get(&(r, *c))
        .map(CellData::shown)
        .unwrap_or_default();
      if let Some(m) = merged.get(&(r, *c)) {
        v.push_str(&format!(" (merged {m})"));
      }
      l.push(' ');
      l.push_str(&super::cell(&v));
      l.push_str(" |");
    }
    l
  };
  let body: Vec<u32> = rows
    .iter()
    .copied()
    .filter(|r| !(header && *r == r_min))
    .collect();
  let sref = sheet_ref(&s.name);
  let (lc, rc) = (column_name(c_min), column_name(c_max));
  let mut i = 0;
  let mut first_block = true;
  while i < body.len() || (first_block && body.is_empty()) {
    let mut lines = Vec::new();
    let mut bytes = 0;
    let start = i;
    while i < body.len() && (lines.is_empty() || bytes < BLOCK_BYTES) {
      let l = line_of(body[i]);
      bytes += l.len() + 1;
      lines.push(l);
      i += 1;
    }
    let from = if first_block && header {
      r_min
    } else {
      body.get(start).copied().unwrap_or(r_min)
    };
    let to = if i > start { body[i - 1] } else { r_min };
    out.push_str(&format!(
      "\n\n### {sref}!{lc}{}:{rc}{}\n\n{head_line}",
      from + 1,
      to + 1
    ));
    for l in lines {
      out.push('\n');
      out.push_str(&l);
    }
    first_block = false;
    if body.is_empty() {
      break;
    }
  }
  (out, info)
}

/// The rows and columns a range asks for: rows from 1, columns from 0;
/// none is open.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Bounds {
  pub rows: (Option<u32>, Option<u32>),
  pub cols: (Option<u32>, Option<u32>),
}

impl Bounds {
  fn has_row(&self, r: u32) -> bool {
    self.rows.0.is_none_or(|a| r >= a) && self.rows.1.is_none_or(|b| r <= b)
  }

  fn has_col(&self, c: u32) -> bool {
    self.cols.0.is_none_or(|a| c >= a) && self.cols.1.is_none_or(|b| c <= b)
  }
}

/// `B12` → (Some(col), Some(row)); `B` → (Some(col), None); `12` →
/// (None, Some(row)).
fn cell_ref(s: &str) -> Option<(Option<u32>, Option<u32>)> {
  let s = s.trim().replace('$', "");
  let letters: String =
    s.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
  let digits = &s[letters.len()..];
  if letters.is_empty() && digits.is_empty() {
    return None;
  }
  if !digits.chars().all(|c| c.is_ascii_digit()) {
    return None;
  }
  let col = if letters.is_empty() {
    None
  } else {
    Some(column_index(&letters)?)
  };
  let row = if digits.is_empty() {
    None
  } else {
    Some(digits.parse::<u32>().ok().filter(|r| *r >= 1)?)
  };
  Some((col, row))
}

/// Parses a range: `Sales!A1:F200`, `'Q1 2024'!B2:C9`, `A1:F200`, `B7`,
/// `A:C`, `5:10`; the sheet it names, if any.
pub fn parse_range(spec: &str) -> Result<(Option<String>, Bounds)> {
  let spec = spec.trim();
  let (sheet, cells) = match spec.rsplit_once('!') {
    Some((s, c)) => {
      let s = s.trim();
      let s = s
        .strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .map(|x| x.replace("''", "'"))
        .unwrap_or_else(|| s.to_string());
      (Some(s), c)
    }
    None => (None, spec),
  };
  let bad = || {
    anyhow!(
      "`{spec}` is not a cell range; write it like Sales!A1:F200, A1:F200, \
       B7, A:C or 5:10"
    )
  };
  if cells.trim().is_empty() {
    return Ok((sheet, Bounds::default()));
  }
  let (a, b) = match cells.split_once(':') {
    Some((a, b)) => {
      (cell_ref(a).ok_or_else(bad)?, cell_ref(b).ok_or_else(bad)?)
    }
    None => {
      let a = cell_ref(cells).ok_or_else(bad)?;
      (a, a)
    }
  };
  let order = |x: Option<u32>, y: Option<u32>| match (x, y) {
    (Some(x), Some(y)) if x > y => (Some(y), Some(x)),
    other => other,
  };
  Ok((
    sheet,
    Bounds {
      rows: order(a.1, b.1),
      cols: order(a.0, b.0),
    },
  ))
}

/// The name in a `## Sheet "Name" (...)` heading.
fn sheet_heading(line: &str) -> Option<String> {
  let rest = line.strip_prefix("## Sheet \"")?;
  if let Some(i) = rest.find("\" (") {
    return Some(rest[..i].to_string());
  }
  rest.strip_suffix('"').map(str::to_string)
}

/// The cells of a Markdown table line, unescaped.
fn split_row(line: &str) -> Vec<String> {
  let inner = line.trim().trim_start_matches('|');
  let inner = inner.strip_suffix('|').unwrap_or(inner);
  let mut out = Vec::new();
  let mut cur = String::new();
  let mut chars = inner.chars().peekable();
  while let Some(c) = chars.next() {
    match c {
      '\\' if chars.peek() == Some(&'|') => {
        cur.push('|');
        chars.next();
      }
      '|' => out.push(std::mem::take(&mut cur).trim().to_string()),
      c => cur.push(c),
    }
  }
  out.push(cur.trim().to_string());
  out
}

/// The sheets of a converted workbook's text, in order.
pub fn sheet_names(text: &str) -> Vec<String> {
  text.lines().filter_map(sheet_heading).collect()
}

/// Reads a range of a sheet back from a converted workbook's text (the
/// whole text, or its passages in order): `sheet` names the sheet (or
/// `range` does: `Sales!A1:F200`; a workbook of one sheet needs neither),
/// `range` the cells (none: the whole sheet). At most `budget` bytes of
/// table; the rest is left for a next read, which the text names.
pub fn read_range(
  text: &str,
  sheet: Option<&str>,
  range: Option<&str>,
  budget: usize,
) -> Result<String> {
  let (named, bounds) = match range {
    Some(r) if !r.trim().is_empty() => parse_range(r)?,
    _ => (None, Bounds::default()),
  };
  let names = sheet_names(text);
  if names.is_empty() {
    bail!("this is not a spreadsheet: it has no sheets to read a range of");
  }
  let want = named.or(sheet.map(|s| s.trim().to_string()));
  let name = match want {
    Some(w) => {
      let w = w.trim_matches('"').to_string();
      let lower = w.to_lowercase();
      names
        .iter()
        .find(|n| **n == w)
        .or_else(|| names.iter().find(|n| n.to_lowercase() == lower))
        .cloned()
        .ok_or_else(|| {
          anyhow!(
            "there is no sheet \"{w}\"; the sheets are: {}",
            names
              .iter()
              .map(|n| format!("\"{n}\""))
              .collect::<Vec<_>>()
              .join(", ")
          )
        })?
    }
    None if names.len() == 1 => names[0].clone(),
    None => bail!(
      "name the sheet (sheet, or a range like {}!A1:F50); the sheets are: \
       {}",
      sheet_ref(&names[0]),
      names
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join(", ")
    ),
  };
  // Scan the text: the column labels of the table on show, the rows of
  // the sheet asked for.
  let mut current: Option<String> = None;
  let mut cols: Vec<u32> = Vec::new();
  let mut labels: BTreeMap<u32, String> = BTreeMap::new();
  let mut header_row: Option<u32> = None;
  let mut rows: BTreeMap<u32, BTreeMap<u32, String>> = BTreeMap::new();
  for line in text.lines() {
    if let Some(n) = sheet_heading(line) {
      if n == name {
        header_row = line
          .split("header row ")
          .nth(1)
          .and_then(|r| r.split(':').next())
          .and_then(|r| r.trim().parse().ok());
      }
      current = Some(n);
      cols.clear();
      continue;
    }
    if line.starts_with("## ") {
      current = None;
      continue;
    }
    if current.as_deref() != Some(name.as_str()) || !line.starts_with('|') {
      continue;
    }
    let cells = split_row(line);
    let Some(first) = cells.first() else { continue };
    if first == "Row" {
      cols.clear();
      for c in &cells[1..] {
        let (letters, label) = match c.split_once(": ") {
          Some((l, rest)) => (l, Some(rest)),
          None => (c.as_str(), None),
        };
        let Some(i) = column_index(letters) else {
          cols.clear();
          break;
        };
        cols.push(i);
        if let Some(l) = label {
          labels.insert(i, l.to_string());
        }
      }
      continue;
    }
    let Ok(r) = first.parse::<u32>() else {
      continue;
    };
    if !bounds.has_row(r) || cols.is_empty() {
      continue;
    }
    let entry = rows.entry(r).or_default();
    for (c, v) in cols.iter().zip(&cells[1..]) {
      if bounds.has_col(*c) {
        entry.insert(*c, v.clone());
      }
    }
  }
  let shown_cols: BTreeSet<u32> =
    rows.values().flat_map(|r| r.keys().copied()).collect();
  let sref = sheet_ref(&name);
  let asked = match range {
    Some(r) if !r.trim().is_empty() => {
      let r = r.trim();
      let cells = r.rsplit_once('!').map_or(r, |(_, c)| c);
      format!("{sref}!{cells}")
    }
    _ => format!("sheet \"{name}\""),
  };
  if rows.is_empty() || shown_cols.is_empty() {
    return Ok(format!(
      "{asked}: no values there (empty cells, or outside the sheet's used \
       range)."
    ));
  }
  let cols: Vec<u32> = shown_cols.into_iter().collect();
  let mut table = String::from("| Row |");
  for c in &cols {
    match labels.get(c) {
      Some(l) => table.push_str(&format!(" {}: {} |", column_name(*c), l)),
      None => table.push_str(&format!(" {} |", column_name(*c))),
    }
  }
  table.push_str("\n|");
  table.push_str(&"---|".repeat(cols.len() + 1));
  let mut first_row = None;
  let mut last_row = None;
  let mut next = None;
  for (r, vals) in &rows {
    let mut l = format!("\n| {r} |");
    for c in &cols {
      // Values come escaped again.
      let v = vals
        .get(c)
        .map(|v| v.replace('|', "\\|"))
        .unwrap_or_default();
      l.push_str(&format!(" {v} |"));
    }
    if table.len() + l.len() > budget && first_row.is_some() {
      next = Some(*r);
      break;
    }
    table.push_str(&l);
    first_row.get_or_insert(*r);
    last_row = Some(*r);
  }
  let (a, b) = (first_row.unwrap_or(0), last_row.unwrap_or(0));
  let (lc, rc) = (
    column_name(*cols.first().unwrap_or(&0)),
    column_name(*cols.last().unwrap_or(&0)),
  );
  let mut out =
    format!("{asked}: rows {a}-{b}, columns {lc}-{rc} (values as last saved");
  match header_row {
    Some(h) => out.push_str(&format!("; the header row is {h}):\n")),
    None => out.push_str("):\n"),
  }
  out.push_str(&table);
  if let Some(n) = next {
    let end = bounds
      .rows
      .1
      .or(rows.keys().next_back().copied())
      .unwrap_or(n);
    let (c0, c1) = match bounds.cols {
      (Some(x), Some(y)) => (column_name(x), column_name(y)),
      _ => (lc.clone(), rc.clone()),
    };
    out.push_str(&format!(
      "\n(cut here to keep it short; continue with range \
       {sref}!{c0}{n}:{c1}{end})"
    ));
  }
  Ok(out)
}
