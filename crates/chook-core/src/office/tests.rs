use super::fixtures;
use super::package::Limits;
use super::*;

fn conv(name: &str, bytes: &[u8]) -> Converted {
  convert(name, bytes).unwrap_or_else(|e| panic!("{name}: {e:#}"))
}

#[test]
fn detects_office_files_by_their_content() {
  assert_eq!(detect("a.docx", &fixtures::docx()), Some(Format::Docx));
  // The content decides; the name only tells .docm from .docx.
  assert_eq!(detect("renamed.bin", &fixtures::docx()), Some(Format::Docx));
  assert_eq!(detect("macro.docm", &fixtures::docx()), Some(Format::Docm));
  assert_eq!(detect("a.xlsx", &fixtures::xlsx()), Some(Format::Xlsx));
  assert_eq!(detect("a.pptx", &fixtures::pptx()), Some(Format::Pptx));
  assert_eq!(detect("a.odt", &fixtures::odt()), Some(Format::Odt));
  assert_eq!(detect("a.ods", &fixtures::ods()), Some(Format::Ods));
  assert_eq!(detect("a.odp", &fixtures::odp()), Some(Format::Odp));
  assert_eq!(
    detect("a.xls", &fixtures::xls(&[(0, 0, 1.0)])),
    Some(Format::Xls)
  );
  // Other ZIPs and text are not Office files.
  let other = fixtures::zip_of(&[("readme.txt", "hello")]);
  assert_eq!(detect("a.zip", &other), None);
  assert_eq!(detect("a.docx", b"plain text"), None);
}

#[test]
fn word_headings_lists_tables_notes_comments_and_links() {
  let c = conv("report.docx", &fixtures::docx());
  let t = &c.text;
  assert_eq!(c.format, Format::Docx);
  // Headings: the Title style, a Heading 1 by outline level, a heading
  // 2 by its style's name (its id is not English).
  assert!(t.contains("# Quarterly Report\n"), "{t}");
  assert!(t.contains("\n# Introduction\n"), "{t}");
  assert!(t.contains("\n## Details\n"), "{t}");
  // Lists: bullets nested by level, numbers counted.
  assert!(
    t.contains("- Apples\n  - Green apples\n- Pears\n\n1."),
    "{t}"
  );
  assert!(t.contains("1. Plan the launch\n2. Ship it"), "{t}");
  // The table, a pipe in a cell escaped, a spanned cell filled.
  assert!(
    t.contains("| Region | Units | Share |\n|---|---|---|"),
    "{t}"
  );
  assert!(t.contains("| North | 2,500 | 60% \\| most |"), "{t}");
  assert!(t.contains("| Total (all regions) |  | 100% |"), "{t}");
  // A footnote, at the end.
  assert!(t.contains("Sales grew in every region.[^1]"), "{t}");
  assert!(t.contains("[^1]: Source: a made-up survey."), "{t}");
  // A link with its address.
  assert!(
    t.contains("[the specification](https://example.com/spec)"),
    "{t}"
  );
  // A comment: marked, and listed with who, when and on what.
  assert!(t.contains("The total is 4,200 units [comment 1]"), "{t}");
  assert!(
    t.contains(
      "- [comment 1] Alice (2024-05-02): Please check this number. \
       (on \"4,200 units\")"
    ),
    "{t}"
  );
  // A tab is a space.
  assert!(t.contains("Name: Example"), "{t}");
  // Header and footer once, at the top.
  assert!(t.starts_with("Header: Example Company - Internal\n"), "{t}");
  assert!(t.contains("Footer: Draft for review\n"), "{t}");
  assert_eq!(t.matches("Draft for review").count(), 1);
}

#[test]
fn word_tracked_changes_are_shown_accepted_and_mentioned() {
  let c = conv("report.docx", &fixtures::docx());
  assert!(
    c.text.contains("The budget was approved in May."),
    "{}",
    c.text
  );
  // The text reads accepted; what changed is listed at the end.
  let (body, tail) = c
    .text
    .split_once("\nTracked changes (shown accepted")
    .unwrap();
  assert!(!body.contains("rejected"), "{}", c.text);
  assert!(tail.contains("- Bob inserted \"approved\""), "{tail}");
  assert!(tail.contains("- Bob deleted \"rejected\""), "{tail}");
  let banner = c.banner("report.docx");
  assert!(
    banner.contains("tracked changes (1 insertion, 1 deletion)"),
    "{banner}"
  );
  assert!(banner.contains("as last saved"), "{banner}");
  assert!(banner.contains("in Word"), "{banner}");
}

#[test]
fn a_document_without_changes_says_nothing_about_them() {
  let body = "<w:p><w:r><w:t>Plain text.</w:t></w:r></w:p>";
  let c = conv("plain.docx", &fixtures::docx_with_body(body));
  assert_eq!(c.text.lines().last(), Some("Plain text."));
  assert!(!c.banner("plain.docx").contains("tracked"));
}

#[test]
fn spreadsheet_cells_references_formulas_dates_formats_merges() {
  let c = conv("sales.xlsx", &fixtures::xlsx());
  let t = &c.text;
  assert_eq!(c.format, Format::Xlsx);
  // The used range and the header row, in the heading.
  assert!(
    t.contains(
      "## Sheet \"Sales\" (A1:D7; header row 1: Region, Q1, Q2, Total)"
    ),
    "{t}"
  );
  // The block with its range, the columns by letter and label.
  assert!(t.contains("### Sales!A1:D7"), "{t}");
  assert!(
    t.contains("| Row | A: Region | B: Q1 | C: Q2 | D: Total |"),
    "{t}"
  );
  // Formulas with their saved values; numbers without float noise.
  assert!(
    t.contains("| 2 | North | 100 | 200.5 | =SUM(B2:C2) → 300.5 |"),
    "{t}"
  );
  // A date, a percentage, thousands with decimals, float noise gone.
  assert!(
    t.contains("| 4 | Start date | 2024-03-15 | 12.5% |  |"),
    "{t}"
  );
  assert!(
    t.contains("| 5 | Turnover | 1,234,567.50 | 0.3 |  |"),
    "{t}"
  );
  // A merged cell says so; the row between stays out.
  assert!(t.contains("| 7 | Merged note (merged A7:C7) |"), "{t}");
  assert!(!t.contains("| 6 |"), "{t}");
  assert!(t.contains("merged cells: A7:C7"), "{t}");
  // The hidden sheet is there, marked.
  assert!(t.contains("## Sheet \"Archive\" (A1:A1, hidden)"), "{t}");
  assert!(t.contains("old figures"), "{t}");
  let banner = c.banner("sales.xlsx");
  assert!(banner.contains("Hidden sheets (\"Archive\")"), "{banner}");
  assert!(banner.contains("in Excel"), "{banner}");
  // The outline of sheets.
  assert_eq!(c.sheets.len(), 2);
  assert_eq!(c.sheets[0].header, Some(1));
  assert_eq!(c.sheets[0].formulas, 2);
  assert_eq!(c.sheets[0].range.as_deref(), Some("A1:D7"));
}

#[test]
fn a_range_is_read_back_from_the_text() {
  let c = conv("sales.xlsx", &fixtures::xlsx());
  let r =
    sheet::read_range(&c.text, None, Some("Sales!B2:D3"), 10_000).unwrap();
  assert!(r.starts_with("Sales!B2:D3: rows 2-3, columns B-D"), "{r}");
  assert!(r.contains("| Row | B: Q1 | C: Q2 | D: Total |"), "{r}");
  assert!(r.contains("| 3 | 50 | 25 | =SUM(B3:C3) → 75 |"), "{r}");
  assert!(!r.contains("North"), "{r}");
  // By sheet and range apart, any case.
  let r =
    sheet::read_range(&c.text, Some("sales"), Some("A4"), 10_000).unwrap();
  assert!(r.contains("| 4 | Start date |"), "{r}");
  // Several sheets: the sheet must be named.
  let e = sheet::read_range(&c.text, None, Some("A1:B2"), 10_000)
    .unwrap_err()
    .to_string();
  assert!(e.contains("name the sheet"), "{e}");
  let e = sheet::read_range(&c.text, Some("Nope"), None, 10_000)
    .unwrap_err()
    .to_string();
  assert!(e.contains("\"Sales\", \"Archive\""), "{e}");
}

#[test]
fn a_large_sheet_is_cut_into_blocks_and_read_in_parts() {
  let c = conv("orders.xlsx", &fixtures::xlsx_large(400));
  let blocks = c.text.matches("\n### Sales!").count();
  assert!(blocks >= 4, "{blocks} blocks");
  // Every block repeats the column labels.
  assert_eq!(c.text.matches("| Row | A: Region |").count(), blocks);
  let r =
    sheet::read_range(&c.text, Some("Sales"), Some("A250:C400"), 2000).unwrap();
  assert!(r.contains("| 250 | North | 2500 | =B250*2 → 5000 |"), "{r}");
  assert!(r.contains("continue with range Sales!A"), "{r}");
  assert!(!r.contains("| 400 |"), "{r}");
}

#[test]
fn opendocument_spreadsheet_formula_and_date() {
  let c = conv("stock.ods", &fixtures::ods());
  let t = &c.text;
  assert!(t.contains("## Sheet \"Stock\" (A1:C3; header row 1"), "{t}");
  assert!(t.contains("| 2 | Pens | 2.5 | 2024-07-01 |"), "{t}");
  assert!(t.contains("=SUM(B2:B2) → 2.5"), "{t}");
}

#[test]
fn old_excel_workbook() {
  let c = conv("old.xls", &fixtures::xls(&[(0, 0, 42.0), (1, 1, 2.5)]));
  assert_eq!(c.format, Format::Xls);
  assert!(c.text.contains("## Sheet \"Data\" (A1:B2"), "{}", c.text);
  assert!(c.text.contains("| 1 | 42 |  |"), "{}", c.text);
  assert!(c.text.contains("| 2 |  | 2.5 |"), "{}", c.text);
}

#[test]
fn slides_titles_bullets_tables_notes_hidden() {
  let c = conv("deck.pptx", &fixtures::pptx());
  let t = &c.text;
  assert_eq!(c.slides, 2);
  assert!(t.starts_with("## Slide 1: Roadmap 2025\n"), "{t}");
  assert!(t.contains("- Launch the beta\n  - Collect feedback"), "{t}");
  assert!(t.contains("| Milestone | Date |\n|---|---|\n| Beta | March |"));
  assert!(
    t.contains("Speaker notes:\n\n> Mention the budget first."),
    "{t}"
  );
  // The slide number placeholder is not text of the slide.
  assert!(!t.contains("\n1\n"), "{t}");
  assert!(t.contains("## Slide 2: Backup numbers (hidden)"), "{t}");
  assert!(t.contains("Only if asked"), "{t}");
  assert!(c.banner("deck.pptx").contains("1 slide is hidden"));
}

#[test]
fn opendocument_text_and_presentation() {
  let c = conv("plan.odt", &fixtures::odt());
  let t = &c.text;
  assert!(t.contains("# Project plan"), "{t}");
  assert!(t.contains("The team meets weekly.[^1]"), "{t}");
  assert!(t.contains("[^1]: Usually on Mondays."), "{t}");
  assert!(t.contains("[guide](https://example.org/guide)"), "{t}");
  assert!(t.contains("1. Draft\n2. Review"), "{t}");
  assert!(t.contains("| Task | Owner |\n|---|---|\n| Budget | Dana |"));
  assert!(t.contains("[comment 1]"), "{t}");
  assert!(
    t.contains(
      "- [comment 1] Carol (2024-06-01): Is this final? (on \"The \
       deadline is June.\")"
    ),
    "{t}"
  );
  // Deleted text only in the list at the end.
  let (body, tail) = t.split_once("\nTracked changes (shown accepted").unwrap();
  assert!(!body.contains("removed words"), "{t}");
  assert!(tail.contains("deleted \"removed words\""), "{tail}");
  assert!(t.starts_with("Header: Example Org plan"), "{t}");
  assert!(c.banner("plan.odt").contains("1 deletion"));

  let c = conv("talk.odp", &fixtures::odp());
  assert!(c.text.starts_with("## Slide 1: Kick-off"), "{}", c.text);
  assert!(c.text.contains("- Goals for the year"), "{}", c.text);
  assert!(c.text.contains("> Thank the hosts."), "{}", c.text);
}

#[test]
fn password_protected_files_say_so() {
  let enc = fixtures::cfb_of(&[
    ("EncryptionInfo", vec![4, 0, 4, 0]),
    ("EncryptedPackage", vec![0; 64]),
  ]);
  assert_eq!(detect("secret.xlsx", &enc), Some(Format::Xlsx));
  let e = convert("secret.xlsx", &enc).unwrap_err().to_string();
  assert!(e.contains("protected with a password"), "{e}");
  assert!(e.contains("Excel"), "{e}");
  // ZIP entries marked encrypted (ZipCrypto): the flag in the local and
  // central headers.
  let mut zipped = fixtures::zip_of(&[("word/document.xml", "<w:document/>")]);
  for (sig, at) in [(b"PK\x03\x04", 6), (b"PK\x01\x02", 8)] {
    let i = zipped.windows(4).position(|w| w == sig).unwrap();
    zipped[i + at] |= 1;
  }
  let e = convert("locked.docx", &zipped).unwrap_err().to_string();
  assert!(e.contains("protected with a password"), "{e}");
  // An encrypted OpenDocument file (its manifest says so).
  let odt = fixtures::zip_of(&[
    ("mimetype", "application/vnd.oasis.opendocument.text"),
    (
      "META-INF/manifest.xml",
      "<manifest><file-entry><encryption-data/></file-entry></manifest>",
    ),
    ("content.xml", "binary"),
  ]);
  let e = convert("locked.odt", &odt).unwrap_err().to_string();
  assert!(e.contains("protected with a password"), "{e}");
  // An encrypted xls.
  let mut stream = 0x0809u16.to_le_bytes().to_vec();
  stream.extend([16, 0, 0, 6, 5, 0]);
  stream.extend([0u8; 12]);
  stream.extend(0x002Fu16.to_le_bytes());
  stream.extend([0, 0]);
  let xls = fixtures::cfb_of(&[("Workbook", stream)]);
  let e = convert("locked.xls", &xls).unwrap_err().to_string();
  assert!(e.contains("protected with a password"), "{e}");
}

#[test]
fn old_binary_word_and_powerpoint_files_are_named() {
  let doc = fixtures::cfb_of(&[("WordDocument", vec![0; 16])]);
  let e = convert("old.doc", &doc).unwrap_err().to_string();
  assert!(e.contains("old Word document (.doc"), "{e}");
  assert!(e.contains("Save it as a Word document (.docx)"), "{e}");
  let ppt = fixtures::cfb_of(&[("PowerPoint Document", vec![0; 16])]);
  let e = convert("old.ppt", &ppt).unwrap_err().to_string();
  assert!(e.contains(".pptx"), "{e}");
}

#[test]
fn a_zip_bomb_stops_at_the_limit() {
  // 8 MB of spaces in the text part; it packs to a few kilobytes.
  let body = " ".repeat(8 * 1024 * 1024);
  let doc = format!("<w:document><w:body>{body}</w:body></w:document>");
  let bomb = fixtures::docx_parts(&doc);
  assert!(bomb.len() < 200_000, "{}", bomb.len());
  let small = Limits {
    entries: 100,
    entry_bytes: 1024 * 1024,
    total_bytes: 4 * 1024 * 1024,
  };
  let e = convert_within("bomb.docx", &bomb, small)
    .unwrap_err()
    .to_string();
  assert!(e.contains("zip bomb"), "{e}");
  // The total counts too, for the readers that unpack the archive
  // themselves (calamine): every entry within the entry limit, all of
  // them together over the total.
  let rows = format!(
    "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{}</t></is></c></row>",
    "x".repeat(900 * 1024)
  );
  let wide = fixtures::xlsx_with(&rows, &" ".repeat(900 * 1024));
  let tight = Limits {
    entries: 100,
    entry_bytes: 4 * 1024 * 1024,
    total_bytes: 1024 * 1024,
  };
  let e = convert_within("wide.xlsx", &wide, tight)
    .unwrap_err()
    .to_string();
  assert!(e.contains("zip bomb"), "{e}");
  // Too many entries.
  let many: Vec<(String, String)> = (0..30)
    .map(|i| (format!("f{i}.xml"), "<a/>".to_string()))
    .collect();
  let refs: Vec<(&str, &str)> =
    many.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
  let e = convert_within(
    "many.docx",
    &fixtures::zip_of(&refs),
    Limits {
      entries: 10,
      ..small
    },
  )
  .unwrap_err()
  .to_string();
  assert!(e.contains("parts"), "{e}");
}

#[test]
fn hostile_xml_loads_no_entities() {
  // An external entity (a file) and the "billion laughs".
  let doc = "<?xml version=\"1.0\"?>\
    <!DOCTYPE w:document [\
    <!ENTITY xxe SYSTEM \"file:///etc/passwd\">\
    <!ENTITY a \"aaaaaaaaaa\">\
    <!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\">\
    <!ENTITY c \"&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;\">\
    <!ENTITY d \"&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;\">]>\
    <w:document><w:body><w:p><w:r><w:t>before &xxe; &d; after &amp; \
    &#65;</w:t></w:r></w:p></w:body></w:document>";
  let started = std::time::Instant::now();
  let c = conv("x.docx", &fixtures::docx_parts(doc));
  assert!(started.elapsed().as_secs() < 5);
  assert!(c.text.contains("before after & A"), "{}", c.text);
  assert!(!c.text.contains("root:"), "{}", c.text);
  assert!(!c.text.contains("aaaa"), "{}", c.text);
}

#[test]
fn deeply_nested_xml_is_refused_not_a_crash() {
  let deep = format!(
    "<w:document><w:body>{}{}</w:body></w:document>",
    "<w:sdt>".repeat(100_000),
    "</w:sdt>".repeat(100_000)
  );
  let e = convert("deep.docx", &fixtures::docx_parts(&deep))
    .unwrap_err()
    .to_string();
  assert!(e.contains("nested too deeply"), "{e}");
}

#[test]
fn a_huge_sheet_area_is_not_built() {
  // One cell repeated over a million rows and a hundred columns: a few
  // hundred bytes that calamine would make 100 million cells of.
  let ods = fixtures::ods_with(
    "<table:table-row table:number-rows-repeated=\"1000000\">\
     <table:table-cell table:number-columns-repeated=\"100\" \
     office:value-type=\"float\" office:value=\"1\"><text:p>1</text:p>\
     </table:table-cell></table:table-row>",
  );
  assert_eq!(sheet::ods_boxes(&ods).unwrap(), vec![100_000_000]);
  let c = conv("huge.ods", &ods);
  assert!(c.text.contains("(too large to read"), "{}", c.text);
  assert!(c.banner("huge.ods").contains("too large to read whole"));
  // The same in an xls: two cells far apart.
  let xls = fixtures::xls(&[(0, 0, 1.0), (60_000, 200, 2.0)]);
  assert_eq!(sheet::xls_boxes(&xls).unwrap(), vec![60_001 * 201]);
  let c = conv("far.xls", &xls);
  assert!(c.text.contains("(too large to read"), "{}", c.text);
}

#[test]
fn cells_past_the_cap_are_left_out() {
  // The cap is 1,000,000 cells; a sheet of 1,000,100 small cells.
  let mut rows = String::with_capacity(40_000_000);
  for r in 1..=10_001u32 {
    rows.push_str(&format!("<row r=\"{r}\">"));
    for c in 0..100u32 {
      rows.push_str(&format!("<c><v>{c}</v></c>"));
    }
    rows.push_str("</row>");
  }
  let c = conv("big.xlsx", &fixtures::xlsx_with(&rows, ""));
  assert!(c.sheets[0].cut, "{:?}", c.sheets[0]);
  assert!(c.text.contains("cut: only the first 1,000,000 cells"));
}

#[test]
fn lock_files_are_recognised() {
  assert!(is_lock_file("~$report.docx"));
  assert!(is_lock_file("docs/~$budget.xlsx"));
  assert!(is_lock_file(".~lock.plan.odt#"));
  assert!(!is_lock_file("report.docx"));
  assert!(!is_lock_file("~report.docx"));
}

#[test]
fn numbers_in_their_formats() {
  use sheet::*;
  let _ = column_name(0);
  assert_eq!(column_name(0), "A");
  assert_eq!(column_name(25), "Z");
  assert_eq!(column_name(26), "AA");
  assert_eq!(column_index("AB"), Some(27));
  assert_eq!(sheet_ref("Q1 2024"), "'Q1 2024'");
  let (s, b) = parse_range("'Q1 2024'!B2:C9").unwrap();
  assert_eq!(s.as_deref(), Some("Q1 2024"));
  assert_eq!(b.rows, (Some(2), Some(9)));
  assert_eq!(b.cols, (Some(1), Some(2)));
  let (_, b) = parse_range("A:C").unwrap();
  assert_eq!(b.rows, (None, None));
  assert!(parse_range("A1:??").is_err());
}
