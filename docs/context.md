# Long conversations

Every model has a context window: the most text one request may hold, counted in tokens (about four characters of English each). A long session fills it: every question sends the whole conversation again, with every file the model read, every tool output and every picture. chook watches how full the window is, makes the conversation smaller before it overflows, and keeps what it took out searchable, so a long session never just stops and nothing is really lost.

## How full is it

The status line under the input box shows a meter, `ctx 62%`: how much of the model's window the next request takes. It turns khaki from 60 % and coral from 80 %, where chook compacts by itself. The desktop app shows the same meter in its status line; a click on it opens the breakdown and a Compact now button.

The numbers come from the provider: every answer reports how many tokens its request had. Between answers chook estimates (about four characters a token, pictures by their size) and scales the estimate by how far the last one was off. Before the first answer the meter is chook's estimate alone.

chook knows the windows of the well-known models (Claude 1M tokens, Claude Haiku 4.5 200k, Gemini 1M, GPT-5 400k, gpt-oss 131k, Mistral and Llama 128k, ...), and `/model` lists them (`1M ctx`). For any other model, say it in the config file:

```toml
[models."my-local-model"]
context = 32768
```

Without a known window the meter shows the tokens alone (`ctx 41k`), and chook compacts only when the provider refuses a request as too long (below) or when you ask.

`/context` shows what fills the window, part by part:

```
claude-opus-5-5 · 412k of 1M tokens (41 %)

  system prompt     2.1k  █
  instructions      1.4k  █
  memory index      1.9k  █
  tools             4.6k  █
  summary           3.2k  █
  messages           61k  ███
  tool results      320k  ████████████████
  attachments        18k  █
  recalled           900  █

compacted 1 time · 214 earlier messages in the archive (1 380 passages, search by words and meaning)
compacts by itself at 80 % of the window · recall on · /compact [focus] does it now
```

## Compaction

When the next request would fill the window past the threshold (80 % unless you set another), chook compacts the conversation before it sends it, in two steps:

1. **Old outputs become a line.** Tool outputs and files from before the last few questions (four unless you set another), and larger than a few hundred tokens, are replaced by a stub such as ``[output of `read src/parser.rs` (1 204 lines, ~11k tokens) elided to save context; read_turn 42 shows it, search_conversation finds it]``. The call itself stays, so the model still knows what it did. This costs nothing: no model is asked.
2. **The older part becomes a summary**, when the stubs are not enough. The model (the same provider; `compact_model` can name a cheaper one) writes a structured summary of everything but the last two questions: the goals, the decisions, the files touched and their state, the open tasks and the next step, the important tool results, errors and how they were fixed, and what you said about how to work. The last two questions stay word for word, with their tool calls and results. Names, paths and numbers are kept exactly. When the model keeps a [task list](agent.md#the-task-list), chook adds the list as it was to the end of the summary itself (`## Your task list`), word for word rather than retold by the summarizer, so the model goes on with the same steps.

The cut never falls between a tool call and its result, and the question being answered always stays, so the request stays valid for both the Claude API and the OpenAI protocol. If the window fills in the middle of a long answer (many rounds of tool calls), the cut goes between two rounds.

A line says what happened: `compacted the conversation: 812k tokens → 96k tokens · 214 messages summarized · 9 old outputs cut down · still searchable · the prompt cache starts over once`.

`/compact` does it now, also below the threshold; `/compact the open bug in parser.rs` tells the summary what to keep in mind. In the desktop app it is the Compact now button in the meter's popover.

### Nothing is lost: the archive

Everything a compaction summarizes or cuts down is indexed in an archive that belongs to the conversation: a small muninn database next to the saved conversation (`<data dir>/conversations/<id>.archive/`), on this computer only. Questions and answers are indexed whole, long outputs in pieces of about 1,500 characters at line breaks, each with its message number.

The archive is searched like the memory: by words (BM25) and, once the local embedding model of the memory is downloaded (`chook --memory fetch-model`, 76 MB), also by meaning, so a question in other words finds the passage too. Until then it matches words. The archive uses only that local model, never a provider's embeddings: the conversation's text stays here.

Three ways back in:

- **`search_conversation(query, limit?)`**: the model searches the archive when the summary lacks a detail; it gets the best passages with their message numbers (`#42 · output of read src/parser.rs · lines 201-260`).
- **`read_turn(n, from_line?)`**: the model reads message #N in full, as it was, also an output that was cut down to a stub (in parts of about 12,000 characters).
- **Automatic recall**: before each new question after a compaction, chook searches the archive with the question itself. When passages fit it well (most of the question's words in them, or close in meaning), the best ones (at most three, at most about 1,200 tokens together, none that the request already holds) go in front of the question as "From earlier in this conversation", and a line says so: `recalled 2 passages from earlier in this conversation (#12, #40)`. `[context] auto_recall = false` switches it off.

The two tools are offered only once a conversation was compacted, so they cost nothing before. They work in every mode with tools; in `chat` mode only automatic recall works.

The summary stays what the model mainly works from; the archive is for details. Because of it the summary can be short: it keeps the message numbers of important outputs instead of the outputs.

### Prompt caching

chook keeps the system prompt and the tools byte for byte the same through a conversation, so the provider can reuse what it already processed (see [providers.md](providers.md#prompt-caching)). A compaction changes the beginning of the conversation, so the cache starts over once: the first request after it costs the full price for its input, the later ones are cached again. Compacting rarely, and only when it is needed, keeps this cheap.

The Claude API binds the model's thinking to everything before it. After a compaction chook sends the kept answers without their old thinking blocks (their text and tool calls stay), so the API does not refuse them; answers after the compaction keep theirs.

### When the provider refuses a request as too long

If a request is refused because it does not fit the window (the Claude API's `prompt is too long`, OpenAI's `context_length_exceeded`, LiteLLM's `ContextWindowExceededError`, the messages of Gemini, Mistral and vLLM servers), chook says so, compacts the conversation (more thoroughly than usual: every output but those of the question being answered may become a stub) and sends the same request again, once. If it still does not fit, the turn ends with the error and `/compact` or a new conversation (`/clear`) is the way on.

## Saved conversations

The saved conversation keeps every message as it was, and notes where it was compacted. `/resume` and `chook -c` continue with the compacted state, so the next request is as small as the last one before. The desktop app shows the whole conversation with a divider where it was summarized: "conversation summarized here · show summary". `/save` writes the whole conversation too.

Deleting a conversation's file? Delete its `.archive` folder next to it as well.

## Helpers

Every helper agent has its own conversation and compacts it by itself, with the same settings. What the main agent hears from its helpers is kept short by design: `agent_status` and `wait_agents` give each helper's task, state and final answer cut to a few thousand characters, at most 20 workspaces at a time; `agent_diff` gives the changed files and at most 48 KiB of the patch (the user sees all of it before a merge).

## Settings

```toml
[context]
auto_compact = true   # compact by itself when the window fills
threshold = 0.8       # ... past this share of the window
keep_turns = 2        # questions kept word for word after a summary
elide_after = 4       # outputs and files older than this many questions may become a stub
auto_recall = true    # add what fits a new question from the archive
compact_model = "claude-haiku-5-5"   # a cheaper model for the summaries (same provider)
```

For a model chook does not know, or to try compaction with a small window:

```toml
[models."claude-haiku-5-5"]
context = 8000
```

## How well it remembers

Measured on a synthetic session of 200 questions (800 messages, each question with a tool call reading 40 to 300 lines of code, 2.06 million characters in all), with 30 details planted in it: ports, names, numbers, decisions and preferences, said in questions, in answers, and as a single line deep inside tool outputs. The test is `measure_long_session` in `crates/chook-core/src/context/tests.rs`.

**Size.** chook's estimate of the prompt before compacting: 527,576 tokens. After compacting (the outputs of all but the last questions cut down to stubs, everything but the last two questions summarized), with Claude Haiku 5.5 writing the summary: 6,710 tokens, 1.3 % of before. The summary was 2,363 characters; writing it cost $0.005. 2,038 passages went to the archive.

**Finding a detail again** (no model involved; the 30 questions, each asking for one planted detail):

| | words (BM25) | words and meaning |
| --- | --- | --- |
| the right message first | 28 / 30 | 28 / 30 |
| among the first 3 | 29 / 30 | 29 / 30 |
| among the first 5 | 30 / 30 | 29 / 30 |
| automatic recall sends it | 30 / 30 | 29 / 30 |
| ... with "Answer in one short line." after the question | 27 / 30 | 26 / 30 |
| asked in other words (10, two in German), among the first 3 | 6 / 10 | 6 / 10 |
| recall for 10 questions about nothing in the session | 0 / 10 | 0 / 10 |
| recall for 5 questions in the session's words about things it never said | 4 / 5 | 4 / 5 |
| one search | 2 ms | 70 ms |

The questions that use the session's words but ask about something it never said (the port of the *production* database, when only the staging one was mentioned) get the nearest passage sent along; the model then sees that only the staging port is known. Meaning search found nothing more on this session: its passages are long and mostly code, where one planted line is lost in a passage's meaning. It weighs 0.3 against words 0.7 (the memory's 0.7 for meaning lost first places here).

**Answering** (Claude Haiku 5.5, live, the same 30 questions after the compaction above, each asked on its own):

| | right |
| --- | --- |
| (a) the summary only | 20 / 30 |
| (b) the summary and `search_conversation` / `read_turn` | 26 / 30 |
| (c) those and automatic recall | 28 / 30 |

The summary kept the details said in questions and answers; those only inside tool outputs are what the archive brings back. The 30 questions cost about $0.04 per row. A first run without telling the model plainly that the conversation, not the project, is where to look gave 22 and 23 of 30: it searched the project's files instead; the summary's first line and the tool's description now say so.

### Over repeated compactions

A really long session is compacted again and again, each new summary written from the previous one and the turns since. Measured on a second synthetic session: 60 turns with the same 30 details, then seven phases of 20 turns about other code (billing), the first three with two more details each. After the first phase and after each later one, chook compacted (Claude Haiku 5.5 writing the summary) and every detail planted in the summarized part was asked on its own (right / wrong / "don't know"; the model was asked to say so rather than guess):

| compaction | details asked | summary (characters) | summary only | summary, tools and recall |
| --- | --- | --- | --- | --- |
| 1 | 30 | 4,039 | 21 / 0 / 9 | 29 / 0 / 1 |
| 2 | 32 | 2,800 | 21 / 0 / 11 | 30 / 0 / 2 |
| 3 | 34 | 3,002 | 23 / 0 / 11 | 33 / 0 / 1 |
| 4 | 36 | 3,323 | 24 / 0 / 12 | 34 / 0 / 2 |
| 5 | 36 | 3,349 | 24 / 0 / 12 | 35 / 0 / 1 |
| 6 | 36 | 4,062 | 24 / 0 / 12 | 34 / 0 / 2 |
| 7 | 36 | 4,321 | 24 / 0 / 12 | 34 / 0 / 2 |
| 8 | 36 | 4,250 | 24 / 0 / 12 | 34 / 0 / 2 |

- With the summary alone, a third of the details is gone: 9 at the first compaction (mostly those that were only a line inside a tool output, which the summary cannot keep), 2 more at the second, 1 at the fourth, then none. The summary stays about the same size (3 to 4 thousand characters) instead of growing or shrinking away, and what it keeps it keeps exactly: the summaries never carried a detail with a changed value, and no answer was confidently wrong. Lost details were dropped whole, and the model said it did not know.
- With the archive, 34 of 36 are answered after eight compactions, as after the first. The two it misses are asked in words the session does not use ("licence" for `LICENSE_SERVER`, "schema version" for `schema_version = 41` among many lines with "schema").
- The archive itself does not get worse as it grows: after each compaction, the right message for every detail planted so far was among the first five search results (36 of 36 at the end, with 2,082 passages from eight compactions), and first for 34 of 36. That part needs no model; it is `measure_repeated_compactions` in `crates/chook-core/src/context/tests.rs`.
- The live part is `scripts/measure/compaction-decay.py`; this run cost $0.71. It was run with chook's own config file, so automatic recall could not be switched off separately; tools without recall were measured once, in the table above (26 of 30).

## Later: across conversations

The archive is built so that it can grow beyond one conversation: a project-wide "conversation history" that past sessions are searched in, opt-in, would be one more archive whose passages also name their conversation, searched the same way. It is not there yet.
