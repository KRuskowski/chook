# Large documents

A small file you attach goes to the model whole: a text file of up to about 20,000 tokens (some 80 KB), and for Claude a PDF of up to 100 pages as the PDF itself, pictures and tables included (see [agent.md](agent.md#images-pdfs-and-files)). Word, Excel and PowerPoint files (and their OpenDocument counterparts) are converted to text first, see [Office documents](#office-documents). A larger text file or PDF is too much to send with every question, and used to be cut off. chook now **indexes** it instead: it cuts the text into passages, keeps them on your computer, and gives the model an outline of the document and two tools to search it and read the parts it needs.

```
 ● indexed NIST.SP.800-53r5.pdf
   ⎿ 492 pages · 795 passages · searched by words and meaning; the model gets an outline instead of ~418k tokens
 ● search_document "failed logon attempts account lock"
   ⎿ 5 passages: p. 66, p. 67, p. 68
 ● read_document NIST.SP.800-53r5.pdf passage 112
   ⎿ NIST.SP.800-53r5.pdf, passages 111-113 of 795
```

The model answers from the passages it read and says where each point comes from (p. 66, § AC-7, lines 400-460).

This works in every session with the file tools, also in plan mode (the tools only read). Long web pages that the model reads with `web_fetch` are indexed the same way and carry their address ([web.md](web.md)). In a plain chat (`--chat`, or `/mode chat`) there are no tools, so a large file is cut to its first 200 KB as before.

## What the model gets

Instead of the text, the conversation keeps a short outline (about 600 tokens for a 492-page PDF):

- the name, kind and size, how many pages or lines, how many passages;
- the table of contents with page numbers (a PDF's bookmarks) or line numbers (Markdown headings), or the top-level items of code; as many levels as fit;
- the first lines.

And two tools:

| Tool | What it does |
|------|--------------|
| `search_document` | Finds the passages that best match a question or some words, in one document or all of them. Each comes with its place (file, page or lines, section, passage number), a score, and why it was found: the words it shares with the question, or that it is similar in meaning. |
| `read_document` | Reads a page, a section (by heading) or a passage (by number), with the passages around it, up to about 3,000 tokens at a time; in a spreadsheet, cells by sheet and range (`Sales!A1:F200`). |

They are offered only while there are documents to search.

## How a document is cut

The passages follow the document's structure, so that a passage is about one thing:

| Kind | Cut by | A passage knows |
|------|--------|-----------------|
| PDF | page, then paragraph; headings from the PDF's bookmarks, or lines that look like headings (`CHAPTER IV`, `2.3 Results`) | its pages and section |
| Markdown | heading, then paragraph; a code block stays whole | its heading path (`Install › Linux`) and lines |
| Code | top-level item (a function, a class, with the comments above it); long ones in windows of lines | the item and its lines |
| Other text | paragraph; lines that look like headings start a section | its section and lines |
| Word, OpenDocument text | heading (the document's Heading styles), then paragraph; a table stays whole as long as it fits | its heading path and lines |
| Excel, OpenDocument spreadsheet | sheet, then block of rows (`Sales!A41:F80`, about one passage each, the column labels repeated) | its sheet and cell range |
| PowerPoint, OpenDocument presentation | slide | its slide (`Slide 4: Pricing`) |

A passage is about 500 to 1,000 tokens. Where one ends in the middle of a section, the next repeats its last short paragraph, so a sentence at the border is found whole; passages never overlap across a heading or a page. Short pages share a passage, which marks where each page starts (`[p. 12]`), so the model can still cite the page. Running headers and footers of a PDF (the same line at the top or bottom of most pages) and page numbers are left out. The same file is always cut the same way, and a file attached again is not indexed a second time.

## Office documents

Word, Excel and PowerPoint files, and the OpenDocument files of LibreOffice, are read as text: chook converts them to Markdown on your computer, keeping their structure. This works everywhere a file can go: a file you attach (in the terminal and the desktop app), a file the model reads with `read_file`, a large file indexed as a document, and a file you open in the desktop app's editor.

| Format | Files | What the model gets |
|--------|-------|---------------------|
| Word | `.docx`, `.docm`, `.dotx`, `.odt` | Headings (from the Heading styles) as `#` headings, lists, tables as tables, footnotes and endnotes (`[^1]`, listed at the end), comments (marked `[comment 1]` in the text, listed at the end with their author, date and the text they are on), links with their address, text boxes, headers and footers once at the top. Tracked changes are shown accepted (inserted text in, deleted text out); the first line says that there are some and how many, and a list at the end says who inserted or deleted which text. |
| Excel | `.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods` | Every sheet as a table with the row numbers and column letters, so each value has its cell reference; the header row named when there is one (`B: Q1`); values as last saved, formulas next to their value (`=SUM(B2:B9) → 3400`); dates as dates (`2024-03-15`), percentages, decimals, thousands and currencies as the cell's format shows them; merged cells marked; hidden sheets included and marked; chart sheets listed. Only rows and columns with values are written. |
| PowerPoint | `.pptx`, `.pptm`, `.odp` | Each slide with its title, its text (bullet points by level), tables and pictures' descriptions, then its speaker notes; hidden slides marked. |

A converted file starts with a line saying what it was, for example `[budget.xlsx: an Excel workbook (.xlsx), converted to text by chook. This is the file as last saved: changes not yet saved in Excel are not in it. ...]`.

**Large spreadsheets.** A workbook too large to send whole is indexed like any large document: its outline lists the sheets with their used range and header row, and every block of rows is a passage, so search finds the rows with a value and the model reads cells with `read_document` by sheet and range (`{"document": "orders.xlsx", "range": "Sales!A1:F200"}`), instead of going through everything. `read_file` on a large workbook in the project folder answers with the sheets first; the model then reads `range="Sales!A1:F200"` (or `sheet` and a range) or lines of the text. A range comes back as a table with the row numbers and column labels, and says where to go on when it was cut. At most 1,000,000 cells are read from a workbook; a larger one is read up to there and says so.

**Documents open in Office.** A document that is open in Word, Excel or PowerPoint can be read at the same time: chook opens it so that it does not get in the way of the program (on Windows it lets others go on reading, writing and deleting the file) and does not talk to the running program. It reads the file as it was last saved: changes not saved yet are not in it, and the first line of the text says so. Save in Office to let chook see them. The lock files Office keeps beside an open document (`~$budget.xlsx`, LibreOffice's `.~lock.budget.ods#`) are not documents: `list_files` and `search` leave them out, and the desktop app does not attach them.

**Safety.** Office files are ZIP archives of XML (or, for `.xls`, an older binary format), and a file someone sent you could be made to harm the program that opens it. chook unpacks them within limits (how many parts, how much one part and all of them may unpack to), counting the bytes as they come out, so a "zip bomb" that unpacks to gigabytes stops at the limit with a message; reads the XML without its document type declaration (no external files or addresses are loaded, no entities expanded); refuses XML nested too deeply; and checks a sheet's size before reading it whole. Macros are never run: a `.docm` or `.xlsm` is read like any other file. A password-protected file is not read; chook says so and asks you to save a copy without the password. Old binary Word and PowerPoint files (`.doc`, `.ppt`) are not read either: save them as `.docx` or `.pptx`.

The conversion is in `chook_core::office`; Excel and Calc files are read with [calamine](https://crates.io/crates/calamine), the others from their XML with [quick-xml](https://crates.io/crates/quick-xml) and [zip](https://crates.io/crates/zip). Its tests make their own small Office files (`crates/chook-core/src/office/fixtures.rs`).

## Finding passages

Search combines two ways of finding, like the [memory](memory.md#finding-facts-by-meaning):

- **by words**: the passages that contain the question's words (BM25, a standard text ranking; headings count double);
- **by meaning**: the passages whose meaning is closest to the question, with the same small local model as the memory, so a question in other words (or another language) still finds them.

When the local model is not downloaded yet (or `[memory] embeddings = "off"`), search matches words only, and the passages get their vectors in the background as soon as the model is there. Documents always use the local model, never a provider's embeddings: their text is not sent anywhere to be indexed.

Documents, the [archive of a long conversation](context.md#nothing-is-lost-the-archive) and the [conversation history](context.md#searching-earlier-conversations) store and search their passages the same way (`chook_core::retrieval`); each keeps its own tuning. For documents, meaning weighs 0.7 against words, as in the memory, and a passage counts as close in meaning only when it stands out from the others. Document sets made by earlier versions are used as they are.

How well it works, measured on this computer with two public documents: a 492-page PDF (NIST SP 800-53, revision 5, a US government publication) with 32 questions, and a 1.2 MB Markdown book (The Rust Programming Language, all chapters in one file, 25,942 lines) with 16 questions. The questions are asked in other words than the documents use, each with the page or lines that answer it:

| | PDF: right page among the first 5 | PDF: right page first | book: right lines among the first 5 | book: right lines first |
|---|---|---|---|---|
| words only | 84% | 47% | 62% | 19% |
| words and meaning | 88% | 59% | 62% | 25% |

| | PDF (492 pages) | book (1.2 MB) |
|---|---|---|
| reading the text | 2.9 s (6 ms a page) | 1 ms |
| cutting and indexing, with vectors | 0.25 s (795 passages) | 0.05 s (622 passages) |
| index on disk | 3.0 MB (the text is 1.7 MB) | 2.4 MB |
| a search | about 1.3 ms | about 1.4 ms |
| the outline | about 600 tokens | about 450 tokens |
| tokens a question costs: outline and search results | about 2,350 | about 2,250 |
| ... and one passage read with its neighbours | about 4,000 | about 3,900 |
| the whole text instead | about 418,000 | about 304,000 |

So a question costs about 1% of what sending the whole document would. `cargo run --release -p chook-core --example documents_bench -- FILE QUESTIONS.json [MEMORY_DIR]` measures this for any document.

When documents started to share their storage and search with the conversation archive, the same two documents were measured again, before and after the change, with new questions (32 for the PDF, 16 for the book; the questions of the table above were not kept): every question found the same passages in the same order, so the counts are the same too.

| | PDF: right page among the first 5 | PDF: right page first | book: right lines among the first 5 | book: right lines first |
|---|---|---|---|---|
| words only, before and after | 62% | 31% | 75% | 31% |
| words and meaning, before and after | 72% | 41% | 75% | 69% |

`search_results_match_the_golden_file` (in `crates/chook-core/src/documents/tests.rs`) checks on every build that search gives exactly what it gave before, and `documents_stored_before_still_work` that document sets written by the earlier code are listed, searched with the same results and written to.

## Keeping documents

A document belongs to its conversation: it is saved with it, is there again after `chook -c` or `--resume`, and is deleted when the conversation is (`chook sessions rm ID` or `/sessions rm ID` deletes a conversation with its documents; chook deletes the documents of conversations whose file is gone when it next starts).

To use a document in later conversations too, keep it:

- in the terminal: `/documents keep NAME` (for the project) or `/documents keep NAME global` (for every project);
- in the desktop app: the Documents panel (the book button in the memory panel, or the button next to an indexed file in the conversation): **Keep for project** or **Everywhere**;
- programs: `documents/keep` (see [protocol.md](protocol.md#documents)).

A kept document is listed in the system prompt of every later conversation in the project (or everywhere), and the tools search it there. A project is recognised as for the memory: by the address of its `origin` remote, else by its folder, so another clone of the same repository finds it too.

`/documents` lists the documents of the conversation, the project and global ones: their size, passages, whether meaning search is ready for them, and where they are kept. `/documents forget NAME` deletes one with its index (it asks first).

## Where they are stored, and privacy

The documents live in `documents/` in chook's data folder (`~/.local/share/chook/documents/` on Linux), apart from the memory: `conversations/<id>/` for each conversation's, `projects/<name>-<hash>/` for those kept for a project, `global/` for those kept everywhere. Each holds a small database (passages, their vectors) and `set.json` with the documents' outlines. The file tools cannot reach this folder, and only you can read it.

- **They stay on your computer.** Indexing, the local model and search all run here. The model sees only the outline and the passages it asks for, as part of the conversation like everything else it reads.
- The conversation keeps the outline, not the text, so a saved conversation with a large document stays small. The original file is not kept.
- Helper agents do not see documents yet.
