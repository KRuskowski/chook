//! Small Office files made in code for the tests: a Word document, a
//! workbook, a presentation and their OpenDocument counterparts, with
//! made-up content. Nothing here comes from a real document.

use std::io::{Cursor, Write};

use zip::write::SimpleFileOptions;

/// A ZIP of `(name, text)` entries, deflated.
pub fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
  zip_bytes(
    &entries
      .iter()
      .map(|(n, t)| (*n, t.as_bytes().to_vec()))
      .collect::<Vec<_>>(),
  )
}

/// A ZIP of `(name, bytes)` entries, deflated.
pub fn zip_bytes(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
  let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
  let opts = SimpleFileOptions::default()
    .compression_method(zip::CompressionMethod::Deflated)
    .compression_level(Some(1));
  for (name, bytes) in entries {
    w.start_file(*name, opts).unwrap();
    w.write_all(bytes).unwrap();
  }
  w.finish().unwrap().into_inner()
}

/// An OLE compound file with streams `(name, bytes)`.
pub fn cfb_of(streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
  let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
  for (name, bytes) in streams {
    let mut s = cf.create_stream(format!("/{name}")).unwrap();
    s.write_all(bytes).unwrap();
  }
  cf.flush().unwrap();
  cf.into_inner().into_inner()
}

const W: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/\
      2006/main\" \
  xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/\
      relationships\"";

fn rels(items: &[(&str, &str, &str)]) -> String {
  let mut s = String::from(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
     <Relationships \
      xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
  );
  for (id, kind, target) in items {
    let mode = if target.starts_with("http") {
      " TargetMode=\"External\""
    } else {
      ""
    };
    s.push_str(&format!(
      "<Relationship Id=\"{id}\" \
      Type=\"http://schemas.openxmlformats.org/officeDocument/2006/\
      relationships/{kind}\" Target=\"{target}\"{mode}/>"
    ));
  }
  s.push_str("</Relationships>");
  s
}

fn p(style: Option<&str>, runs: &str) -> String {
  let ppr = style
    .map(|s| format!("<w:pPr><w:pStyle w:val=\"{s}\"/></w:pPr>"))
    .unwrap_or_default();
  format!("<w:p>{ppr}{runs}</w:p>")
}

fn r(text: &str) -> String {
  format!("<w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r>")
}

fn item(num: u32, lvl: u32, text: &str) -> String {
  format!(
    "<w:p><w:pPr><w:numPr><w:ilvl w:val=\"{lvl}\"/><w:numId w:val=\"{num}\"/>\
     </w:numPr></w:pPr>{}</w:p>",
    r(text)
  )
}

fn tc(text: &str, span: u32) -> String {
  let pr = if span > 1 {
    format!("<w:tcPr><w:gridSpan w:val=\"{span}\"/></w:tcPr>")
  } else {
    String::new()
  };
  format!("<w:tc>{pr}{}</w:tc>", p(None, &r(text)))
}

/// A Word document with headings (one by a style whose id is not
/// English), a footnote, a link, a comment, lists, a table, tracked
/// changes, a header and a footer.
pub fn docx() -> Vec<u8> {
  docx_with_body(&docx_body())
}

/// The body of [`docx`].
pub fn docx_body() -> String {
  [
    p(Some("Title"), &r("Quarterly Report")),
    p(Some("Heading1"), &r("Introduction")),
    p(
      None,
      &format!(
        "{}<w:r><w:footnoteReference w:id=\"1\"/></w:r>{}\
         <w:hyperlink r:id=\"rIdLink\">{}</w:hyperlink>{}",
        r("Sales grew in every region."),
        r(" See "),
        r("the specification"),
        r(".")
      ),
    ),
    p(
      None,
      &format!(
        "{}<w:commentRangeStart w:id=\"0\"/>{}<w:commentRangeEnd w:id=\"0\"/>\
         <w:r><w:commentReference w:id=\"0\"/></w:r>",
        r("The total is "),
        r("4,200 units")
      ),
    ),
    item(1, 0, "Apples"),
    item(1, 1, "Green apples"),
    item(1, 0, "Pears"),
    item(2, 0, "Plan the launch"),
    item(2, 0, "Ship it"),
    format!(
      "<w:tbl><w:tblPr/><w:tblGrid/><w:tr>{}{}{}</w:tr><w:tr>{}{}{}</w:tr>\
       <w:tr>{}{}</w:tr></w:tbl>",
      tc("Region", 1),
      tc("Units", 1),
      tc("Share", 1),
      tc("North", 1),
      tc("2,500", 1),
      tc("60% | most", 1),
      tc("Total (all regions)", 2),
      tc("100%", 1)
    ),
    p(Some("Ueberschrift2"), &r("Details")),
    p(
      None,
      &format!(
        "{}<w:ins w:id=\"5\" w:author=\"Bob\">{}</w:ins>\
         <w:del w:id=\"6\" w:author=\"Bob\"><w:r><w:delText>rejected \
         </w:delText></w:r></w:del>{}",
        r("The budget was "),
        r("approved "),
        r("in May.")
      ),
    ),
    p(
      None,
      &format!("{}<w:r><w:tab/></w:r>{}", r("Name:"), r("Example")),
    ),
    "<w:sectPr/>".to_string(),
  ]
  .concat()
}

/// A Word document with `body` (the parts of [`docx`] around it).
pub fn docx_with_body(body: &str) -> Vec<u8> {
  let document = format!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:document {W}><w:body>{body}\
     </w:body></w:document>"
  );
  docx_parts(&document)
}

/// A Word document whose document.xml is `document`.
pub fn docx_parts(document: &str) -> Vec<u8> {
  let styles = format!(
    "<w:styles {W}>\
     <w:style w:type=\"paragraph\" w:styleId=\"Normal\">\
      <w:name w:val=\"Normal\"/></w:style>\
     <w:style w:type=\"paragraph\" w:styleId=\"Title\">\
      <w:name w:val=\"Title\"/></w:style>\
     <w:style w:type=\"paragraph\" w:styleId=\"Heading1\">\
      <w:name w:val=\"heading 1\"/>\
     <w:basedOn w:val=\"Normal\"/><w:pPr><w:outlineLvl w:val=\"0\"/></w:pPr>\
      </w:style>\
     <w:style w:type=\"paragraph\" w:styleId=\"Ueberschrift2\">\
      <w:name w:val=\"heading 2\"/></w:style>\
     </w:styles>"
  );
  let numbering = format!(
    "<w:numbering {W}>\
     <w:abstractNum w:abstractNumId=\"10\"><w:lvl w:ilvl=\"0\">\
      <w:numFmt w:val=\"bullet\"/></w:lvl>\
     <w:lvl w:ilvl=\"1\"><w:numFmt w:val=\"bullet\"/></w:lvl></w:abstractNum>\
     <w:abstractNum w:abstractNumId=\"11\"><w:lvl w:ilvl=\"0\">\
      <w:start w:val=\"1\"/>\
     <w:numFmt w:val=\"decimal\"/></w:lvl></w:abstractNum>\
     <w:num w:numId=\"1\"><w:abstractNumId w:val=\"10\"/></w:num>\
     <w:num w:numId=\"2\"><w:abstractNumId w:val=\"11\"/></w:num>\
     </w:numbering>"
  );
  let footnotes = format!(
    "<w:footnotes {W}>\
     <w:footnote w:type=\"separator\" w:id=\"-1\"><w:p><w:r><w:separator/>\
      </w:r></w:p></w:footnote>\
     <w:footnote w:id=\"1\"><w:p><w:r><w:footnoteRef/></w:r>{}</w:p>\
      </w:footnote>\
     </w:footnotes>",
    r("Source: a made-up survey.")
  );
  let comments = format!(
    "<w:comments {W}><w:comment w:id=\"0\" w:author=\"Alice\" \
     w:date=\"2024-05-02T10:00:00Z\"><w:p>{}</w:p></w:comment></w:comments>",
    r("Please check this number.")
  );
  let header = format!(
    "<w:hdr {W}><w:p>{}</w:p></w:hdr>",
    r("Example Company - Internal")
  );
  let footer =
    format!("<w:ftr {W}><w:p>{}</w:p></w:ftr>", r("Draft for review"));
  let doc_rels = rels(&[
    ("rId1", "styles", "styles.xml"),
    ("rId2", "numbering", "numbering.xml"),
    ("rId3", "footnotes", "footnotes.xml"),
    ("rId4", "comments", "comments.xml"),
    ("rId5", "header", "header1.xml"),
    ("rId6", "footer", "footer1.xml"),
    ("rIdLink", "hyperlink", "https://example.com/spec"),
  ]);
  zip_of(&[
    (
      "[Content_Types].xml",
      "<?xml version=\"1.0\"?>\
      <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-\
      types\"/>",
    ),
    (
      "_rels/.rels",
      &rels(&[("rId1", "officeDocument", "word/document.xml")]),
    ),
    ("word/document.xml", document),
    ("word/_rels/document.xml.rels", &doc_rels),
    ("word/styles.xml", &styles),
    ("word/numbering.xml", &numbering),
    ("word/footnotes.xml", &footnotes),
    ("word/comments.xml", &comments),
    ("word/header1.xml", &header),
    ("word/footer1.xml", &footer),
  ])
}

/// A workbook: "Sales" with a header row, formulas, a date, a percent,
/// a number with thousands and decimals, merged cells; "Archive"
/// hidden.
pub fn xlsx() -> Vec<u8> {
  xlsx_with(
    &xlsx_sales_rows(),
    "<mergeCells count=\"1\"><mergeCell ref=\"A7:C7\"/></mergeCells>",
  )
}

/// The rows of [`xlsx`]'s "Sales".
pub fn xlsx_sales_rows() -> String {
  let s = |r: &str, i: u32| format!("<c r=\"{r}\" t=\"s\"><v>{i}</v></c>");
  let n = |r: &str, v: &str| format!("<c r=\"{r}\"><v>{v}</v></c>");
  let f = |r: &str, f: &str, v: &str| {
    format!("<c r=\"{r}\"><f>{f}</f><v>{v}</v></c>")
  };
  let st = |r: &str, style: u32, v: &str| {
    format!("<c r=\"{r}\" s=\"{style}\"><v>{v}</v></c>")
  };
  [
    format!(
      "<row r=\"1\">{}{}{}{}</row>",
      s("A1", 0),
      s("B1", 1),
      s("C1", 2),
      s("D1", 3)
    ),
    format!(
      "<row r=\"2\">{}{}{}{}</row>",
      s("A2", 4),
      n("B2", "100"),
      n("C2", "200.5"),
      f("D2", "SUM(B2:C2)", "300.5")
    ),
    format!(
      "<row r=\"3\">{}{}{}{}</row>",
      s("A3", 5),
      n("B3", "50"),
      n("C3", "25"),
      f("D3", "SUM(B3:C3)", "75")
    ),
    format!(
      "<row r=\"4\">{}{}{}</row>",
      s("A4", 6),
      st("B4", 1, "45366"),
      st("C4", 2, "0.125")
    ),
    format!(
      "<row r=\"5\">{}{}{}</row>",
      s("A5", 7),
      st("B5", 3, "1234567.5"),
      n("C5", "0.30000000000000004")
    ),
    format!("<row r=\"7\">{}</row>", s("A7", 8)),
  ]
  .concat()
}

/// A workbook whose "Sales" sheet has `rows` (sheetData's content) and
/// `extra` after sheetData (merged cells).
pub fn xlsx_with(rows: &str, extra: &str) -> Vec<u8> {
  let ns = "xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/\
      main\" \
            xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/\
            relationships\"";
  let workbook = format!(
    "<workbook {ns}><sheets>\
     <sheet name=\"Sales\" sheetId=\"1\" r:id=\"rId1\"/>\
     <sheet name=\"Archive\" sheetId=\"2\" state=\"hidden\" r:id=\"rId2\"/>\
     </sheets></workbook>"
  );
  let strings = [
    "Region",
    "Q1",
    "Q2",
    "Total",
    "North",
    "South",
    "Start date",
    "Turnover",
    "Merged note",
  ];
  let sst = format!(
    "<sst {ns} count=\"{0}\" uniqueCount=\"{0}\">{1}</sst>",
    strings.len(),
    strings
      .iter()
      .map(|s| format!("<si><t>{s}</t></si>"))
      .collect::<String>()
  );
  let styles = format!(
    "<styleSheet {ns}><numFmts count=\"3\">\
     <numFmt numFmtId=\"164\" formatCode=\"yyyy\\-mm\\-dd\"/>\
     <numFmt numFmtId=\"165\" formatCode=\"0.0%\"/>\
     <numFmt numFmtId=\"166\" formatCode=\"#,##0.00\"/>\
     </numFmts><fonts count=\"1\"><font/></fonts><fills count=\"1\"><fill/>\
      </fills>\
     <borders count=\"1\"><border/></borders>\
     <cellStyleXfs count=\"1\"><xf numFmtId=\"0\"/></cellStyleXfs>\
     <cellXfs count=\"4\"><xf numFmtId=\"0\"/>\
      <xf numFmtId=\"164\" applyNumberFormat=\"1\"/>\
     <xf numFmtId=\"165\" applyNumberFormat=\"1\"/>\
      <xf numFmtId=\"166\" applyNumberFormat=\"1\"/>\
     </cellXfs></styleSheet>"
  );
  let sheet1 =
    format!("<worksheet {ns}><sheetData>{rows}</sheetData>{extra}</worksheet>");
  let sheet2 = format!(
    "<worksheet {ns}><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\">\
     <is><t>old figures</t></is></c></row></sheetData></worksheet>"
  );
  let wb_rels = rels(&[
    ("rId1", "worksheet", "worksheets/sheet1.xml"),
    ("rId2", "worksheet", "worksheets/sheet2.xml"),
    ("rId3", "sharedStrings", "sharedStrings.xml"),
    ("rId4", "styles", "styles.xml"),
  ]);
  let types = "<?xml version=\"1.0\"?>\
    <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-\
      types\">\
    <Default Extension=\"rels\" \
      ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/\
      >\
    <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
    <Override PartName=\"/xl/workbook.xml\" \
      ContentType=\"application/vnd.openxmlformats-officedocument.\
      spreadsheetml.sheet.main+xml\"/>\
    <Override PartName=\"/xl/worksheets/sheet1.xml\" \
      ContentType=\"application/vnd.openxmlformats-officedocument.\
      spreadsheetml.worksheet+xml\"/>\
    <Override PartName=\"/xl/worksheets/sheet2.xml\" \
      ContentType=\"application/vnd.openxmlformats-officedocument.\
      spreadsheetml.worksheet+xml\"/>\
    <Override PartName=\"/xl/sharedStrings.xml\" \
      ContentType=\"application/vnd.openxmlformats-officedocument.\
      spreadsheetml.sharedStrings+xml\"/>\
    <Override PartName=\"/xl/styles.xml\" \
      ContentType=\"application/vnd.openxmlformats-officedocument.\
      spreadsheetml.styles+xml\"/>\
    </Types>";
  zip_of(&[
    ("[Content_Types].xml", types),
    (
      "_rels/.rels",
      &rels(&[("rId1", "officeDocument", "xl/workbook.xml")]),
    ),
    ("xl/workbook.xml", &workbook),
    ("xl/_rels/workbook.xml.rels", &wb_rels),
    ("xl/sharedStrings.xml", &sst),
    ("xl/styles.xml", &styles),
    ("xl/worksheets/sheet1.xml", &sheet1),
    ("xl/worksheets/sheet2.xml", &sheet2),
  ])
}

/// A workbook whose "Sales" sheet has `n` rows of made-up orders under
/// a header row.
pub fn xlsx_large(n: u32) -> Vec<u8> {
  let mut rows = String::from(
    "<row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\" t=\"s\"><v>1</v>\
    </c>\
     <c r=\"C1\" t=\"s\"><v>3</v></c></row>",
  );
  for i in 2..=n {
    let region = if i % 2 == 0 { 4 } else { 5 };
    rows.push_str(&format!(
      "<row r=\"{i}\"><c r=\"A{i}\" t=\"s\"><v>{region}</v></c>\
       <c r=\"B{i}\"><v>{}</v></c><c r=\"C{i}\"><f>B{i}*2</f><v>{}</v></c>\
       </row>",
      i * 10,
      i * 20
    ));
  }
  xlsx_with(&rows, "")
}

const P: &str = "xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/\
      main\" \
  xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/\
      relationships\" \
  xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"";

fn shape(ph: &str, paras: &[(u32, &str)]) -> String {
  let ph = if ph.is_empty() {
    String::new()
  } else {
    format!("<p:nvPr><p:ph {ph}/></p:nvPr>")
  };
  let body: String = paras
    .iter()
    .map(|(lvl, t)| {
      format!("<a:p><a:pPr lvl=\"{lvl}\"/><a:r><a:t>{t}</a:t></a:r></a:p>")
    })
    .collect();
  format!(
    "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"s\"/><p:cNvSpPr/>{ph}</p:nvSpPr>\
     <p:spPr/><p:txBody><a:bodyPr/>{body}</p:txBody></p:sp>"
  )
}

/// A presentation: a slide with a title, bullets, a table and speaker
/// notes; a hidden second slide.
pub fn pptx() -> Vec<u8> {
  let table = "<p:graphicFrame><p:nvGraphicFramePr>\
    <p:cNvPr id=\"5\" name=\"t\"/>\
    <p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><a:graphic>\
      <a:graphicData>\
    <a:tbl><a:tr><a:tc><a:txBody><a:p><a:r><a:t>Milestone</a:t></a:r></a:p>\
      </a:txBody></a:tc>\
    <a:tc><a:txBody><a:p><a:r><a:t>Date</a:t></a:r></a:p></a:txBody></a:tc>\
      </a:tr>\
    <a:tr><a:tc><a:txBody><a:p><a:r><a:t>Beta</a:t></a:r></a:p></a:txBody>\
      </a:tc>\
    <a:tc><a:txBody><a:p><a:r><a:t>March</a:t></a:r></a:p></a:txBody></a:tc>\
      </a:tr>\
    </a:tbl></a:graphicData></a:graphic></p:graphicFrame>";
  let slide1 = format!(
    "<p:sld {P}><p:cSld><p:spTree><p:nvGrpSpPr/>\
    <p:grpSpPr/>{}{}{}{}</p:spTree></p:cSld></p:sld>",
    shape("type=\"title\"", &[(0, "Roadmap 2025")]),
    shape(
      "idx=\"1\"",
      &[(0, "Launch the beta"), (1, "Collect feedback")]
    ),
    table,
    shape("type=\"sldNum\"", &[(0, "1")])
  );
  let slide2 = format!(
    "<p:sld {P} show=\"0\"><p:cSld><p:spTree>{}{}</p:spTree></p:cSld></p:sld>",
    shape("type=\"title\"", &[(0, "Backup numbers")]),
    shape("", &[(0, "Only if asked")])
  );
  let notes = format!(
    "<p:notes {P}><p:cSld><p:spTree>{}{}</p:spTree></p:cSld></p:notes>",
    shape("type=\"sldImg\"", &[]),
    shape(
      "type=\"body\" idx=\"1\"",
      &[(0, "Mention the budget first.")]
    )
  );
  let pres = format!(
    "<p:presentation {P}><p:sldIdLst><p:sldId id=\"256\" r:id=\"rId2\"/>\
     <p:sldId id=\"257\" r:id=\"rId3\"/></p:sldIdLst></p:presentation>"
  );
  zip_of(&[
    (
      "[Content_Types].xml",
      "<?xml version=\"1.0\"?>\
      <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-\
      types\"/>",
    ),
    (
      "_rels/.rels",
      &rels(&[("rId1", "officeDocument", "ppt/presentation.xml")]),
    ),
    ("ppt/presentation.xml", &pres),
    (
      "ppt/_rels/presentation.xml.rels",
      &rels(&[
        ("rId2", "slide", "slides/slide1.xml"),
        ("rId3", "slide", "slides/slide2.xml"),
      ]),
    ),
    ("ppt/slides/slide1.xml", &slide1),
    ("ppt/slides/slide2.xml", &slide2),
    (
      "ppt/slides/_rels/slide1.xml.rels",
      &rels(&[("rId1", "notesSlide", "../notesSlides/notesSlide1.xml")]),
    ),
    ("ppt/notesSlides/notesSlide1.xml", &notes),
  ])
}

const ODF_NS: &str = "\
  xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
  xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" \
  xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" \
  xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
  xmlns:draw=\"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0\" \
  xmlns:presentation=\"urn:oasis:names:tc:opendocument:xmlns:\
      presentation:1.0\" \
  xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
  xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
  xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\"";

fn odf(mime: &str, content: &str, styles: &str) -> Vec<u8> {
  let manifest = "<?xml version=\"1.0\"?><manifest:manifest \
    xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\">\
    <manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"x\"/>\
    </manifest:manifest>";
  let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
  let stored = SimpleFileOptions::default()
    .compression_method(zip::CompressionMethod::Stored);
  w.start_file("mimetype", stored).unwrap();
  w.write_all(mime.as_bytes()).unwrap();
  let opts = SimpleFileOptions::default()
    .compression_method(zip::CompressionMethod::Deflated);
  for (n, t) in [
    ("content.xml", content),
    ("styles.xml", styles),
    ("META-INF/manifest.xml", manifest),
  ] {
    w.start_file(n, opts).unwrap();
    w.write_all(t.as_bytes()).unwrap();
  }
  w.finish().unwrap().into_inner()
}

/// An OpenDocument text with a heading, a numbered list, a table, a
/// footnote, a comment, a link, tracked changes and a header.
pub fn odt() -> Vec<u8> {
  let content = format!(
    "<?xml version=\"1.0\"?><office:document-content {ODF_NS}>\
     <office:automatic-styles><text:list-style style:name=\"L1\">\
     <text:list-level-style-number text:level=\"1\" style:num-format=\"1\"/>\
     </text:list-style></office:automatic-styles>\
     <office:body><office:text>\
     <text:tracked-changes><text:changed-region text:id=\"c1\"><text:deletion>\
     <office:change-info/><text:p>removed words</text:p></text:deletion>\
     </text:changed-region></text:tracked-changes>\
     <text:h text:outline-level=\"1\">Project plan</text:h>\
     <text:p>The team<text:s/> meets weekly.<text:note \
      text:note-class=\"footnote\">\
     <text:note-citation>1</text:note-citation><text:note-body>\
      <text:p>Usually on \
     Mondays.</text:p></text:note-body></text:note> Read the \
     <text:a xlink:href=\"https://example.org/guide\">guide</text:a>.</text:p>\
     <text:p><office:annotation office:name=\"a1\">\
      <dc:creator>Carol</dc:creator>\
     <dc:date>2024-06-01T09:00:00</dc:date><text:p>Is this final?</text:p>\
     </office:annotation>The deadline is June.<office:annotation-end \
     office:name=\"a1\"/></text:p>\
     <text:list text:style-name=\"L1\"><text:list-item><text:p>Draft</text:p>\
      </text:list-item>\
     <text:list-item><text:p>Review</text:p></text:list-item></text:list>\
     <table:table table:name=\"T\"><table:table-row><table:table-cell>\
     <text:p>Task</text:p></table:table-cell><table:table-cell>\
      <text:p>Owner</text:p>\
     </table:table-cell></table:table-row><table:table-row><table:table-cell>\
     <text:p>Budget</text:p></table:table-cell><table:table-cell>\
      <text:p>Dana</text:p>\
     </table:table-cell></table:table-row></table:table>\
     </office:text></office:body></office:document-content>"
  );
  let styles = format!(
    "<?xml version=\"1.0\"?><office:document-styles {ODF_NS}>\
    <office:master-styles>\
     <style:master-page style:name=\"Standard\"><style:header>\
      <text:p>Example Org \
     plan</text:p></style:header></style:master-page></office:master-styles>\
     </office:document-styles>"
  );
  odf("application/vnd.oasis.opendocument.text", &content, &styles)
}

/// An OpenDocument spreadsheet with a header row, a formula and a date.
pub fn ods() -> Vec<u8> {
  ods_with(
    "<table:table-row><table:table-cell office:value-type=\"string\">\
    <text:p>Item</text:p>\
     </table:table-cell><table:table-cell office:value-type=\"string\">\
      <text:p>Price</text:p>\
     </table:table-cell><table:table-cell office:value-type=\"string\">\
      <text:p>Due</text:p>\
     </table:table-cell></table:table-row>\
     <table:table-row><table:table-cell office:value-type=\"string\">\
      <text:p>Pens</text:p>\
     </table:table-cell>\
      <table:table-cell office:value-type=\"float\" office:value=\"2.5\">\
     <text:p>2.5</text:p></table:table-cell>\
      <table:table-cell office:value-type=\"date\" \
     office:date-value=\"2024-07-01\"><text:p>07/01/24</text:p>\
      </table:table-cell>\
     </table:table-row>\
     <table:table-row><table:table-cell office:value-type=\"string\">\
      <text:p>Sum</text:p>\
     </table:table-cell><table:table-cell table:formula=\"of:=SUM([.B2:.B2])\" \
     office:value-type=\"float\" office:value=\"2.5\"><text:p>2.5</text:p>\
     </table:table-cell></table:table-row>",
  )
}

/// An OpenDocument spreadsheet whose one table "Stock" has `rows`.
pub fn ods_with(rows: &str) -> Vec<u8> {
  let content = format!(
    "<?xml version=\"1.0\"?><office:document-content {ODF_NS}><office:body>\
     <office:spreadsheet><table:table table:name=\"Stock\">{rows}</table:table>\
     </office:spreadsheet></office:body></office:document-content>"
  );
  let styles =
    format!("<?xml version=\"1.0\"?><office:document-styles {ODF_NS}/>");
  odf(
    "application/vnd.oasis.opendocument.spreadsheet",
    &content,
    &styles,
  )
}

/// An OpenDocument presentation: a slide with a title, an outline and
/// notes.
pub fn odp() -> Vec<u8> {
  let content = format!(
    "<?xml version=\"1.0\"?><office:document-content {ODF_NS}><office:body>\
     <office:presentation><draw:page draw:name=\"p1\">\
     <draw:frame presentation:class=\"title\"><draw:text-box>\
      <text:p>Kick-off</text:p>\
     </draw:text-box></draw:frame>\
     <draw:frame presentation:class=\"outline\"><draw:text-box><text:list>\
      <text:list-item>\
     <text:p>Goals for the year</text:p></text:list-item></text:list>\
      </draw:text-box>\
     </draw:frame>\
     <presentation:notes><draw:frame presentation:class=\"notes\">\
      <draw:text-box>\
     <text:p>Thank the hosts.</text:p></draw:text-box></draw:frame>\
      </presentation:notes>\
     </draw:page></office:presentation></office:body></office:document-content>"
  );
  let styles =
    format!("<?xml version=\"1.0\"?><office:document-styles {ODF_NS}/>");
  odf(
    "application/vnd.oasis.opendocument.presentation",
    &content,
    &styles,
  )
}

/// BIFF8 records of an Excel 97-2003 workbook with one sheet "Data" and
/// NUMBER cells at `cells` (row, column, value).
pub fn xls(cells: &[(u16, u16, f64)]) -> Vec<u8> {
  let rec = |typ: u16, data: &[u8]| -> Vec<u8> {
    let mut v = typ.to_le_bytes().to_vec();
    v.extend((data.len() as u16).to_le_bytes());
    v.extend(data);
    v
  };
  let bof = |dt: u16| -> Vec<u8> {
    let mut d = 0x0600u16.to_le_bytes().to_vec();
    d.extend(dt.to_le_bytes());
    d.extend([0u8; 12]);
    rec(0x0809, &d)
  };
  let xf = rec(0x00E0, &[0u8; 20]);
  let name = b"Data";
  let sheet_bof = bof(0x0010);
  let mut sheet = sheet_bof.clone();
  for (r, c, v) in cells {
    let mut d = r.to_le_bytes().to_vec();
    d.extend(c.to_le_bytes());
    d.extend(0u16.to_le_bytes());
    d.extend(v.to_le_bytes());
    sheet.extend(rec(0x0203, &d));
  }
  sheet.extend(rec(0x000A, &[]));
  let mut globals_wo_sheet = bof(0x0005);
  for _ in 0..16 {
    globals_wo_sheet.extend(xf.clone());
  }
  // BOUNDSHEET: the sheet's offset is known once the globals' length is.
  let bs_len = 4 + 4 + 2 + 2 + name.len();
  let eof = rec(0x000A, &[]);
  let offset = (globals_wo_sheet.len() + bs_len + eof.len()) as u32;
  let mut bs = offset.to_le_bytes().to_vec();
  bs.extend([0u8, 0u8, name.len() as u8, 0u8]);
  bs.extend(name);
  let mut stream = globals_wo_sheet;
  stream.extend(rec(0x0085, &bs));
  stream.extend(eof);
  stream.extend(sheet);
  cfb_of(&[("Workbook", stream)])
}
