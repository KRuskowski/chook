//! Large documents: a text file or PDF too large to send whole is cut
//! into passages, indexed on this computer, and searched on demand.
//!
//! Small files go to the model as before ([`crate::attach`]): a text of
//! up to [`INLINE_TOKENS`] whole, a PDF to the Claude API as the PDF
//! itself up to [`NATIVE_PDF_PAGES`] pages. A larger one becomes a
//! *document* when the session has the file tools ([`prepare`]):
//!
//! 1. its text is cut by its structure ([`chunk`]): Markdown by heading
//!    and paragraph, code by top-level item, a PDF by page and paragraph,
//!    each passage keeping its file, page, heading path and lines;
//! 2. the passages are indexed ([`store`]) in a muninn database of the
//!    conversation's document set: BM25 over their words, and a vector
//!    each from the memory's local model ([`crate::memory::embed`]) for
//!    meaning search. Without the model (not downloaded yet, switched
//!    off) search matches words, and the vectors are filled in later by
//!    a background thread, as the memory does;
//! 3. the model gets an outline instead of the text ([`outline`]) and two
//!    tools ([`tools`]): `search_document`, which returns the best
//!    passages with their positions, scores and why they were found, and
//!    `read_document`, which reads a page, a section or a passage with
//!    its neighbours. They are offered only while there are documents,
//!    in every mode with tools (plan mode too: they only read).
//!
//! A document belongs to its conversation: it is saved with it, comes
//! back with `-c` and `--resume`, and goes when the conversation's file
//! is gone ([`store::sweep`]). Kept for the project (`/documents keep`,
//! `documents/keep`), it moves to the project's set, which every later
//! conversation in the project searches; kept globally, to the global
//! set. A project is found by the same key as its memory
//! ([`crate::memory::project::project_key`]).
//!
//! Nothing of a document leaves the computer by itself: the index and the
//! local model are here, and the model gets only the outline and the
//! passages it asks for. Documents never use a provider's embeddings.

pub mod chunk;
pub mod outline;
pub mod search;
pub mod store;
pub mod tools;

#[cfg(test)]
pub(crate) mod tests;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use chook_protocol as p;
use sha2::{Digest, Sha256};

pub use chook_protocol::attach::{INLINE_TOKENS, NATIVE_PDF_PAGES};

use crate::attach::{Attachment, Content, Full};
use crate::memory::embed::Embedder;
use crate::memory::types::ProjectRef;
use chunk::{Bookmark, Format};
use store::{DocMeta, Scope};

/// What becomes of an attachment when it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
  /// As it is: an image, a small text, a PDF the provider reads.
  Send,
  /// Indexed as a document.
  Index,
}

/// Whether `a` is indexed when sent to a provider that reads PDFs
/// (`native`) or not; see the module docs.
pub fn plan(a: &Attachment, native: bool) -> Plan {
  let full_bytes = |a: &Attachment| -> u64 {
    match a.full.as_deref() {
      Some(Full::Text(t)) => t.len() as u64,
      Some(Full::Pages(p)) => p.iter().map(|s| s.len() as u64 + 2).sum(),
      None => match &a.content {
        Content::Text { text, .. } | Content::Pdf { text, .. } => {
          text.len() as u64
        }
        _ => 0,
      },
    }
  };
  let index = match &a.content {
    Content::Text { .. } => p::attach::indexes_text(full_bytes(a)),
    Content::Pdf { pages, .. } => {
      p::attach::indexes_pdf(*pages, a.size, full_bytes(a), native)
    }
    Content::Image { .. } | Content::Document { .. } => false,
  };
  if index { Plan::Index } else { Plan::Send }
}

/// What [`Documents::index_source`] indexes.
#[derive(Debug, Clone, Default)]
pub struct Source {
  pub name: String,
  /// Bytes of the original (the file, the page as fetched).
  pub size: u64,
  pub format: Format,
  /// The text (not for a PDF).
  pub text: String,
  /// A PDF's pages.
  pub pages: Vec<String>,
  pub bookmarks: Vec<Bookmark>,
  /// The web address it came from.
  pub url: Option<String>,
}

/// A document with the set it is in.
#[derive(Debug, Clone)]
pub struct Listed {
  pub scope: Scope,
  pub dir: PathBuf,
  pub doc: DocMeta,
  /// It was attached in the current conversation.
  pub in_conversation: bool,
}

impl Listed {
  pub fn info(&self) -> p::DocumentInfo {
    let d = &self.doc;
    p::DocumentInfo {
      id: d.id.clone(),
      name: d.name.clone(),
      format: match d.format {
        Format::Pdf => p::DocumentFormat::Pdf,
        Format::Markdown => p::DocumentFormat::Markdown,
        Format::Code => p::DocumentFormat::Code,
        Format::Text => p::DocumentFormat::Text,
        Format::Word => p::DocumentFormat::Word,
        Format::Spreadsheet => p::DocumentFormat::Spreadsheet,
        Format::Presentation => p::DocumentFormat::Presentation,
      },
      size: d.size,
      pages: d.pages,
      lines: d.lines,
      chunks: d.chunks,
      text_tokens: d.text_tokens,
      headings: d.headings.len() as u32,
      scope: self.scope.protocol(),
      scope_label: match &self.scope {
        Scope::Project { name, .. } => Some(name.clone()),
        _ => None,
      },
      vectors: d.vectors.is_some(),
      added: d.added.clone(),
      in_conversation: self.in_conversation,
      url: d.url.clone(),
    }
  }
}

/// Progress of an indexing: stage, done, total.
pub type Progress<'a> = &'a dyn Fn(&str, u64, u64);

/// The documents of a session; see the module docs.
pub struct Documents {
  /// `<data>/documents`.
  root: PathBuf,
  /// `<data>/conversations`, to tell which conversations still exist.
  conversations: PathBuf,
  project: Option<Scope>,
  conversation: Mutex<Option<String>>,
  embedder: Mutex<Option<Arc<dyn Embedder>>>,
  wake: Arc<(Mutex<bool>, Condvar)>,
}

impl Documents {
  /// The document store in `data_dir` for a session in `project` (none:
  /// a folder chook does not know as a project). Creates nothing yet.
  pub fn open(data_dir: &Path, project: Option<&ProjectRef>) -> Documents {
    Documents {
      root: data_dir.join(store::DIR_NAME),
      conversations: data_dir.join("conversations"),
      project: project.map(|p| Scope::Project {
        key: crate::memory::project::project_key(p),
        name: crate::memory::project::project_name(p),
      }),
      conversation: Mutex::new(None),
      embedder: Mutex::new(None),
      wake: Arc::new((Mutex::new(false), Condvar::new())),
    }
  }

  /// The documents of a main session in `root` (a helper has none):
  /// the project as the memory knows it, and meaning search with the
  /// memory's local model, or a local model of its own when the memory
  /// uses none (a provider's embeddings, or no memory), as long as
  /// `embeddings` is not `off`. Call it after the sandbox lock, after
  /// [`crate::memory::session::SessionMemory::start`]: it starts the
  /// model and the background thread.
  pub fn for_session(
    data_dir: &Path,
    root: &Path,
    memory: &crate::memory::session::SessionMemory,
    embeddings: &crate::settings::Embeddings,
    fetch: crate::memory::embed::Fetch,
  ) -> Option<Arc<Documents>> {
    if crate::helpers::is_helper() {
      return None;
    }
    let project = memory.project.clone().unwrap_or_else(|| {
      let p = ProjectRef::at(root);
      match crate::memory::project::origin_url(root) {
        Some(url) => p.with_remote(&url),
        None => p,
      }
    });
    let docs = Arc::new(Documents::open(data_dir, Some(&project)));
    let shared = memory.local_embedder();
    match (shared, embeddings) {
      (_, crate::settings::Embeddings::Off) => {}
      (Some(e), _) => docs.set_embedder(e),
      (None, _) => {
        let folder = crate::memory::dir(data_dir);
        let local = Arc::new(crate::memory::embed::LocalEmbedder::with_fetch(
          &folder,
          crate::memory::embed::LOCAL_MODEL,
          fetch,
        ));
        let weak = Arc::downgrade(&docs);
        local.start(move || {
          if let Some(d) = weak.upgrade() {
            d.wake();
          }
        });
        docs.set_embedder(local);
      }
    }
    docs.start();
    Some(docs)
  }

  /// The store's folder, which the file tools never reach.
  pub fn root(&self) -> &Path {
    &self.root
  }

  /// The conversation documents are attached to from now on.
  pub fn set_conversation(&self, id: Option<String>) {
    let mut c = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
    if *c != id {
      *c = id;
      self.wake();
    }
  }

  pub fn conversation(&self) -> Option<String> {
    self
      .conversation
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .clone()
  }

  /// The project's name, if the session is in one.
  pub fn project_name(&self) -> Option<String> {
    match &self.project {
      Some(Scope::Project { name, .. }) => Some(name.clone()),
      _ => None,
    }
  }

  /// The model for meaning search (the local one only).
  pub fn set_embedder(&self, e: Arc<dyn Embedder>) {
    *self.embedder.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
    self.wake();
  }

  pub fn embedder(&self) -> Option<Arc<dyn Embedder>> {
    self
      .embedder
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .clone()
  }

  /// Whether meaning search works now.
  pub fn meaning(&self) -> bool {
    self.embedder().is_some_and(|e| e.ready())
  }

  fn wake(&self) {
    let (lock, cv) = &*self.wake;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    cv.notify_all();
  }

  /// The sets this session searches, closest first.
  pub fn scopes(&self) -> Vec<Scope> {
    let mut out = Vec::new();
    if let Some(id) = self.conversation() {
      out.push(Scope::Conversation { id });
    }
    out.extend(self.project.clone());
    out.push(Scope::Global);
    out
  }

  /// Every document the session can search: this conversation's, the
  /// project's, global ones; newest first within each.
  pub fn list(&self) -> Result<Vec<Listed>> {
    let mut out = Vec::new();
    let current = self.conversation();
    for scope in self.scopes() {
      let dir = scope.dir(&self.root);
      if !dir.join(store::SET_FILE).is_file() {
        continue;
      }
      let meta = store::read_meta(&dir)?;
      let mut docs = meta.documents;
      docs.sort_by(|a, b| b.added.cmp(&a.added).then(a.name.cmp(&b.name)));
      for doc in docs {
        let in_conversation = match &scope {
          Scope::Conversation { id } => Some(id) == current.as_ref(),
          _ => false,
        };
        out.push(Listed {
          scope: scope.clone(),
          dir: dir.clone(),
          doc,
          in_conversation,
        });
      }
    }
    Ok(out)
  }

  /// Whether there is anything to search (the tools are offered only
  /// then).
  pub fn any(&self) -> bool {
    self.list().is_ok_and(|l| !l.is_empty())
  }

  /// The document `name` stands for: its id, its name, or the one name
  /// it is part of.
  pub fn find(&self, name: &str) -> Result<Listed> {
    let all = self.list()?;
    let want = name.trim();
    if want.is_empty() {
      bail!("name a document");
    }
    if let Some(l) = all.iter().find(|l| l.doc.id == want) {
      return Ok(l.clone());
    }
    let lower = want.to_lowercase();
    let exact: Vec<&Listed> = all
      .iter()
      .filter(|l| l.doc.name.to_lowercase() == lower)
      .collect();
    let candidates = if exact.is_empty() {
      all
        .iter()
        .filter(|l| l.doc.name.to_lowercase().contains(&lower))
        .collect()
    } else {
      exact
    };
    match candidates.as_slice() {
      [one] => Ok((*one).clone()),
      [] => {
        let names: Vec<String> = all
          .iter()
          .map(|l| format!("{} ({})", l.doc.name, l.doc.id))
          .collect();
        if names.is_empty() {
          bail!("there are no documents in this conversation or project")
        }
        bail!(
          "there is no document `{want}`; there are: {}",
          names.join(", ")
        )
      }
      // The same file in several sets: the closest (the list's order).
      [first, rest @ ..]
        if rest.iter().all(|l| l.doc.sha256 == first.doc.sha256) =>
      {
        Ok((*first).clone())
      }
      many => bail!(
        "`{want}` could be {}; name it by its id",
        many
          .iter()
          .map(|l| format!(
            "{} ({}, {})",
            l.doc.name,
            l.doc.id,
            l.scope.label()
          ))
          .collect::<Vec<_>>()
          .join(", ")
      ),
    }
  }

  /// Indexes `a` in the conversation `conversation`, reporting progress,
  /// and returns the attachment as the conversation keeps it: its
  /// outline instead of the text. A file indexed before (in this
  /// conversation, the project or globally) is not indexed again.
  pub fn index(
    &self,
    conversation: &str,
    a: &Attachment,
    progress: Progress,
  ) -> Result<Attachment> {
    progress("reading", 0, 1);
    let (format, text, pages, bookmarks) = source(a)?;
    let doc = self.index_source(
      conversation,
      &Source {
        name: a.name.clone(),
        size: a.size,
        format,
        text,
        pages,
        bookmarks,
        url: None,
      },
      progress,
    )?;
    Ok(attachment_of(a, &doc))
  }

  /// Indexes a text (or a PDF's pages) in the conversation
  /// `conversation`, reporting progress: the document, or the one indexed
  /// before with the same text.
  pub fn index_source(
    &self,
    conversation: &str,
    src: &Source,
    progress: Progress,
  ) -> Result<DocMeta> {
    let started = std::time::Instant::now();
    let Source {
      format,
      text,
      pages,
      bookmarks,
      ..
    } = src;
    let (format, text, pages, bookmarks) = (*format, text, pages, bookmarks);
    let sha = {
      let mut h = Sha256::new();
      h.update(text.as_bytes());
      for p in pages {
        h.update(p.as_bytes());
        h.update(b"\x0c");
      }
      h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
    };
    self.set_conversation(Some(conversation.to_string()));
    if let Some(known) = self.list()?.into_iter().find(|l| l.doc.sha256 == sha)
    {
      return Ok(known.doc);
    }
    let total_pages = pages.len() as u64;
    progress("chunking", 0, total_pages.max(1));
    let cut = if format == Format::Pdf {
      chunk::cut_pdf(pages, bookmarks)
    } else {
      chunk::cut_text(format, text)
    };
    if cut.chunks.is_empty() {
      bail!("`{}` has no text to index (a scan?)", src.name);
    }
    if cut.chunks.len() as u64 >= store::MAX_CHUNKS as u64 {
      bail!("`{}` is too long to index", src.name);
    }
    let n = cut.chunks.len() as u64;
    progress("chunking", total_pages.max(1), total_pages.max(1));
    let text_bytes: u64 = if format == Format::Pdf {
      pages.iter().map(|p| p.len() as u64).sum()
    } else {
      text.len() as u64
    };
    // Vectors now when the model is there (it takes moments), else later.
    let embedder = self.embedder().filter(|e| e.ready());
    let mut vectors: Option<(
      crate::memory::store::VectorModel,
      Vec<Vec<f32>>,
    )> = None;
    if let Some(e) = &embedder
      && let Some(model) = e.model()
    {
      let texts: Vec<String> = cut.chunks.iter().map(vector_text).collect();
      let (all, failed) =
        crate::retrieval::embed(e.as_ref(), &texts, &|done| {
          progress("vectors", done as u64, n)
        });
      if failed.is_none() && all.len() == cut.chunks.len() {
        vectors = Some((model, all));
      }
    }
    progress("indexing", 0, n);
    let mut open = store::open_or_create(
      &self.root,
      &Scope::Conversation {
        id: conversation.to_string(),
      },
    )?;
    // Unique among every document the session searches, so passage ids
    // never meet in one search.
    let taken: Vec<u32> = self.list()?.iter().map(|l| l.doc.key).collect();
    let key = store::new_key(&|k| {
      taken.contains(&k) || open.meta.documents.iter().any(|d| d.key == k)
    });
    let lines = (format != Format::Pdf).then(|| text.lines().count() as u64);
    let page_count = (format == Format::Pdf).then_some(pages.len() as u32);
    let text_tokens = text_bytes.div_ceil(4);
    let outline = outline::outline(&outline::Facts {
      format,
      size: src.size,
      pages: page_count,
      lines,
      chunks: n as u32,
      text_tokens,
      headings: &cut.headings,
      begins: &cut.chunks[0].text,
    });
    let doc = DocMeta {
      id: format!("d{key:08x}"),
      key,
      name: src.name.clone(),
      format,
      size: src.size,
      pages: page_count,
      lines,
      chunks: n as u32,
      text_tokens,
      headings: cut.headings.clone(),
      outline,
      sha256: sha,
      added: chrono::Local::now().to_rfc3339(),
      vectors: None,
      url: src.url.clone(),
    };
    open.add(
      doc.clone(),
      &cut.chunks,
      vectors.as_ref().map(|(m, v)| (m, v.as_slice())),
    )?;
    drop(open);
    progress("indexing", n, n);
    self.wake();
    crate::trace::event(|| {
      format!(
        "documents: indexed {} ({} passages) in {} ms",
        src.name,
        n,
        started.elapsed().as_millis()
      )
    });
    Ok(doc)
  }

  /// Moves a document to `to` (`project` or `global`, or back to this
  /// conversation).
  pub fn keep(&self, name: &str, to: p::DocumentScope) -> Result<Listed> {
    let found = self.find(name)?;
    let target = match to {
      p::DocumentScope::Project => self.project.clone().ok_or_else(|| {
        anyhow!("this session is not in a project; keep it globally instead")
      })?,
      p::DocumentScope::Global => Scope::Global,
      p::DocumentScope::Conversation => Scope::Conversation {
        id: self
          .conversation()
          .ok_or_else(|| anyhow!("this conversation is not saved yet"))?,
      },
    };
    if found.scope == target {
      bail!("{} is kept for {} already", found.doc.name, target.label());
    }
    let doc = store::move_doc(&self.root, &found.dir, &found.doc.id, &target)?;
    self.wake();
    let in_conversation = matches!(target, Scope::Conversation { .. });
    Ok(Listed {
      dir: target.dir(&self.root),
      scope: target,
      doc,
      in_conversation,
    })
  }

  /// Deletes a document and its index.
  pub fn forget(&self, name: &str) -> Result<Listed> {
    let found = self.find(name)?;
    let mut open = store::open(&found.dir, true)?
      .with_context(|| format!("{} is gone", found.dir.display()))?;
    open.remove(&found.doc.id)?;
    Ok(found)
  }

  /// Deletes the document sets of conversations that are gone.
  pub fn sweep(&self) -> usize {
    let dir = self.conversations.clone();
    let current = self.conversation();
    store::sweep(&self.root, &|id| {
      Some(id) == current.as_deref() || dir.join(format!("{id}.json")).exists()
    })
  }

  /// Deletes what belongs to conversations that are gone: their document
  /// sets ([`Documents::sweep`]) and their archives
  /// ([`crate::retrieval::sweep::archives`]). Their passages in the
  /// conversation history go with [`crate::context::history`].
  pub fn sweep_orphans(&self) -> usize {
    let current = self.conversation();
    let data = self.conversations.parent().unwrap_or(&self.conversations);
    self.sweep()
      + crate::retrieval::sweep::archives(data, &|id| {
        Some(id) == current.as_deref()
      })
  }

  /// Starts the thread that sweeps the sets of deleted conversations and
  /// gives passages without a vector one once the model is ready. Call it
  /// after the sandbox lock.
  pub fn start(self: &Arc<Self>) {
    let me = Arc::downgrade(self);
    let wake = Arc::clone(&self.wake);
    let _ = std::thread::Builder::new()
      .name("chook-documents".into())
      .spawn(move || {
        if let Some(d) = me.upgrade() {
          d.sweep_orphans();
        }
        loop {
          {
            let (lock, cv) = &*wake;
            let mut woken = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !*woken {
              woken = cv
                .wait_timeout(woken, Duration::from_secs(3))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            }
            *woken = false;
          }
          let Some(d) = me.upgrade() else {
            return;
          };
          let _ = d.fill_vectors();
        }
      });
  }

  /// Gives every passage of the session's documents without a vector of
  /// the current model one; how many documents got theirs. Nothing
  /// without a ready model.
  pub fn fill_vectors(&self) -> Result<usize> {
    let Some(e) = self.embedder().filter(|e| e.ready()) else {
      return Ok(0);
    };
    let Some(model) = e.model() else {
      return Ok(0);
    };
    let mut done = 0;
    for l in self.list()? {
      if l.doc.vectors.as_deref() == Some(model.key.as_str()) {
        continue;
      }
      let passages = match store::open(&l.dir, false)? {
        Some(open) => open.passages(&l.doc)?,
        None => continue,
      };
      let texts: Vec<String> = passages
        .iter()
        .map(|s| {
          vector_text(&chunk::Chunk {
            n: s.n(),
            text: s.text.clone(),
            heading: s.heading.clone(),
            pages: s.pages,
            lines: s.lines,
          })
        })
        .collect();
      let vectors = crate::retrieval::embed_all(e.as_ref(), &texts)?;
      let ids: Vec<u64> = passages.iter().map(|s| s.id).collect();
      let Some(mut open) = store::open(&l.dir, true)? else {
        continue;
      };
      if !open.meta.documents.iter().any(|d| d.id == l.doc.id) {
        continue;
      }
      open.put_vectors(&model, &l.doc.id, &ids, &vectors)?;
      for d in &mut open.meta.documents {
        if d.id == l.doc.id {
          d.vectors = Some(model.key.clone());
        }
      }
      open.save_meta()?;
      done += 1;
    }
    Ok(done)
  }

  /// The part of the system prompt about documents: how to use the
  /// tools, and the documents kept for the project or globally (those of
  /// the conversation are in its messages). Empty without documents.
  pub fn prompt(&self) -> String {
    let Ok(all) = self.list() else {
      return String::new();
    };
    if all.is_empty() {
      return String::new();
    }
    let mut text = String::from(
      "## Documents\n\nLarge files the user gave you are indexed instead of \
       included whole; you see their outline. Find what you need with \
       search_document (it says whether a passage matched the words or \
       only the meaning) and read pages, sections or passages with \
       read_document. Answer from passages you read, and cite where each \
       point comes from (p. 12, § 2.3, lines 40-60). If the passages do \
       not answer the question, say so.",
    );
    let kept: Vec<&Listed> = all
      .iter()
      .filter(|l| !matches!(l.scope, Scope::Conversation { .. }))
      .collect();
    if !kept.is_empty() {
      text.push_str("\n\nDocuments kept for later conversations:\n");
      for l in kept.iter().take(30) {
        let size = match (l.doc.pages, l.doc.lines) {
          (Some(p), _) => format!("{p} pages"),
          (None, Some(n)) => format!("{n} lines"),
          _ => String::new(),
        };
        text.push_str(&format!(
          "- {} (id {}, {size}, {})\n",
          l.doc.name,
          l.doc.id,
          l.scope.label()
        ));
      }
    }
    text
  }
}

/// The text a passage's vector is made from: its headings and its text.
fn vector_text(c: &chunk::Chunk) -> String {
  if c.heading.is_empty() {
    c.text.clone()
  } else {
    format!("{}\n{}", c.heading.join(" › "), c.text)
  }
}

/// The format, whole text (or pages) and bookmarks of an attachment.
fn source(
  a: &Attachment,
) -> Result<(Format, String, Vec<String>, Vec<Bookmark>)> {
  match (&a.content, a.full.as_deref()) {
    (Content::Text { .. }, Some(Full::Text(t))) => Ok((
      Format::of_text(&a.name, t),
      t.clone(),
      Vec::new(),
      Vec::new(),
    )),
    (Content::Text { text, .. }, _) => Ok((
      Format::of_text(&a.name, text),
      text.clone(),
      Vec::new(),
      Vec::new(),
    )),
    (Content::Pdf { data, .. }, full) => {
      let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| anyhow!("the PDF is damaged: {e}"))?;
      let pages = match full {
        Some(Full::Pages(p)) => p.clone(),
        _ => crate::attach::pdf_text(&bytes)?,
      };
      Ok((Format::Pdf, String::new(), pages, bookmarks(&bytes)))
    }
    _ => bail!("`{}` is not a text or PDF", a.name),
  }
}

/// A PDF's bookmarks (its outline) with their pages; none when it has
/// none or they cannot be read.
pub fn bookmarks(bytes: &[u8]) -> Vec<Bookmark> {
  let owned = bytes.to_vec();
  let toc = std::panic::catch_unwind(move || {
    let doc = pdf_extract::Document::load_mem(&owned).ok()?;
    doc.get_toc().ok()
  });
  let Ok(Some(toc)) = toc else {
    return Vec::new();
  };
  toc
    .toc
    .into_iter()
    .filter(|t| t.page >= 1)
    .map(|t| {
      let title = t
        .title
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
      (t.level.clamp(1, 9) as u8, title, t.page as u32)
    })
    .filter(|(_, title, _)| !title.is_empty())
    .collect()
}

/// The attachment of an indexed document, as the conversation keeps it.
fn attachment_of(a: &Attachment, doc: &DocMeta) -> Attachment {
  Attachment {
    name: a.name.clone(),
    size: a.size,
    content: Content::Document {
      id: doc.id.clone(),
      format: match doc.format {
        Format::Pdf => p::DocumentFormat::Pdf,
        Format::Markdown => p::DocumentFormat::Markdown,
        Format::Code => p::DocumentFormat::Code,
        Format::Text => p::DocumentFormat::Text,
        Format::Word => p::DocumentFormat::Word,
        Format::Spreadsheet => p::DocumentFormat::Spreadsheet,
        Format::Presentation => p::DocumentFormat::Presentation,
      },
      pages: doc.pages,
      lines: doc.lines,
      chunks: doc.chunks,
      text_tokens: doc.text_tokens,
      outline: doc.outline.clone(),
    },
    note: Some(format!(
      "indexed in {} passages; the model searches it",
      doc.chunks
    )),
    full: None,
  }
}

/// What [`prepare`] did, for the user.
#[derive(Debug, Default)]
pub struct Prepared {
  pub files: Vec<Attachment>,
  /// Warnings: a file that could not be indexed and was cut instead.
  pub warnings: Vec<String>,
}

/// The files of a question as they go into the conversation: small ones
/// as they are, large ones indexed in `docs` under `conversation` (when
/// there are documents in this session), else as before (cut to the
/// limit). `native`: the provider reads PDFs.
pub fn prepare(
  files: Vec<Attachment>,
  docs: Option<(&Documents, &str)>,
  native: bool,
  progress: &dyn Fn(&str, &str, u64, u64),
) -> Prepared {
  let mut out = Prepared::default();
  for mut a in files {
    if plan(&a, native) == Plan::Index
      && let Some((d, conversation)) = docs
    {
      let name = a.name.clone();
      match d.index(conversation, &a, &|stage, done, total| {
        progress(&name, stage, done, total)
      }) {
        Ok(indexed) => {
          out.files.push(indexed);
          continue;
        }
        Err(e) => out.warnings.push(format!(
          "could not index {name} ({e:#}); only its beginning is sent"
        )),
      }
    }
    a.full = None;
    out.files.push(a);
  }
  out
}
