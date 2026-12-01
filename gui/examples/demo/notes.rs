//! The demo's memory: a few hand-written notes and a couple of thousand
//! made from word lists, so the memory view shows the size it is built
//! for. The same notes in every recording. `memory/list` is answered
//! here as the engine does: filtered, sorted, a page at a time, with the
//! counts of the filters.

use chook_protocol::{MemoryListParams, MemoryReminderFilter, MemorySort};
use serde_json::{Value, json};

/// The helper's workspace, the source of its layer's notes.
const WORKSPACE: &str = "coop-docs";
/// How many notes are made besides the hand-written ones.
const MADE: usize = 2404;
/// The layers in the engine's order: agent, project, global, helper.
const LAYERS: [&str; 4] = ["a", "p", "g", "d"];

/// One note: what `memory/list` shows of it, its text, what it is about
/// and the notes it links to.
pub struct Note {
  pub fact: Value,
  pub body: String,
  pub about: Vec<String>,
  pub links: Vec<String>,
}

impl Note {
  pub fn name(&self) -> &str {
    self.fact["name"].as_str().unwrap_or_default()
  }

  fn layer(&self) -> &str {
    self.fact["layer"].as_str().unwrap_or_default()
  }

  fn text(&self, field: &str) -> &str {
    self.fact[field].as_str().unwrap_or_default()
  }

  fn number(&self, field: &str) -> u64 {
    self.fact[field].as_u64().unwrap_or_default()
  }

  /// An open reminder (not marked done).
  fn open(&self) -> bool {
    self.fact["kind"] == "reminder" && self.fact["reminder"]["done"].is_null()
  }

  /// An open reminder that comes up now.
  fn due(&self) -> bool {
    self.open() && self.fact["reminder"]["trigger"] == "session"
  }
}

/// The label of layer `id`.
pub fn layer_label(id: &str) -> &'static str {
  match id {
    "a" => "agent main",
    "p" => "project coop",
    "d" => "agent docs",
    _ => "global",
  }
}

/// A note's fields as `memory/list` has them.
pub fn fact_json(
  name: &str,
  kind: &str,
  layer: &str,
  imp: u8,
  desc: &str,
) -> Value {
  let region = match layer {
    "a" | "d" => "agent",
    "p" => "project",
    _ => "global",
  };
  let source = if layer == "d" { WORKSPACE } else { "main" };
  json!({"name": name, "kind": kind, "region": region, "layer": layer,
         "region_label": layer_label(layer), "description": desc,
         "importance": imp, "source": source,
         "created": "2026-11-20T09:00:00Z",
         "updated": "2026-11-28T08:40:00Z", "use_count": 4,
         "superseded": false})
}

fn written(fact: Value, body: &str, about: &[&str], links: &[&str]) -> Note {
  Note {
    fact,
    body: body.to_string(),
    about: about.iter().map(|s| s.to_string()).collect(),
    links: links.iter().map(|s| s.to_string()).collect(),
  }
}

/// The notes chook keeps in the demo: the hand-written ones first.
pub fn all() -> Vec<Note> {
  let mut corn = fact_json(
    "buy-corn",
    "reminder",
    "p",
    1,
    "Buy more corn before the weekend",
  );
  corn["reminder"] = json!({"trigger": "session", "when": "next session"});
  let mut notes = vec![
    written(
      fact_json(
        "run-tests-first",
        "feedback",
        "a",
        2,
        "Run the tests before saying something works",
      ),
      "`cargo test` in api, `npm test` in web.",
      &["tool:cargo"],
      &["test-hens"],
    ),
    written(
      corn,
      "The feeder runs dry on Sundays.",
      &["topic:feeder"],
      &[],
    ),
    written(
      fact_json(
        "local-days",
        "feedback",
        "p",
        3,
        "Egg dates are the hen's local day, never UTC",
      ),
      "An egg laid at 00:30 belongs to the day it was laid, in the \
       hen's own time zone. `eggs_today` compares `laid` with that \
       day, never with a UTC date.\n\nDecided on the team board \
       (#1); see [[test-hens]] for the fixtures that check it.",
      &["file:api/src/eggs.rs", "topic:time"],
      &["test-hens", "egg-log-time-zone"],
    ),
    written(
      fact_json(
        "one-pun",
        "user",
        "p",
        2,
        "Exactly one chicken pun per answer",
      ),
      "One pun is *eggs*-actly right; two is a fowl.",
      &["topic:style"],
      &[],
    ),
    written(
      fact_json(
        "test-hens",
        "reference",
        "p",
        1,
        "Test hens: Henrietta, Mabel and Nugget",
      ),
      "Fixtures live in `api/tests/hens.rs`. Nugget lays nothing on \
       purpose: she is the zero case.",
      &["file:api/tests/hens.rs"],
      &["local-days"],
    ),
    written(
      fact_json(
        "docs-style",
        "feedback",
        "d",
        1,
        "Doc comments say what, not how",
      ),
      "Learned while documenting eggs_today.",
      &["topic:style"],
      &[],
    ),
    written(
      fact_json(
        "short-answers",
        "user",
        "g",
        3,
        "Short answers without preamble",
      ),
      "No preamble, no summary of what was just said.",
      &["topic:style"],
      &[],
    ),
    written(
      fact_json("no-unwrap", "feedback", "g", 2, "No unwrap outside tests"),
      "Use `?` and `anyhow::Context` in library code.",
      &["topic:errors"],
      &[],
    ),
  ];
  notes.extend(made());
  for n in &mut notes {
    n.fact["links"] = json!(n.links.len());
  }
  notes
}

const SUBJECTS: [&str; 44] = [
  "henrietta",
  "mabel",
  "nugget",
  "coop door",
  "feeder",
  "water trough",
  "egg log",
  "nest box",
  "roost",
  "heat lamp",
  "fox alarm",
  "corn store",
  "grit bowl",
  "egg scale",
  "run fence",
  "dust bath",
  "perch",
  "incubator",
  "brooder",
  "chick feed",
  "layer pellets",
  "molt season",
  "sunrise timer",
  "daylight sensor",
  "egg candler",
  "weather station",
  "api",
  "web client",
  "ci pipeline",
  "release script",
  "database",
  "backup job",
  "config file",
  "log rotation",
  "hen registry",
  "egg export",
  "dashboard",
  "alert mailer",
  "sensor bus",
  "door motor",
  "price list",
  "vet visits",
  "flock report",
  "visitor log",
];

const ASPECTS: [&str; 56] = [
  "schedule",
  "tests",
  "naming",
  "units",
  "time zone",
  "edge cases",
  "logging",
  "error messages",
  "settings",
  "docs",
  "build",
  "deploy",
  "retries",
  "limits",
  "defaults",
  "cache",
  "migrations",
  "permissions",
  "alerts",
  "export",
  "import",
  "rounding",
  "sorting",
  "paging",
  "search",
  "colours",
  "icons",
  "translations",
  "accessibility",
  "battery",
  "calibration",
  "firmware",
  "wiring",
  "maintenance",
  "cleaning",
  "history",
  "backups",
  "metrics",
  "owners",
  "review",
  "versioning",
  "timeouts",
  "warnings",
  "fixtures",
  "benchmarks",
  "layout",
  "printing",
  "privacy",
  "shortcuts",
  "startup",
  "shutdown",
  "holidays",
  "weekends",
  "winter mode",
  "summer mode",
  "night mode",
];

/// What a note of each kind says, `{}` the subject and its aspect.
const SAYS: [(&str, &[&str]); 6] = [
  (
    "feedback",
    &[
      "Check the {} before saying it works",
      "Ask before changing the {}",
      "Keep the {} short and plain",
      "The {} uses the hen's local time",
      "Never guess the {}: read it from the config",
    ],
  ),
  (
    "user",
    &[
      "Likes the {} explained in one line",
      "Reads diffs of the {} on a phone",
      "Wants the {} in German and English",
    ],
  ),
  (
    "project",
    &[
      "The {} was settled in the November review",
      "The {} must stay backwards compatible",
      "The {} waits for the new coop in spring",
      "Only the farm owner changes the {}",
    ],
  ),
  (
    "reference",
    &[
      "Where the {} lives: api/src, then the module of that name",
      "The {} is described in docs/coop.md",
      "Fixtures for the {} are in api/tests",
    ],
  ),
  (
    "note",
    &[
      "The {} took two tries to get right",
      "Measured: the {} takes about 40 ms",
      "The {} broke once after a power cut",
    ],
  ),
  (
    "reminder",
    &[
      "Look at the {} again after the release",
      "Tidy up the {} before winter",
    ],
  ),
];

/// A pseudo-random number in `0..1` from `state`, the same every time.
fn random(state: &mut u64) -> f64 {
  *state = state
    .wrapping_mul(6364136223846793005)
    .wrapping_add(1442695040888963407);
  (*state >> 33) as f64 / (1u64 << 31) as f64
}

/// Picks from `weights` (they add up to 1).
fn pick(state: &mut u64, weights: &[f64]) -> usize {
  let mut r = random(state);
  for (i, w) in weights.iter().enumerate() {
    if r < *w {
      return i;
    }
    r -= w;
  }
  weights.len() - 1
}

fn slug(s: &str) -> String {
  s.replace(' ', "-")
}

/// A date `days` before the recording's day, 2026-11-28, at `hour`.
fn date(days: i64, hour: u32) -> String {
  // Days of the months from March to November 2026.
  const MONTHS: [(u32, i64); 9] = [
    (3, 31),
    (4, 30),
    (5, 31),
    (6, 30),
    (7, 31),
    (8, 31),
    (9, 30),
    (10, 31),
    (11, 30),
  ];
  // Counted from 2026-03-01.
  let mut day = 272 - days.clamp(0, 272);
  for (month, len) in MONTHS {
    if day < len {
      return format!("2026-{month:02}-{:02}T{hour:02}:15:00Z", day + 1);
    }
    day -= len;
  }
  format!("2026-11-28T{hour:02}:15:00Z")
}

/// The notes made from the word lists.
fn made() -> Vec<Note> {
  let mut rng = 23;
  let mut out = Vec::with_capacity(MADE);
  for i in 0..MADE {
    let subject = SUBJECTS[i % SUBJECTS.len()];
    let aspect = ASPECTS[(i / SUBJECTS.len()) % ASPECTS.len()];
    let what = format!("{subject} {aspect}");
    let layer = LAYERS[pick(&mut rng, &[0.08, 0.62, 0.26, 0.04])];
    let (kind, says) =
      SAYS[pick(&mut rng, &[0.3, 0.12, 0.22, 0.16, 0.14, 0.06])];
    let text = says[(random(&mut rng) * says.len() as f64) as usize];
    let desc = text.replace("{}", &what);
    let imp = pick(&mut rng, &[0.3, 0.42, 0.2, 0.08]) as u8;
    let mut fact = fact_json(&slug(&what), kind, layer, imp, &desc);
    // Older notes are many, a few changed this week; none after the
    // hand-written ones.
    let age = (random(&mut rng).powf(1.6) * 270.0) as i64 + 1;
    let created = age + (random(&mut rng) * 40.0) as i64;
    let hour = 7 + (random(&mut rng) * 12.0) as u32;
    fact["updated"] = json!(date(age, hour));
    fact["created"] = json!(date(created, hour));
    fact["use_count"] = json!((random(&mut rng).powi(2) * 60.0) as u64);
    let links = (random(&mut rng).powi(2) * 6.0) as u32;
    if kind == "reminder" {
      fact["reminder"] = if random(&mut rng) < 0.3 {
        json!({"trigger": "session", "when": "next session"})
      } else {
        json!({"trigger": "date:2026-12-14", "when": "on 2026-12-14"})
      };
    }
    let link_to: Vec<String> = (0..links)
      .map(|k| {
        let j = (i + 1 + k as usize * 97) % MADE;
        let s = SUBJECTS[j % SUBJECTS.len()];
        let a = ASPECTS[(j / SUBJECTS.len()) % ASPECTS.len()];
        slug(&format!("{s} {a}"))
      })
      .collect();
    let topic = if i % SUBJECTS.len() >= 26 {
      format!("file:api/src/{}.rs", subject.replace(' ', "_"))
    } else {
      format!("topic:{}", subject.split(' ').next().unwrap_or(subject))
    };
    let body = format!(
      "{desc}.\n\nNoted while working on the {subject}; the {aspect} \
       came up in the conversation of {}.",
      &date(age, hour)[..10]
    );
    out.push(Note {
      fact,
      body,
      about: vec![topic],
      links: link_to,
    });
  }
  out
}

/// The notes in a layer.
pub fn count(notes: &[Note], layer: &str) -> usize {
  notes.iter().filter(|n| n.layer() == layer).count()
}

/// The layers as `memory/list` names them, with their counts.
pub fn regions(notes: &[Note]) -> Value {
  json!([
    {"kind": "agent", "label": "agent main", "facts": count(notes, "a"),
     "writable": true, "id": "a"},
    {"kind": "project", "label": "project coop",
     "facts": count(notes, "p"), "writable": true, "id": "p"},
    {"kind": "global", "label": "global", "facts": count(notes, "g"),
     "writable": true, "id": "g"},
    {"kind": "agent", "label": "agent docs", "facts": count(notes, "d"),
     "writable": false, "id": "d", "helper": true}])
}

/// Whether `n` passes the filters of `q` other than the layer.
fn passes(n: &Note, q: &MemoryListParams) -> bool {
  let kind = n.text("kind");
  if !q.kinds.is_empty()
    && !q
      .kinds
      .iter()
      .any(|k| serde_json::to_value(k).ok().as_ref() == Some(&json!(kind)))
  {
    return false;
  }
  if let Some(min) = q.min_importance
    && n.number("importance") < min as u64
  {
    return false;
  }
  match q.reminders {
    Some(MemoryReminderFilter::Open) if !n.open() => return false,
    Some(MemoryReminderFilter::Due) if !n.due() => return false,
    Some(MemoryReminderFilter::Done) if kind != "reminder" || n.open() => {
      return false;
    }
    _ => {}
  }
  if let Some(days) = q.changed_days
    && n.text("updated") < date(days as i64, 0).as_str()
  {
    return false;
  }
  if let Some(about) = &q.about
    && !n.about.contains(about)
  {
    return false;
  }
  if let Some(words) = &q.query {
    let words = words.to_lowercase();
    let hay = format!("{} {}", n.name(), n.text("description")).to_lowercase();
    if !words.split_whitespace().all(|w| hay.contains(w)) {
      return false;
    }
  }
  true
}

/// `memory/list`: the notes `q` asks for, a page of them with `limit`.
pub fn list(notes: &[Note], params: &Value) -> Value {
  let q: MemoryListParams =
    serde_json::from_value(params.clone()).expect("memory/list params");
  let in_layer = |n: &Note| q.layer.as_deref().is_none_or(|l| n.layer() == l);
  let mut hits: Vec<&Note> = notes
    .iter()
    .filter(|n| in_layer(n) && passes(n, &q))
    .collect();
  let rank = |n: &Note| LAYERS.iter().position(|l| *l == n.layer());
  let sort = q.sort.unwrap_or_default();
  hits.sort_by(|a, b| {
    let by = match sort {
      MemorySort::Layer | MemorySort::Rank => rank(a).cmp(&rank(b)),
      MemorySort::Name => std::cmp::Ordering::Equal,
      MemorySort::Kind => a.text("kind").cmp(b.text("kind")),
      MemorySort::Importance => {
        a.number("importance").cmp(&b.number("importance"))
      }
      MemorySort::Updated => a.text("updated").cmp(b.text("updated")),
      MemorySort::Created => a.text("created").cmp(b.text("created")),
      MemorySort::Used => a.number("use_count").cmp(&b.number("use_count")),
      MemorySort::Links => a.number("links").cmp(&b.number("links")),
    };
    by.then_with(|| a.name().cmp(b.name()))
  });
  if q.desc {
    hits.reverse();
  }
  let total = hits.len();
  let mut out = json!({"regions": regions(notes), "enabled": true});
  match q.limit {
    Some(limit) => {
      let from = (q.offset.unwrap_or_default() as usize).min(total);
      let to = (from + limit as usize).min(total);
      out["facts"] =
        json!(hits[from..to].iter().map(|n| &n.fact).collect::<Vec<_>>());
      out["total"] = json!(total);
      out["offset"] = json!(from);
    }
    None => {
      out["facts"] = json!(hits.iter().map(|n| &n.fact).collect::<Vec<_>>());
      out["reminders"] = json!(
        hits
          .iter()
          .filter(|n| n.open())
          .map(|n| &n.fact)
          .collect::<Vec<_>>()
      );
    }
  }
  if q.facets {
    out["facets"] = facets(notes, &q);
  }
  out
}

/// The counts beside the filters: the layers of every note, the rest of
/// the layer asked for.
fn facets(notes: &[Note], q: &MemoryListParams) -> Value {
  let layers: Vec<Value> = LAYERS
    .iter()
    .map(
      |l| json!({"key": l, "label": layer_label(l), "count": count(notes, l)}),
    )
    .collect();
  let mine: Vec<&Note> = notes
    .iter()
    .filter(|n| q.layer.as_deref().is_none_or(|l| n.layer() == l))
    .collect();
  let mut kinds: Vec<Value> = Vec::new();
  for (kind, _) in SAYS {
    let n = mine.iter().filter(|n| n.text("kind") == kind).count();
    if n > 0 {
      kinds.push(json!({"key": kind, "label": kind, "count": n}));
    }
  }
  let importance: Vec<usize> = (0..4)
    .map(|i| mine.iter().filter(|n| n.number("importance") == i).count())
    .collect();
  let week = date(7, 0);
  let mut about: Vec<(String, usize)> = Vec::new();
  for n in &mine {
    for a in &n.about {
      match about.iter_mut().find(|(k, _)| k == a) {
        Some((_, c)) => *c += 1,
        None => about.push((a.clone(), 1)),
      }
    }
  }
  about.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
  about.truncate(30);
  let about: Vec<Value> = about
    .into_iter()
    .map(|(key, count)| {
      let label = key.split_once(':').map_or(key.as_str(), |(_, l)| l);
      json!({"label": label, "key": key, "count": count})
    })
    .collect();
  json!({
    "total": notes.len(), "layers": layers, "kinds": kinds,
    "importance": importance,
    "open_reminders": mine.iter().filter(|n| n.open()).count(),
    "due_reminders": mine.iter().filter(|n| n.due()).count(),
    "changed_week":
      mine.iter().filter(|n| n.text("updated") >= week.as_str()).count(),
    "about": about})
}

/// `memory/layers`: each layer with its size.
pub fn layers(notes: &[Note]) -> Value {
  let layer = |id: &str, kind: &str| {
    let n = count(notes, id);
    json!({"id": id, "kind": kind, "label": layer_label(id), "facts": n,
           "bytes": n * 412, "oldest": "2026-03-02T09:00:00Z",
           "newest": "2026-11-27T17:30:00Z", "vectors": n,
           "missing_vectors": 0, "writable": id != "d",
           "helper": id == "d",
           "open_reminders": notes.iter()
             .filter(|x| x.layer() == id && x.open()).count()})
  };
  json!({"layers": [layer("a", "agent"), layer("p", "project"),
                    layer("g", "global"), layer("d", "agent")],
         "meaning": {"mode": "local", "ready": true}})
}

/// `memory/get`: one note with its text and links.
pub fn details(notes: &[Note], name: &str) -> Value {
  let n = notes
    .iter()
    .find(|n| n.name() == name)
    .unwrap_or_else(|| &notes[0]);
  let links_out: Vec<Value> = n
    .links
    .iter()
    .map(|l| json!({"rel": "relates", "name": l}))
    .collect();
  let links_in: Vec<Value> = notes
    .iter()
    .filter(|o| o.links.iter().any(|l| l == n.name()))
    .take(4)
    .map(|o| json!({"rel": "relates", "name": o.name()}))
    .collect();
  json!({"fact": n.fact, "body": n.body, "links_out": links_out,
         "links_in": links_in, "about": n.about})
}
