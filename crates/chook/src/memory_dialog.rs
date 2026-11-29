//! `/memory`: what chook remembers, in the footer's list like `/model`
//! and `/permissions`. Open reminders come first; then browse the facts
//! by layer, search them (recall, with the reasons each fact was found),
//! look at one fact with its links, and forget it, move it to the project
//! or to global, change its importance, or mark a reminder done. Everything goes through the engine's `memory_*` methods, the
//! same ones `chook serve` offers as `memory/*`.

use anstyle::{Effects, Style};
use anyhow::Result;
use chook_core::engine::Engine;
use chook_protocol::{
  MemoryFact, MemoryFactDetails, MemoryListParams, MemoryRecallParams,
  MemoryRegion, MemoryRegionKind, MemoryUpdateParams,
};

use crate::chat::stdout_colors;
use crate::tui::{Item, Picker};
use crate::ui;

const DIM: Style = Style::new().effects(Effects::DIMMED);
const BOLD: Style = Style::new().effects(Effects::BOLD);
/// Results of a search in the list.
const RECALL_LIMIT: u32 = 20;
const SEARCH: &str = "search";
const REMINDERS: &str = "reminders";

/// Shows a picker and returns the id chosen; `None` for Esc (or without an
/// input box).
pub type Pick<'a> = dyn FnMut(Picker) -> Option<Result<Option<String>>> + 'a;

/// Where the dialog is.
enum View {
  Regions,
  Reminders,
  Region(MemoryRegionKind),
  Search(String),
  Fact {
    name: String,
    reasons: Vec<String>,
    back: Box<View>,
  },
}

/// `/memory [WORDS]`: the dialog, starting with a search for `words` when
/// given. `pick` is `None` without an input box: the list (or the search's
/// results) is printed instead.
pub fn run(engine: &Engine, words: Option<String>, pick: Option<&mut Pick>) {
  let Some(pick) = pick else {
    return print_plain(engine, words.as_deref());
  };
  let mut view = match words {
    Some(w) => View::Search(w),
    None => View::Regions,
  };
  loop {
    let next = match step(engine, view, pick) {
      Ok(Some(next)) => next,
      Ok(None) => return,
      Err(e) => {
        warn(&format!("{e:#}"));
        return;
      }
    };
    view = next;
  }
}

/// One screen of the dialog; the next one, or `None` to close.
fn step(engine: &Engine, view: View, pick: &mut Pick) -> Result<Option<View>> {
  match view {
    View::Regions => regions(engine, pick),
    View::Reminders => reminders(engine, pick),
    View::Region(kind) => region(engine, kind, pick),
    View::Search(query) => search(engine, query, pick),
    View::Fact {
      name,
      reasons,
      back,
    } => fact(engine, &name, &reasons, *back, pick),
  }
}

fn chosen(answer: Option<Result<Option<String>>>) -> Result<Option<String>> {
  match answer {
    None | Some(Ok(None)) => Ok(None),
    Some(Ok(Some(id))) => Ok(Some(id)),
    Some(Err(e)) => Err(e),
  }
}

/// The first screen: the regions with their counts, and the search.
fn regions(engine: &Engine, pick: &mut Pick) -> Result<Option<View>> {
  let list = engine.memory_list(MemoryListParams::default())?;
  if !list.enabled {
    note(&format!(
      "the memory is off{}",
      list.off.map(|w| format!(" ({w})")).unwrap_or_default()
    ));
    return Ok(None);
  }
  let mut items = Vec::new();
  if !list.reminders.is_empty() {
    let n = list.reminders.len();
    items.push(
      Item::new(
        "open reminders",
        &format!("{n} thing{} to do", if n == 1 { "" } else { "s" }),
      )
      .with_id(REMINDERS),
    );
  }
  items.push(
    Item::new(
      SEARCH,
      "find facts by words, meaning or a file name (recall)",
    )
    .with_id(SEARCH),
  );
  for r in &list.regions {
    items.push(region_item(r));
  }
  let total: u64 = list.regions.iter().map(|r| r.facts).sum();
  let mut picker = Picker::new(
    &format!("Memory · {total} fact{}", if total == 1 { "" } else { "s" }),
    "regions",
    None,
  );
  picker.label = Some("Enter: open · Esc closes".to_string());
  picker.set_items(items);
  picker.current = None;
  let Some(id) = chosen(pick(picker))? else {
    return Ok(None);
  };
  if id == SEARCH {
    return ask_search(pick);
  }
  if id == REMINDERS {
    return Ok(Some(View::Reminders));
  }
  Ok(
    list
      .regions
      .iter()
      .find(|r| region_id(r) == id)
      .map(|r| View::Region(r.kind)),
  )
}

fn region_id(r: &MemoryRegion) -> String {
  format!("region:{}", r.label)
}

fn region_item(r: &MemoryRegion) -> Item {
  let about = format!(
    "{} fact{}{}",
    r.facts,
    if r.facts == 1 { "" } else { "s" },
    if r.writable { "" } else { " · read-only here" }
  );
  Item::new(&r.label, &about).with_id(&region_id(r))
}

/// The open reminders, with when each comes up.
fn reminders(engine: &Engine, pick: &mut Pick) -> Result<Option<View>> {
  let list = engine.memory_list(MemoryListParams::default())?;
  if list.reminders.is_empty() {
    note("no open reminders");
    return Ok(Some(View::Regions));
  }
  let items: Vec<Item> =
    list.reminders.iter().map(|f| fact_item(f, true)).collect();
  let mut picker = Picker::new("Memory · open reminders", "reminders", None);
  picker.label = Some("Enter: look at it · Esc back".to_string());
  picker.set_items(items);
  picker.current = None;
  Ok(Some(match chosen(pick(picker))? {
    Some(id) => View::Fact {
      name: id,
      reasons: Vec::new(),
      back: Box::new(View::Reminders),
    },
    None => View::Regions,
  }))
}

/// The words to search for: typed into an empty list.
fn ask_search(pick: &mut Pick) -> Result<Option<View>> {
  let mut picker = Picker::new("Search the memory", "words", None);
  picker.custom = true;
  picker.label =
    Some("type words or a file name · Enter searches · Esc back".to_string());
  picker.set_items(Vec::new());
  match chosen(pick(picker))? {
    Some(words) => Ok(Some(View::Search(words))),
    None => Ok(Some(View::Regions)),
  }
}

/// A fact's row: its name, kind, importance and description.
fn fact_item(f: &MemoryFact, region: bool) -> Item {
  let mut about = format!("{:?} · ", f.kind).to_lowercase();
  about.push_str(&"★".repeat(f.importance as usize));
  if f.importance > 0 {
    about.push(' ');
  }
  if region {
    about.push_str(&format!("{} · ", f.region_label));
  }
  if let Some(r) = &f.reminder {
    match (&r.done, &r.when) {
      (Some(_), _) => about.push_str("done · "),
      (None, Some(when)) => about.push_str(&format!("{when} · ")),
      (None, None) => {}
    }
  }
  about.push_str(&f.description);
  if f.superseded {
    about.push_str(" (superseded)");
  }
  Item::new(&f.name, &about)
    .with_id(&fact_ref(f))
    .with_search(&f.description)
}

/// `region/name`: unique even when a name is in several regions.
fn fact_ref(f: &MemoryFact) -> String {
  let kind = format!("{:?}", f.region).to_lowercase();
  format!("{kind}/{}", f.name)
}

/// The facts of one region.
fn region(
  engine: &Engine,
  kind: MemoryRegionKind,
  pick: &mut Pick,
) -> Result<Option<View>> {
  let list = engine.memory_list(MemoryListParams {
    region: Some(kind),
    layer: None,
    superseded: true,
  })?;
  let label = list
    .regions
    .iter()
    .find(|r| r.kind == kind)
    .map(|r| r.label.clone())
    .unwrap_or_else(|| format!("{kind:?}").to_lowercase());
  if list.facts.is_empty() {
    note(&format!("nothing remembered in {label} yet"));
    return Ok(Some(View::Regions));
  }
  let items: Vec<Item> =
    list.facts.iter().map(|f| fact_item(f, false)).collect();
  let mut picker = Picker::new(&format!("Memory · {label}"), "facts", None);
  picker.label =
    Some("type to filter · Enter: look at it · Esc back".to_string());
  picker.set_items(items);
  picker.current = None;
  Ok(Some(match chosen(pick(picker))? {
    Some(id) => View::Fact {
      name: id,
      reasons: Vec::new(),
      back: Box::new(View::Region(kind)),
    },
    None => View::Regions,
  }))
}

/// The facts recall finds for `query`, with why.
fn search(
  engine: &Engine,
  query: String,
  pick: &mut Pick,
) -> Result<Option<View>> {
  let found = engine.memory_recall(MemoryRecallParams {
    query: query.clone(),
    region: None,
    limit: Some(RECALL_LIMIT),
    kind: None,
  })?;
  if found.results.is_empty() {
    note(&format!("nothing in the memory matches “{query}”"));
    return Ok(Some(View::Regions));
  }
  let items: Vec<Item> = found
    .results
    .iter()
    .map(|r| {
      let mut item = fact_item(&r.fact, true);
      item.about = format!("{} · why: {}", item.about, r.reasons.join("; "));
      item
    })
    .collect();
  let mut picker = Picker::new(&format!("Memory · “{query}”"), "results", None);
  picker.label = Some("Enter: look at it · Esc back".to_string());
  picker.set_items(items);
  picker.current = None;
  let Some(id) = chosen(pick(picker))? else {
    return Ok(Some(View::Regions));
  };
  let reasons = found
    .results
    .iter()
    .find(|r| fact_ref(&r.fact) == id)
    .map(|r| r.reasons.clone())
    .unwrap_or_default();
  Ok(Some(View::Fact {
    name: id,
    reasons,
    back: Box::new(View::Search(query)),
  }))
}

/// One fact: printed in full, then what to do with it.
fn fact(
  engine: &Engine,
  name: &str,
  reasons: &[String],
  back: View,
  pick: &mut Pick,
) -> Result<Option<View>> {
  let d = engine.memory_get(name)?;
  print_details(&d, reasons);
  let list = engine.memory_list(MemoryListParams {
    region: Some(MemoryRegionKind::Agent),
    layer: None,
    superseded: false,
  })?;
  let writable = |kind: MemoryRegionKind| {
    list.regions.iter().any(|r| r.kind == kind && r.writable)
  };
  let f = &d.fact;
  let mut items = Vec::new();
  if writable(f.region) {
    if let Some(r) = &f.reminder {
      if r.done.is_none() {
        items.push(Item::new("done", "mark it done").with_id("done:true"));
      } else {
        items.push(
          Item::new("open again", "not done after all").with_id("done:false"),
        );
      }
    }
    items
      .push(Item::new("forget", "delete it with its links").with_id("forget"));
    for (to, about) in [
      (MemoryRegionKind::Project, "keep it for this project"),
      (MemoryRegionKind::Global, "keep it for every project"),
    ] {
      if to != f.region && writable(to) {
        let id = format!("promote:{to:?}").to_lowercase();
        let name = format!("move to {to:?}").to_lowercase();
        items.push(Item::new(&name, about).with_id(&id));
      }
    }
    for (level, about) in [
      (0, "trivia"),
      (1, "normal"),
      (2, "important"),
      (3, "must never be forgotten"),
    ] {
      let mark = if level == f.importance { " (now)" } else { "" };
      items.push(
        Item::new(&format!("importance {level}"), &format!("{about}{mark}"))
          .with_id(&format!("importance:{level}")),
      );
    }
  } else {
    note(&format!("{} is read-only in this session", f.region_label));
  }
  items.push(Item::new("back", "").with_id("back"));
  let mut picker = Picker::new(&format!("[{}]", f.name), "actions", None);
  picker.label = Some("Enter: do it · Esc back".to_string());
  picker.set_items(items);
  picker.current = None;
  let reference = fact_ref(f);
  let again = |back: View| View::Fact {
    name: reference.clone(),
    reasons: reasons.to_vec(),
    back: Box::new(back),
  };
  let Some(id) = chosen(pick(picker))? else {
    return Ok(Some(back));
  };
  match id.as_str() {
    "forget" => {
      let question =
        format!("forget [{}] ({})? [y/N]: ", f.name, f.region_label);
      match tokio::task::block_in_place(|| crate::approval::confirm(&question))
      {
        Some(true) => {
          engine.memory_forget(&reference)?;
          note(&format!("forgot [{}]", f.name));
          Ok(Some(back))
        }
        Some(false) => Ok(Some(again(back))),
        None => {
          warn("there is no terminal to confirm on");
          Ok(Some(again(back)))
        }
      }
    }
    promote if promote.starts_with("promote:") => {
      let to = if promote.ends_with("global") {
        MemoryRegionKind::Global
      } else {
        MemoryRegionKind::Project
      };
      let moved = engine.memory_promote(&reference, to)?;
      note(&format!(
        "moved [{}] to {}",
        f.name, moved.fact.region_label
      ));
      Ok(Some(View::Fact {
        name: fact_ref(&moved.fact),
        reasons: reasons.to_vec(),
        back: Box::new(back),
      }))
    }
    level if level.starts_with("importance:") => {
      let importance = level.trim_start_matches("importance:").parse().ok();
      engine.memory_update(MemoryUpdateParams {
        name: reference.clone(),
        description: None,
        body: None,
        kind: None,
        importance,
        done: None,
      })?;
      note(&format!(
        "[{}] now has importance {}",
        f.name,
        importance.unwrap_or(f.importance)
      ));
      Ok(Some(again(back)))
    }
    done if done.starts_with("done:") => {
      let done = done.ends_with("true");
      engine.memory_update(MemoryUpdateParams {
        name: reference.clone(),
        description: None,
        body: None,
        kind: None,
        importance: None,
        done: Some(done),
      })?;
      note(&format!(
        "[{}] {}",
        f.name,
        if done { "is done" } else { "is open again" }
      ));
      Ok(Some(again(back)))
    }
    _ => Ok(Some(back)),
  }
}

/// A fact in full, into the chat's output.
fn print_details(d: &MemoryFactDetails, reasons: &[String]) {
  let colors = stdout_colors();
  let f = &d.fact;
  let head = format!("[{}]", f.name);
  let meta = format!(
    "{} · {} · importance {} · updated {} · by {}",
    format!("{:?}", f.kind).to_lowercase(),
    f.region_label,
    f.importance,
    f.updated.get(..10).unwrap_or(&f.updated),
    f.source
  );
  let mut text = format!(
    "{} {}\n{}\n",
    ui::paint(BOLD, &head, colors),
    ui::paint(DIM, &meta, colors),
    f.description
  );
  if let Some(r) = &f.reminder {
    let state = match &r.done {
      Some(done) => format!("done {}", done.get(..10).unwrap_or(done)),
      None => "open".to_string(),
    };
    let when = r.when.clone().unwrap_or_else(|| "any time".to_string());
    text.push_str(&format!("reminder · {state} · comes up {when}\n"));
  }
  if let Some(new) = &d.superseded_by {
    text.push_str(&format!("superseded by [{new}]"));
    if let Some(why) = &d.superseded_reason {
      text.push_str(&format!(": {why}"));
    }
    text.push('\n');
  }
  if !d.body.is_empty() {
    text.push('\n');
    text.push_str(&d.body);
    text.push_str("\n\n");
  }
  let links = |list: &[chook_protocol::MemoryLink]| -> String {
    let parts: Vec<String> = list
      .iter()
      .map(|l| format!("{} [{}]", l.rel, l.name))
      .collect();
    parts.join("; ")
  };
  let mut more = Vec::new();
  if !d.links_out.is_empty() {
    more.push(format!("links: {}", links(&d.links_out)));
  }
  if !d.links_in.is_empty() {
    more.push(format!("linked from: {}", links(&d.links_in)));
  }
  if !d.about.is_empty() {
    more.push(format!("about: {}", d.about.join(", ")));
  }
  if !d.dangling.is_empty() {
    let names: Vec<String> =
      d.dangling.iter().map(|n| format!("[{n}]")).collect();
    more.push(format!("links to missing memories: {}", names.join(", ")));
  }
  if !reasons.is_empty() {
    more.push(format!("found because: {}", reasons.join("; ")));
  }
  if f.use_count > 0 {
    more.push(format!(
      "used {} time{}",
      f.use_count,
      if f.use_count == 1 { "" } else { "s" }
    ));
  }
  for line in more {
    text.push_str(&ui::paint(DIM, &line, colors));
    text.push('\n');
  }
  ui::print_text(text.trim_end(), "  ");
}

/// Without an input box: the regions and facts, or a search's results, as
/// plain lines.
fn print_plain(engine: &Engine, words: Option<&str>) {
  let result: Result<()> = (|| {
    match words {
      Some(query) => {
        let found = engine.memory_recall(MemoryRecallParams {
          query: query.to_string(),
          region: None,
          limit: Some(RECALL_LIMIT),
          kind: None,
        })?;
        if found.results.is_empty() {
          note(&format!("nothing in the memory matches “{query}”"));
        }
        for r in &found.results {
          let item = fact_item(&r.fact, true);
          ui::print_text(
            &format!(
              "{}  {} · why: {}",
              item.name,
              item.about,
              r.reasons.join("; ")
            ),
            "    ",
          );
        }
      }
      None => {
        let list = engine.memory_list(MemoryListParams::default())?;
        if !list.enabled {
          note(&format!(
            "the memory is off{}",
            list.off.map(|w| format!(" ({w})")).unwrap_or_default()
          ));
          return Ok(());
        }
        if !list.reminders.is_empty() {
          ui::print_text("open reminders", "");
          for f in &list.reminders {
            let item = fact_item(f, true);
            ui::print_text(&format!("  {}  {}", item.name, item.about), "    ");
          }
        }
        for r in &list.regions {
          ui::print_text(
            &format!("{} · {}", r.label, region_item(r).about),
            "",
          );
          for f in list.facts.iter().filter(|f| f.region == r.kind) {
            let item = fact_item(f, false);
            ui::print_text(&format!("  {}  {}", item.name, item.about), "    ");
          }
        }
        if let Some(path) = list.path {
          note(&format!("stored in {path}"));
        }
      }
    }
    Ok(())
  })();
  if let Err(e) = result {
    warn(&format!("{e:#}"));
  }
}

fn note(text: &str) {
  ui::eline(DIM, text);
}

fn warn(text: &str) {
  ui::eline(crate::theme::current().diff_removed, text);
}
