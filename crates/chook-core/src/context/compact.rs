//! A compaction: elide old tool outputs and files, and when that is not
//! enough, have the model summarize the older part of the conversation.

use anyhow::{Result, bail};
use chrono::Local;

use super::archive::{self, Archive};
use super::{Settings, conversation_tokens, elidable, summary_end};
use crate::chat::Turn;
use crate::client::{Client, Event as Chunk, Message, Options};
use crate::events::Interrupt;
use crate::store::{CompactReason, Compaction, Conversation};

/// What one compaction asks for.
pub struct Job<'a> {
  pub reason: CompactReason,
  /// What `/compact` should keep in mind.
  pub focus: Option<String>,
  pub settings: &'a Settings,
  /// The session's model (the window is its window).
  pub model: &'a str,
  /// The model that writes the summary.
  pub summarizer: &'a str,
  pub window: Option<u64>,
  /// Tokens of the system prompt and the tools, which no compaction
  /// changes.
  pub fixed: u64,
  pub archive: Option<&'a Archive>,
  /// How far chook's estimates are off by the provider's last count
  /// (see [`super::Reported::ratio`]), for the sizes it reports.
  pub scale: f64,
  /// Called before the summary is asked for (which takes a moment; the
  /// stubs alone take none).
  pub started: &'a (dyn Fn() + Send + Sync),
  /// Called after each summary request with its tokens and cost (a long
  /// conversation is summarized in several).
  pub counted: Option<&'a (dyn Fn(&Turn) + Send + Sync)>,
}

/// What a compaction did.
#[derive(Debug, Clone)]
pub struct Outcome {
  pub compaction: Compaction,
  /// Messages the summary stands for now (newly summarized).
  pub summarized: usize,
  /// Messages newly elided.
  pub elided: usize,
  /// Passages written to the archive.
  pub archived: usize,
  /// The summary request: tokens and cost.
  pub usage: Option<Turn>,
  /// Something the user should know (the summary failed, so only stubs).
  pub note: Option<String>,
}

/// Characters of one message in the summarizer's transcript; tool
/// outputs get fewer, the archive keeps them whole.
const MESSAGE_CHARS: usize = 6_000;
const OUTPUT_CHARS: usize = 1_500;
/// An automatic summary is written only for at least this many tokens.
const MIN_SUMMARIZED: u64 = 600;

/// The instructions for the summarizer.
pub const SUMMARY_SYSTEM: &str = "You write the working summary of a \
  conversation between a user and an AI assistant (often working on the \
  files of a project with tools), so that the assistant can go on with \
  the summary in place of the conversation. Write it for the assistant, \
  in the language of the conversation. Answer only with the summary; do \
  not call tools and do not continue the conversation.";

/// The request that has `summarizer` write the summary of `transcript`
/// (on top of `previous`, the summary of what came before it).
pub fn summary_request(
  previous: Option<&str>,
  transcript: &str,
  focus: Option<&str>,
  archived: bool,
) -> Vec<Message> {
  let mut text = String::new();
  if let Some(p) = previous {
    text.push_str(
      "The summary of the conversation before the part below (fold it \
       into yours; keep what still matters):\n<previous_summary>\n",
    );
    text.push_str(p.trim());
    text.push_str("\n</previous_summary>\n\n");
  }
  text.push_str("<conversation>\n");
  text.push_str(transcript.trim_end());
  text.push_str("\n</conversation>\n\n");
  text.push_str(
    "Write the summary with these sections (leave one out when there is \
     nothing for it):\n\
     ## Goals\nWhat the user wants overall, and the task in progress.\n\
     ## Decisions\nWhat was decided, and why where it matters.\n\
     ## Files\nEvery file touched or looked at that matters: its path \
     and its state now (created, changed how, still to change).\n\
     ## Open tasks\nWhat is not done yet, and the very next step.\n\
     ## Important results\nTool results the work depends on: test \
     outcomes, numbers, versions, names, commands that worked.\n\
     ## Errors and fixes\nWhat went wrong and how it was fixed (or not \
     yet).\n\
     ## User preferences\nWhat the user asked for about how to work: \
     style, things to do or avoid, said in this conversation.\n\n\
     Keep names, paths, numbers and identifiers exactly as written. Be \
     brief: bullet points, no long quotes of code or output.",
  );
  if archived {
    text.push_str(
      " The full conversation stays searchable for the assistant \
       (search_conversation, read_turn by message number #N), so leave \
       out details it can look up, but keep the message numbers of \
       important outputs (e.g. \"test output: #42\").",
    );
  }
  if let Some(f) = focus.map(str::trim).filter(|f| !f.is_empty()) {
    text.push_str(&format!(
      "\n\nThe user asked the summary to keep this in mind: {f}"
    ));
  }
  vec![
    Message::new("system", SUMMARY_SYSTEM),
    Message::new("user", text),
  ]
}

fn clip(text: &str, max: usize) -> String {
  match text.char_indices().nth(max) {
    Some((i, _)) => {
      let rest = text[i..].lines().count();
      format!("{}\n[… {rest} more lines, archived]", &text[..i])
    }
    None => text.to_string(),
  }
}

/// Messages `from..to` as the summarizer reads them, one block each.
pub fn transcript(conv: &Conversation, from: usize, to: usize) -> String {
  let elided: &[usize] = conv
    .compaction()
    .map(|c| c.elided.as_slice())
    .unwrap_or(&[]);
  let mut out = String::new();
  for i in from..to.min(conv.messages.len()) {
    let e = if elided.contains(&i) {
      conv.elided(i)
    } else {
      conv.messages[i].clone()
    };
    let n = i + 1;
    let (who, body) = match e.role.as_str() {
      "tool" => {
        let call = archive::call_of(conv, &e).unwrap_or_default();
        (format!("result of {call}"), clip(&e.content, OUTPUT_CHARS))
      }
      role => {
        let mut body = clip(&e.content, MESSAGE_CHARS);
        for a in &e.attachments {
          body.push_str(&format!("\n[attached: {}]", a.describe()));
        }
        for c in e.tool_calls.iter().flatten() {
          body.push_str(&format!(
            "\n[calls {}]",
            crate::agent::describe(c, None)
          ));
        }
        (role.to_string(), body)
      }
    };
    out.push_str(&format!("### #{n} {who}\n{}\n\n", body.trim_end()));
  }
  out
}

/// Asks `model` for a summary and collects it without showing it.
async fn ask_summary(
  client: &Client,
  model: &str,
  request: &[Message],
  interrupt: &Interrupt,
) -> Result<(String, Turn)> {
  let started = std::time::Instant::now();
  let opts = Options {
    effort: crate::effort::Effort::clamp(
      crate::effort::Effort::Low,
      &crate::models::info(model).levels,
    ),
    ..Options::default()
  };
  let mut turn = Turn::default();
  let call = client.chat(model, request, None, &opts);
  tokio::pin!(call);
  let mut stream = tokio::select! {
    r = &mut call => r?,
    _ = interrupt.wait() => bail!("stopped"),
  };
  loop {
    let chunk = tokio::select! {
      c = stream.next() => c?,
      _ = interrupt.wait() => bail!("stopped"),
    };
    match chunk {
      None => break,
      Some(Chunk::Content(t)) => turn.content.push_str(&t),
      Some(Chunk::Usage {
        prompt,
        completion,
        cost,
        cache_read,
        cache_write,
      }) => {
        turn.prompt_tokens = Some(prompt);
        turn.completion_tokens = Some(completion);
        turn.cost = cost;
        turn.cache_read = Some(cache_read);
        turn.cache_write = Some(cache_write);
      }
      Some(_) => {}
    }
  }
  turn.elapsed = started.elapsed();
  let text = turn.content.trim().to_string();
  if text.is_empty() {
    bail!("the model wrote an empty summary");
  }
  Ok((text, turn))
}

/// Makes the conversation smaller for later requests as `job` asks, or
/// returns None when there is nothing to do. The messages stay as they
/// are; a new [`Compaction`] is appended.
pub async fn compact(
  job: &Job<'_>,
  conv: &mut Conversation,
  client: &Client,
  interrupt: &Interrupt,
) -> Result<Option<Outcome>> {
  let s = job.settings;
  let scaled = |n: u64| (n as f64 * job.scale).round() as u64;
  let before = scaled(job.fixed + conversation_tokens(conv, job.model));
  let len = conv.messages.len();
  let previous = conv.compaction().cloned();
  let prev_upto = previous.as_ref().map(|c| c.upto).unwrap_or(0);
  // First the cheap step: stubs for old, large outputs and files. A
  // request the provider refused gets everything elidable but the last
  // question's own.
  let (after, min) = match job.reason {
    CompactReason::Overflow => (1, s.elide_min_tokens / 2),
    _ => (s.elide_after, s.elide_min_tokens),
  };
  let new_elided = elidable(conv, job.model, after, min);
  let mut next = Compaction {
    upto: prev_upto,
    at: len,
    summary: previous.as_ref().and_then(|c| c.summary.clone()),
    elided: previous
      .as_ref()
      .map(|c| c.elided.clone())
      .unwrap_or_default(),
    reason: job.reason,
    created: Local::now(),
    model: previous.as_ref().and_then(|c| c.model.clone()),
    focus: job.focus.clone(),
    tokens_before: before,
    tokens_after: before,
    archived: previous.as_ref().is_some_and(|c| c.archived),
    tasks: conv.tasks.clone(),
  };
  next.elided.extend(&new_elided);
  next.elided.sort_unstable();
  next.elided.dedup();
  // What the stubs alone come to.
  let mut trial = conv.clone();
  trial.compactions.push(next.clone());
  let elided_tokens =
    scaled(job.fixed + conversation_tokens(&trial, job.model));
  let summarize = match (job.reason, job.window) {
    (CompactReason::Auto, Some(w)) => {
      elided_tokens as f64 > w as f64 * s.threshold * 0.75
    }
    (CompactReason::Auto, None) => false,
    _ => true,
  };
  let tail_budget = job
    .window
    .map(|w| (w as f64 * 0.3) as u64)
    .unwrap_or(60_000)
    .saturating_sub(job.fixed / 2);
  let end = if summarize {
    summary_end(&trial, job.model, s.keep_turns, tail_budget)
  } else {
    None
  };
  // A summary of next to nothing is not worth a request (unless asked
  // for).
  let end = end.filter(|&end| {
    job.reason != CompactReason::Auto
      || (prev_upto..end)
        .map(|i| super::entry_tokens(&trial.messages[i], job.model))
        .sum::<u64>()
        >= MIN_SUMMARIZED
  });
  // The archive gets everything that leaves the request.
  let mut archived = 0;
  if let Some(a) = job.archive {
    let mut which: Vec<usize> = (prev_upto..end.unwrap_or(prev_upto))
      .chain(new_elided.iter().copied())
      .collect();
    which.sort_unstable();
    which.dedup();
    match a.index(conv, &which) {
      Ok(n) => {
        archived = n;
        next.archived = true;
      }
      Err(e) => {
        let e = format!("{e:#}");
        crate::trace::event(|| format!("context: the archive failed: {e}"));
      }
    }
  }
  let mut usage = None;
  let mut note = None;
  let mut summarized = 0;
  if let Some(end) = end {
    (job.started)();
    let text = transcript(&trial, prev_upto, end);
    match summarize_text(job, &next, &text, client, interrupt).await {
      Ok((summary, turn)) => {
        summarized = end - prev_upto;
        next.upto = end;
        next.summary = Some(summary);
        next.model = Some(job.summarizer.to_string());
        next.elided.retain(|&i| i >= end);
        usage = Some(turn);
      }
      Err(e) if e.to_string() == "stopped" => return Err(e),
      Err(e) => {
        note = Some(format!(
          "the summary failed ({e:#}); only old outputs were cut down"
        ));
      }
    }
  }
  if summarized == 0 && new_elided.is_empty() {
    return match note {
      Some(n) => bail!("{n}"),
      None => Ok(None),
    };
  }
  conv.compactions.push(next);
  let after = scaled(job.fixed + conversation_tokens(conv, job.model));
  if let Some(c) = conv.compactions.last_mut() {
    c.tokens_after = after;
  }
  Ok(Some(Outcome {
    compaction: conv.compactions.last().cloned().expect("just pushed"),
    summarized,
    elided: new_elided.len(),
    archived,
    usage,
    note,
  }))
}

/// Most characters of transcript in one summary request; a longer one is
/// summarized in parts, each on top of the summary so far.
fn part_chars(window: Option<u64>) -> usize {
  let tokens = window.unwrap_or(64_000).min(400_000) / 2;
  (tokens as usize).saturating_mul(4).max(8_000)
}

async fn summarize_text(
  job: &Job<'_>,
  next: &Compaction,
  transcript: &str,
  client: &Client,
  interrupt: &Interrupt,
) -> Result<(String, Turn)> {
  let window = crate::models::info(job.summarizer).context.or(job.window);
  let max = part_chars(window);
  let mut parts: Vec<String> = Vec::new();
  let mut part = String::new();
  for block in transcript.split_inclusive("\n\n### #") {
    if part.len() + block.len() > max && !part.is_empty() {
      parts.push(std::mem::take(&mut part));
    }
    part.push_str(block);
  }
  if !part.is_empty() {
    parts.push(part);
  }
  let mut summary = next.summary.clone();
  let mut total: Option<Turn> = None;
  for p in parts {
    let request = summary_request(
      summary.as_deref(),
      &p,
      job.focus.as_deref(),
      next.archived || job.archive.is_some(),
    );
    let (text, turn) =
      ask_summary(client, job.summarizer, &request, interrupt).await?;
    if let Some(counted) = job.counted {
      counted(&turn);
    }
    summary = Some(text);
    match &mut total {
      Some(t) => t.add(&turn),
      None => total = Some(turn),
    }
  }
  match summary {
    Some(s) => Ok((s, total.unwrap_or_default())),
    None => bail!("nothing to summarize"),
  }
}
