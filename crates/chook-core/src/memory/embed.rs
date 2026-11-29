//! Vectors for meaning search: the [`Embedder`] that turns a fact's text
//! (and a query) into a vector, so recall also finds facts that say the
//! same thing in other words, or in another language.
//!
//! - [`LocalEmbedder`], the default (`[memory] embeddings = "local"`): a
//!   static embedding model ([model2vec], here [`LOCAL_MODEL`], 256
//!   dimensions, more than 100 languages) run on this computer in pure
//!   Rust. Nothing leaves the machine. Its files (about 76 MB) are
//!   downloaded once from a fixed address, checked against fixed SHA-256
//!   sums, into `<memory>/models/`, then only read. Loading takes under a
//!   second and happens in the background; a query then takes
//!   microseconds.
//! - [`ProviderEmbedder`], only when configured
//!   (`embeddings = { provider = "..." }`): the provider's
//!   OpenAI-compatible `POST /v1/embeddings`. The facts' text is then sent
//!   to that provider.
//!
//! Without a model (switched off, not downloaded yet, a provider that
//! fails) recall matches words only (BM25); facts without a vector get
//! one later, when a model is there.
//!
//! [model2vec]: https://github.com/MinishLab/model2vec

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use sha2::{Digest, Sha256};

use super::store::VectorModel;

/// A file of the local model, with the size and SHA-256 it must have.
#[derive(Debug, Clone, Copy)]
pub struct ModelFile {
  pub name: &'static str,
  pub bytes: u64,
  pub sha256: &'static str,
}

/// A model at a fixed revision of its repository on Hugging Face.
#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
  /// The folder in `<memory>/models/`.
  pub dir: &'static str,
  pub repo: &'static str,
  pub revision: &'static str,
  pub dims: usize,
  pub files: &'static [ModelFile],
  pub licence: &'static str,
  /// The least cosine similarity that means "related" for this model.
  pub min_similarity: f64,
}

impl ModelSpec {
  /// The identity vectors are stored under.
  pub fn vector_model(&self) -> VectorModel {
    VectorModel {
      key: format!("local:{}@{}", self.repo, &self.revision[..12]),
      dims: self.dims,
    }
  }

  pub fn url(&self, file: &ModelFile) -> String {
    self.url_at(MODEL_HOST, file)
  }

  fn url_at(&self, host: &str, file: &ModelFile) -> String {
    format!(
      "{host}/{}/resolve/{}/{}",
      self.repo, self.revision, file.name
    )
  }

  pub fn total_bytes(&self) -> u64 {
    self.files.iter().map(|f| f.bytes).sum()
  }
}

/// minishlab/blink-multilingual-64M-int8 (MIT licence): a 250,000-token
/// table of 256-dimensional int8 vectors, averaged over a text's tokens.
/// Chosen by measurement over a German and English fixture (see
/// docs/memory.md): better recall than BM25 alone and than
/// multilingual-e5-small, at a fraction of the size and time.
pub const LOCAL_MODEL: ModelSpec = ModelSpec {
  dir: "blink-multilingual-64M-int8",
  repo: "minishlab/blink-multilingual-64M-int8",
  revision: "be9afd08023ccaee679d5a8039c05dc16e3c6d38",
  dims: 256,
  files: &[
    ModelFile {
      name: "config.json",
      bytes: 86,
      sha256: "829feadfefd9a20c0b23995cbc0d946b49c9b52f055580576d9f305facc55280",
    },
    ModelFile {
      name: "tokenizer.json",
      bytes: 11_647_800,
      sha256: "ef35c27d219591f17dede1e0c14f4c5b9ccf5240faad4b1bb24bcbf51470b97d",
    },
    ModelFile {
      name: "model.safetensors",
      bytes: 64_000_088,
      sha256: "728507cfe6788644c6186c18d883c3804468cd14fa317d938a596c12b34df88d",
    },
  ],
  licence: "MIT",
  // Measured on the German and English fixture: related facts score
  // 0.26 and up, the best match of a query about nothing in it 0.12 to
  // 0.22.
  min_similarity: 0.25,
};

/// How long a session waits for a model downloaded elsewhere.
const VIA_WAIT: Duration = Duration::from_secs(20 * 60);

/// Where models are downloaded from.
pub const MODEL_HOST: &str = "https://huggingface.co";

/// Set (to anything but `0` or `false`), a session does not download the
/// local model by itself; `chook memory fetch-model` still does. The
/// tests set it, so that they never download anything.
pub const NO_DOWNLOAD_ENV: &str = "CHOOK_NO_MODEL_DOWNLOAD";

/// Why a session does not download a missing local model by itself, if
/// it does not: [`NO_DOWNLOAD_ENV`] or `CI` is set. `env` reads an
/// environment variable.
pub fn auto_download_off(
  env: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
  let set = |name: &str| {
    env(name).is_some_and(|v| {
      let v = v.trim();
      !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
    })
  };
  if set(NO_DOWNLOAD_ENV) {
    Some("CHOOK_NO_MODEL_DOWNLOAD is set")
  } else if set("CI") {
    Some("running in CI")
  } else {
    None
  }
}

/// The folder of the local models in a memory folder.
pub fn models_dir(memory: &Path) -> PathBuf {
  memory.join("models")
}

/// Where `spec` lives in `memory`.
pub fn model_dir(memory: &Path, spec: &ModelSpec) -> PathBuf {
  models_dir(memory).join(spec.dir)
}

/// Whether every file of `spec` is in place (with the right size; the
/// sums were checked when it was downloaded).
pub fn model_present(memory: &Path, spec: &ModelSpec) -> bool {
  let dir = model_dir(memory, spec);
  spec.files.iter().all(|f| {
    std::fs::metadata(dir.join(f.name)).is_ok_and(|m| m.len() == f.bytes)
  })
}

/// Tokens (and dollars, when the provider says) spent on embeddings.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
  pub tokens: u64,
  pub cost: Option<f64>,
}

impl Usage {
  fn add(&mut self, other: Usage) {
    self.tokens += other.tokens;
    if let Some(c) = other.cost {
      *self.cost.get_or_insert(0.0) += c;
    }
  }
}

/// The vector of a query, or none, with a note for the user when meaning
/// search did not work.
#[derive(Debug, Clone, Default)]
pub struct QueryVector {
  pub vector: Option<Vec<f32>>,
  pub note: Option<String>,
}

/// Turns texts into vectors.
pub trait Embedder: Send + Sync {
  /// The model, once known (a provider's vector length may be learned
  /// from its first answer).
  fn model(&self) -> Option<VectorModel>;
  /// Whether vectors come without waiting (a loaded local model).
  fn ready(&self) -> bool;
  /// The vector of a query. Never waits long: a model that is not ready
  /// gives none.
  fn query(&self, text: &str) -> QueryVector;
  /// Vectors of texts to store, in order. May take a while (a provider).
  fn passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
  /// Embedding usage since the last call.
  fn take_usage(&self) -> Usage {
    Usage::default()
  }
  /// The least cosine similarity that means "related" for this model;
  /// `None` when unknown (recall then asks more of the spread).
  fn min_similarity(&self) -> Option<f64> {
    None
  }
}

/// Says a thing once until it changes (or the condition clears).
#[derive(Default)]
struct Once(Mutex<Option<String>>);

impl Once {
  fn note(&self, text: String) -> Option<String> {
    let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_deref() == Some(text.as_str()) {
      return None;
    }
    *last = Some(text.clone());
    Some(text)
  }

  fn clear(&self) {
    *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
  }
}

enum LocalState {
  /// Not started: [`LocalEmbedder::start`] loads it.
  Idle,
  Loading,
  Ready(Arc<model2vec_rs::model::StaticModel>),
  /// Not downloaded, and this session cannot get it.
  Missing,
  Failed(String),
}

/// How a session gets the local model when it is missing.
#[derive(Clone, Default)]
pub enum Fetch {
  /// It may not: recall matches words until `chook memory fetch-model`.
  #[default]
  Never,
  /// It downloads the model itself (its sandbox lets it through).
  Direct,
  /// Something else downloads it into the memory folder: chook's
  /// supervisor, outside the sandbox, when the sandbox keeps the session
  /// from the download's server.
  Via(Arc<dyn Fn() -> Result<()> + Send + Sync>),
}

impl Fetch {
  /// Whether the model can be had at all.
  pub fn possible(&self) -> bool {
    !matches!(self, Fetch::Never)
  }
}

/// The local model; see the module docs.
pub struct LocalEmbedder {
  memory: PathBuf,
  spec: ModelSpec,
  /// How this session gets the model when it is missing.
  fetch: Fetch,
  state: Arc<Mutex<LocalState>>,
  started: AtomicBool,
  noted: Once,
}

impl LocalEmbedder {
  pub fn new(memory: &Path, spec: ModelSpec, download: bool) -> LocalEmbedder {
    let fetch = if download {
      Fetch::Direct
    } else {
      Fetch::Never
    };
    LocalEmbedder::with_fetch(memory, spec, fetch)
  }

  /// [`LocalEmbedder::new`], getting a missing model by `fetch`.
  pub fn with_fetch(memory: &Path, spec: ModelSpec, fetch: Fetch) -> Self {
    LocalEmbedder {
      memory: memory.to_path_buf(),
      spec,
      fetch,
      state: Arc::new(Mutex::new(LocalState::Idle)),
      started: AtomicBool::new(false),
      noted: Once::default(),
    }
  }

  /// Loads the model in the background (downloading it first when
  /// allowed and missing). Call it after the sandbox is locked: the
  /// thread it starts must be confined too. `then` runs once it is ready.
  pub fn start(&self, then: impl FnOnce() + Send + 'static) {
    if self.started.swap(true, Ordering::SeqCst) {
      return;
    }
    *self.state.lock().unwrap_or_else(|e| e.into_inner()) = LocalState::Loading;
    let state = Arc::clone(&self.state);
    let memory = self.memory.clone();
    let spec = self.spec;
    let fetch = self.fetch.clone();
    let spawned = std::thread::Builder::new()
      .name("chook-embed".into())
      .spawn(move || {
        let next = match load_local(&memory, &spec, &fetch) {
          Ok(Some(model)) => LocalState::Ready(Arc::new(model)),
          Ok(None) => LocalState::Missing,
          Err(e) => LocalState::Failed(format!("{e:#}")),
        };
        let ready = matches!(next, LocalState::Ready(_));
        *state.lock().unwrap_or_else(|e| e.into_inner()) = next;
        if ready {
          then();
        }
      });
    if let Err(e) = spawned {
      *self.state.lock().unwrap_or_else(|e| e.into_inner()) =
        LocalState::Failed(e.to_string());
    }
  }

  /// Loads the model now, in this thread (tests, `--memory`).
  pub fn load_now(&self) -> Result<()> {
    let model = load_local(&self.memory, &self.spec, &self.fetch)?
      .ok_or_else(|| anyhow!("{}", missing_note()))?;
    self.started.store(true, Ordering::SeqCst);
    *self.state.lock().unwrap_or_else(|e| e.into_inner()) =
      LocalState::Ready(Arc::new(model));
    Ok(())
  }

  fn loaded(&self) -> Option<Arc<model2vec_rs::model::StaticModel>> {
    match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
      LocalState::Ready(m) => Some(Arc::clone(m)),
      _ => None,
    }
  }
}

fn missing_note() -> String {
  format!(
    "the local model for meaning search is not downloaded yet ({} MB); run \
     `chook memory fetch-model` once; until then recall matches words",
    LOCAL_MODEL.total_bytes().div_ceil(1_000_000)
  )
}

impl Embedder for LocalEmbedder {
  fn model(&self) -> Option<VectorModel> {
    Some(self.spec.vector_model())
  }

  fn min_similarity(&self) -> Option<f64> {
    Some(self.spec.min_similarity)
  }

  fn ready(&self) -> bool {
    self.loaded().is_some()
  }

  fn query(&self, text: &str) -> QueryVector {
    if let Some(m) = self.loaded() {
      self.noted.clear();
      return QueryVector {
        vector: Some(m.encode_single(text)),
        note: None,
      };
    }
    let note = match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
      LocalState::Missing => self.noted.note(missing_note()),
      LocalState::Failed(e) => self.noted.note(format!(
        "meaning search is off ({e}); recall matches words only"
      )),
      // Loading (or not started): words only, nothing to report.
      _ => None,
    };
    QueryVector { vector: None, note }
  }

  fn passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    let m = self
      .loaded()
      .ok_or_else(|| anyhow!("the local model is not loaded"))?;
    Ok(m.encode(texts))
  }
}

/// Loads the local model, getting it first by `fetch`. `None`: it is
/// missing and may not be downloaded.
fn load_local(
  memory: &Path,
  spec: &ModelSpec,
  fetch: &Fetch,
) -> Result<Option<model2vec_rs::model::StaticModel>> {
  if !model_present(memory, spec) {
    match fetch {
      Fetch::Never => return Ok(None),
      Fetch::Direct => {
        fetch_model(memory, spec, &mut |_, _| {})?;
      }
      Fetch::Via(get) => {
        get()?;
        // It is downloaded elsewhere: wait for it to appear (in place
        // at once, see fetch_model_from).
        let deadline = std::time::Instant::now() + VIA_WAIT;
        while !model_present(memory, spec) {
          if std::time::Instant::now() > deadline {
            bail!(
              "the local model did not arrive; try chook memory \
                   fetch-model"
            );
          }
          std::thread::sleep(Duration::from_millis(500));
        }
      }
    }
  }
  let dir = model_dir(memory, spec);
  let model =
    model2vec_rs::model::StaticModel::from_pretrained(&dir, None, None, None)
      .with_context(|| format!("cannot load the model in {}", dir.display()))?;
  if model.dim() != spec.dims {
    bail!(
      "the model in {} has {} dimensions, not {}",
      dir.display(),
      model.dim(),
      spec.dims
    );
  }
  Ok(Some(model))
}

/// Downloads `spec` into `<memory>/models/` (nothing if it is there),
/// checking every file's size and SHA-256 before it is put in place.
/// `progress(done, total)` is told the bytes so far.
pub fn fetch_model(
  memory: &Path,
  spec: &ModelSpec,
  progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf> {
  fetch_model_from(memory, spec, MODEL_HOST, progress)
}

/// [`fetch_model`] from another host (tests).
pub fn fetch_model_from(
  memory: &Path,
  spec: &ModelSpec,
  host: &str,
  progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf> {
  let dir = model_dir(memory, spec);
  if model_present(memory, spec) {
    return Ok(dir);
  }
  super::layers::create_private_dir(&models_dir(memory))?;
  let part = models_dir(memory).join(format!("{}.partial", spec.dir));
  let _ = std::fs::remove_dir_all(&part);
  std::fs::create_dir_all(&part)?;
  let rt = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()?;
  let total = spec.total_bytes();
  let mut done = 0u64;
  rt.block_on(async {
    let http = reqwest::Client::builder()
      .connect_timeout(Duration::from_secs(20))
      .user_agent(concat!("chook/", env!("CARGO_PKG_VERSION")))
      .build()?;
    for file in spec.files {
      let url = spec.url_at(host, file);
      let mut resp = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("cannot download {url}"))?;
      if !resp.status().is_success() {
        bail!("downloading {url}: HTTP {}", resp.status());
      }
      let mut sha = Sha256::new();
      let mut bytes = 0u64;
      let path = part.join(file.name);
      let mut out = std::fs::File::create(&path)?;
      while let Some(chunk) = resp.chunk().await? {
        bytes += chunk.len() as u64;
        if bytes > file.bytes {
          bail!("{url} is larger than expected");
        }
        sha.update(&chunk);
        std::io::Write::write_all(&mut out, &chunk)?;
        done += chunk.len() as u64;
        progress(done, total);
      }
      out.sync_all()?;
      let sum: String =
        sha.finalize().iter().map(|b| format!("{b:02x}")).collect();
      if bytes != file.bytes || sum != file.sha256 {
        bail!(
          "{url} is not the expected file (SHA-256 {sum}, {bytes} bytes); \
           nothing was installed"
        );
      }
    }
    Ok(())
  })?;
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::rename(&part, &dir)?;
  Ok(dir)
}

/// One request to the provider thread: the texts, and where the answer
/// goes.
type Job = (
  Vec<String>,
  std::sync::mpsc::Sender<Result<(Vec<Vec<f32>>, Usage)>>,
);

/// Embeddings from a provider (opt-in). Requests run on a thread of its
/// own, with its own runtime and HTTP client, made on first use (after
/// the lock), so any caller can wait for them, inside a runtime or not.
pub struct ProviderEmbedder {
  provider: crate::config::Provider,
  model: String,
  dimensions: Option<u32>,
  /// The vector length, once known.
  dims: Mutex<Option<usize>>,
  usage: Mutex<Usage>,
  jobs: Mutex<Option<std::sync::mpsc::Sender<Job>>>,
  noted: Once,
  /// How long one request may take.
  timeout: Duration,
}

impl ProviderEmbedder {
  pub fn new(
    provider: crate::config::Provider,
    model: &str,
    dimensions: Option<u32>,
  ) -> ProviderEmbedder {
    ProviderEmbedder {
      provider,
      model: model.to_string(),
      dims: Mutex::new(dimensions.map(|d| d as usize)),
      dimensions,
      usage: Mutex::new(Usage::default()),
      jobs: Mutex::new(None),
      noted: Once::default(),
      timeout: Duration::from_secs(20),
    }
  }

  fn key(&self) -> String {
    let dims = self.dimensions.map(|d| format!("/{d}")).unwrap_or_default();
    format!("{}:{}{dims}", self.provider.name, self.model)
  }

  /// The channel to the provider thread, starting it on first use.
  fn sender(&self) -> Result<std::sync::mpsc::Sender<Job>> {
    let mut slot = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = slot.as_ref() {
      return Ok(tx.clone());
    }
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    let provider = self.provider.clone();
    let model = self.model.clone();
    let dimensions = self.dimensions;
    let timeout = self.timeout;
    std::thread::Builder::new()
      .name("chook-embeddings".into())
      .spawn(move || {
        let made = tokio::runtime::Builder::new_current_thread()
          .enable_all()
          .build()
          .map_err(anyhow::Error::from)
          .and_then(|rt| Ok((rt, crate::client::Client::new(&provider)?)));
        for (texts, reply) in rx {
          let answer = match &made {
            Ok((rt, client)) => rt
              .block_on(async {
                tokio::time::timeout(
                  timeout,
                  client.embeddings(&model, &texts, dimensions),
                )
                .await
              })
              .map_err(|_| anyhow!("no answer within {} s", timeout.as_secs()))
              .and_then(|r| r),
            Err(e) => Err(anyhow!("{e:#}")),
          };
          let _ = reply.send(answer);
        }
      })?;
    *slot = Some(tx.clone());
    Ok(tx)
  }

  fn call(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    let (reply, answer) = std::sync::mpsc::channel();
    self
      .sender()?
      .send((texts.to_vec(), reply))
      .map_err(|_| anyhow!("the embeddings thread stopped"))?;
    let (vectors, usage) = answer
      .recv_timeout(self.timeout + Duration::from_secs(5))
      .map_err(|_| {
        anyhow!("no answer within {} s", self.timeout.as_secs())
      })??;
    self
      .usage
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .add(usage);
    let n = vectors.first().map(Vec::len).unwrap_or(0);
    let mut dims = self.dims.lock().unwrap_or_else(|e| e.into_inner());
    match *dims {
      Some(d) if d != n && n != 0 => {
        bail!("the provider returned {n} dimensions instead of {d}")
      }
      None if n != 0 => *dims = Some(n),
      _ => {}
    }
    Ok(vectors)
  }
}

impl Embedder for ProviderEmbedder {
  fn model(&self) -> Option<VectorModel> {
    let dims = (*self.dims.lock().unwrap_or_else(|e| e.into_inner()))?;
    Some(VectorModel {
      key: self.key(),
      dims,
    })
  }

  fn ready(&self) -> bool {
    false
  }

  fn query(&self, text: &str) -> QueryVector {
    match self.call(&[text.to_string()]) {
      Ok(mut v) if !v.is_empty() => {
        self.noted.clear();
        QueryVector {
          vector: Some(v.remove(0)),
          note: None,
        }
      }
      Ok(_) => QueryVector::default(),
      Err(e) => QueryVector {
        vector: None,
        note: self.noted.note(format!(
          "meaning search failed ({e:#}); recall matched words only"
        )),
      },
    }
  }

  fn passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    self.call(texts)
  }

  fn take_usage(&self) -> Usage {
    std::mem::take(&mut *self.usage.lock().unwrap_or_else(|e| e.into_inner()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::io::{BufRead, BufReader, Read, Write};
  use std::net::TcpListener;

  /// An answer of [`serve`]: status, headers, body.
  type Answer = (u16, Vec<(&'static str, String)>, Vec<u8>);

  /// Serves `answers`, one per connection, and returns the requests it
  /// got.
  fn serve(
    answers: Vec<Answer>,
  ) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
      let mut seen = Vec::new();
      for (status, headers, body) in answers {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        let mut len = 0usize;
        loop {
          let mut line = String::new();
          reader.read_line(&mut line).unwrap();
          if let Some(v) =
            line.to_ascii_lowercase().strip_prefix("content-length:")
          {
            len = v.trim().parse().unwrap();
          }
          head.push_str(&line);
          if line == "\r\n" || line.is_empty() {
            break;
          }
        }
        let mut req_body = vec![0; len];
        reader.read_exact(&mut req_body).unwrap();
        head.push_str(&String::from_utf8_lossy(&req_body));
        seen.push(head);
        let mut out = format!(
          "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
          body.len()
        );
        for (k, v) in headers {
          out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str("\r\n");
        let mut stream = reader.into_inner();
        stream.write_all(out.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
      }
      seen
    });
    (url, handle)
  }

  fn provider(url: &str) -> crate::config::Provider {
    crate::config::Provider {
      name: "fake".into(),
      url: format!("{url}/v1"),
      key: Some("sk-test-key".into()),
      ..crate::config::Provider::default()
    }
  }

  #[test]
  fn provider_embeddings_send_the_model_and_dimensions_and_count_cost() {
    let answer = |vectors: &str| -> Vec<u8> {
      format!(
        r#"{{"data":[{vectors}],"usage":{{"prompt_tokens":7,"total_tokens":7}}}}"#
      )
      .into_bytes()
    };
    let (url, server) = serve(vec![
      (
        200,
        vec![("x-litellm-response-cost", "0.0002".into())],
        answer(
          r#"{"index":1,"embedding":[0,1,0]},{"index":0,"embedding":[1,0,0]}"#,
        ),
      ),
      (200, vec![], answer(r#"{"index":0,"embedding":[0,0,1]}"#)),
      (500, vec![], b"{\"error\":\"down\"}".to_vec()),
    ]);
    let e = ProviderEmbedder::new(provider(&url), "embed-small", Some(3));
    assert_eq!(e.model().unwrap().dims, 3);
    let v = e.passages(&["a".into(), "b".into()]).unwrap();
    // In the order of the texts, whatever order the answer has.
    assert_eq!(v, [vec![1.0, 0.0, 0.0], vec![0.0, 1.0, 0.0]]);
    let q = e.query("c");
    assert_eq!(q.vector, Some(vec![0.0, 0.0, 1.0]));
    assert!(q.note.is_none());
    // A failure: no vector, a note once, and recall goes on with words.
    let q = e.query("d");
    assert!(q.vector.is_none());
    assert!(q.note.unwrap().contains("meaning search failed"));
    let usage = e.take_usage();
    assert_eq!(usage.tokens, 14);
    assert_eq!(usage.cost, Some(0.0002));
    assert_eq!(e.take_usage(), Usage::default());
    let seen = server.join().unwrap();
    assert!(seen[0].starts_with("POST /v1/embeddings "), "{}", seen[0]);
    assert!(
      seen[0].contains("authorization: Bearer sk-test-key")
        || seen[0].contains("Authorization: Bearer sk-test-key")
    );
    assert!(seen[0].contains(r#""dimensions":3"#), "{}", seen[0]);
    assert!(seen[0].contains(r#""model":"embed-small""#), "{}", seen[0]);
    assert!(seen[0].contains(r#""input":["a","b"]"#), "{}", seen[0]);
  }

  #[test]
  fn the_model_is_installed_only_when_every_sum_matches() {
    let good = b"model bytes".to_vec();
    let sum: String = Sha256::digest(&good)
      .iter()
      .map(|b| format!("{b:02x}"))
      .collect();
    let sum: &'static str = Box::leak(sum.into_boxed_str());
    let files: &'static [ModelFile] = Box::leak(Box::new([ModelFile {
      name: "model.bin",
      bytes: good.len() as u64,
      sha256: sum,
    }]));
    let spec = ModelSpec {
      dir: "test-model",
      repo: "me/test",
      revision: "0123456789abcdef",
      dims: 2,
      files,
      licence: "MIT",
      min_similarity: 0.0,
    };
    let tmp = tempfile::tempdir().unwrap();
    // Wrong bytes: refused, nothing installed.
    let (url, server) = serve(vec![(200, vec![], b"evil bytes!".to_vec())]);
    let err =
      fetch_model_from(tmp.path(), &spec, &url, &mut |_, _| {}).unwrap_err();
    assert!(
      format!("{err:#}").contains("not the expected file"),
      "{err:#}"
    );
    assert!(!model_present(tmp.path(), &spec));
    assert!(!model_dir(tmp.path(), &spec).exists());
    let seen = server.join().unwrap();
    assert!(
      seen[0].starts_with("GET /me/test/resolve/0123456789abcdef/model.bin")
    );
    // The right bytes: installed, and not fetched again.
    let (url, server) = serve(vec![(200, vec![], good.clone())]);
    let mut progress = 0;
    fetch_model_from(tmp.path(), &spec, &url, &mut |done, _| progress = done)
      .unwrap();
    assert_eq!(progress, good.len() as u64);
    server.join().unwrap();
    assert!(model_present(tmp.path(), &spec));
    fetch_model_from(tmp.path(), &spec, "http://127.0.0.1:1", &mut |_, _| {})
      .unwrap();
    // The local model's own address is the pinned revision.
    assert!(LOCAL_MODEL.url(&LOCAL_MODEL.files[2]).starts_with(
      "https://huggingface.co/minishlab/blink-multilingual-64M-int8/resolve/\
       be9afd08023ccaee679d5a8039c05dc16e3c6d38/"
    ));
  }

  #[test]
  fn a_model_fetched_elsewhere_is_waited_for() {
    let good = b"model bytes".to_vec();
    let sum: String = Sha256::digest(&good)
      .iter()
      .map(|b| format!("{b:02x}"))
      .collect();
    let sum: &'static str = Box::leak(sum.into_boxed_str());
    let files: &'static [ModelFile] = Box::leak(Box::new([ModelFile {
      name: "model.bin",
      bytes: good.len() as u64,
      sha256: sum,
    }]));
    let spec = ModelSpec {
      dir: "test-model",
      repo: "me/test",
      revision: "0123456789abcdef",
      dims: 2,
      files,
      licence: "MIT",
      min_similarity: 0.0,
    };
    let tmp = tempfile::tempdir().unwrap();
    assert!(
      load_local(tmp.path(), &spec, &Fetch::Never)
        .unwrap()
        .is_none()
    );
    // Another process (the supervisor) puts the files in place after a
    // while; the session waits for them, then loads them.
    let (url, server) = serve(vec![(200, vec![], good)]);
    let dir = tmp.path().to_path_buf();
    let called = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&called);
    let fetch = Fetch::Via(Arc::new(move || {
      seen.store(true, Ordering::SeqCst);
      let (dir, url) = (dir.clone(), url.clone());
      std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        fetch_model_from(&dir, &spec, &url, &mut |_, _| {}).unwrap();
      });
      Ok(())
    }));
    let err = load_local(tmp.path(), &spec, &fetch).unwrap_err();
    server.join().unwrap();
    assert!(called.load(Ordering::SeqCst));
    assert!(model_present(tmp.path(), &spec));
    // The files arrived; they are just no real model.
    assert!(
      format!("{err:#}").contains("cannot load the model"),
      "{err:#}"
    );
    assert!(Fetch::Direct.possible() && !Fetch::Never.possible());
  }

  #[test]
  fn downloads_can_be_switched_off_by_the_environment() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
      move |name: &str| {
        vars
          .iter()
          .find(|(k, _)| *k == name)
          .map(|(_, v)| v.to_string())
      }
    };
    assert_eq!(auto_download_off(env(&[])), None);
    assert_eq!(auto_download_off(env(&[(NO_DOWNLOAD_ENV, "0")])), None);
    assert_eq!(auto_download_off(env(&[("CI", "false")])), None);
    assert!(auto_download_off(env(&[(NO_DOWNLOAD_ENV, "1")])).is_some());
    assert!(auto_download_off(env(&[("CI", "true")])).is_some());
  }

  #[test]
  fn a_missing_local_model_says_how_to_get_it_once() {
    let tmp = tempfile::tempdir().unwrap();
    let e = LocalEmbedder::new(tmp.path(), LOCAL_MODEL, false);
    // Not started: words only, nothing to say yet.
    assert!(e.query("x").note.is_none());
    e.start(|| {});
    for _ in 0..200 {
      if matches!(
        *e.state.lock().unwrap(),
        LocalState::Missing | LocalState::Failed(_)
      ) {
        break;
      }
      std::thread::sleep(Duration::from_millis(10));
    }
    let first = e.query("x");
    assert!(first.vector.is_none());
    assert!(first.note.unwrap().contains("chook memory fetch-model"));
    assert!(e.query("y").note.is_none());
    assert!(!e.ready());
  }
}
