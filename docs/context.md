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

The archive is searched like the memory: by words (BM25) and, once the local embedding model of the memory is downloaded (`chook --memory fetch-model`, 76 MB), also by meaning, so a question in other words finds the passage too. Until then it matches words. The archive uses only that local model, never a provider's embeddings: the conversation's text stays here. The archive, the [large documents](documents.md) and the conversation history below share one way of storing and searching passages; each keeps the tuning that was measured for it (for the archive: meaning weighs 0.3 against words, English word endings are ignored).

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

Conversations are stored as files in the `conversations` folder of chook's data folder: `~/.local/share/chook/conversations/` on Linux, `~/Library/Application Support/chook/conversations/` on macOS, `%APPDATA%\chook\conversations\` on Windows (`CHOOK_DATA_DIR` moves the data folder). They stay on your computer.

The saved conversation keeps every message as it was, and notes where it was compacted. `/resume` and `chook -c` continue with the compacted state, so the next request is as small as the last one before. The desktop app shows the whole conversation with a divider where it was summarized: "conversation summarized here · show summary". The terminal chat shows it too, its most recent part first (scroll up for the rest, see [tui.md](tui.md#scrolling-searching-and-copying)), with the summary at the place where it took over (`── earlier part summarised ──`) and the compaction's own line where it happened. `/save` writes the whole conversation too.

`chook sessions rm ID` (or `/sessions rm ID` in the chat, after a question) deletes a saved conversation with everything that belongs to it: its archive, its [documents](documents.md#keeping-documents), its passages in the conversation history and its [checkpoints](agent.md#undoing-changes-checkpoints) (its task list is part of the conversation's file). `chook sessions list` (or `/sessions`) lists them. A conversation's file deleted by hand takes its archive with it too: chook removes archives without a conversation when it next starts.

## Searching earlier conversations

The archive is about one conversation. Switched on, the **conversation history** makes earlier conversations of the same project searchable from a new one: what you decided last week, the port you looked up yesterday, the error you fixed in another session.

```toml
[context]
history = "project"     # "off" (the default), "project" or "all" (every project's)
history_recall = false  # also add what fits each question from earlier conversations
history_turns = "all"   # "all" (the default) or "archived": only what compactions summarized
```

When a conversation ends (you start or resume another one, or chook stops), its messages go into the history of its project: questions and answers whole, long outputs in pieces, as in the archive. What a compaction archives goes in at once. A conversation that changed is taken in again, message by message. When the history is switched on, the conversations saved in the project folder before (the newest 200) are taken in too, in the background. A project is recognised as for the memory and the documents: by the address of its `origin` remote, else by its folder.

- **`search_history(query, limit?)`**: the model searches the earlier conversations when you refer to something discussed before. Each passage names its conversation, its date and the message: `"Set up the staging database" (2026-11-10, 2026-11-10_10-00-00) #5 · user · lines 1-1`.
- **`read_turn(n, conversation)`**: reads message #N of that earlier conversation in full.
- **Automatic recall** (with `history_recall = true`): before each question, the passages of earlier conversations that fit it well go in front of it as "From earlier conversations", after those of the archive and within the same budget; a line says so: `recalled 1 passage from earlier conversations ("Set up the staging database" #5)`.
- In the terminal, `/history search WORDS` shows what the history finds; in the desktop app, the field of the conversations list (the history button in the header) searches titles and, with the history on, what was said; Enter or a click resumes the conversation.

With `history = "all"` the model and the search see the conversations of every project; each still goes into the history of its own project. The current conversation is never among the results: its earlier part is what `search_conversation` is for.

Privacy:

- **It stays on this computer.** The history lives in `conversation-history/` in chook's data folder (`~/.local/share/chook/conversation-history/` on Linux), one small database per project, readable only by you. Search and the local model run here; the model sees only the passages it is given.
- It is off by default, and off with `--no-memory` or `[memory] enabled = false`, in chat mode (no file tools) and for helper agents.
- Deleting a conversation (`chook sessions rm`, `/sessions rm`, `session/delete`, or its file by hand) removes its passages from the history.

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
history = "off"       # search earlier conversations: "project" or "all"
history_recall = false   # automatic recall also from earlier conversations
history_turns = "all"    # what goes into the history: "all" or "archived"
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

### Across conversations

Measured on five synthetic earlier conversations of 30 questions each, every one about one subject (a staging database, a flaky test, a release checklist, a billing export, a slow search page; 1,352 passages in the history), with four details planted in each: in a question, in an answer, or as a single line inside a tool output. In a new conversation each of the 20 details was asked for on its own. The test is `measure_history` in `crates/chook-core/src/context/history/tests.rs`; no model answers, it measures what search and automatic recall find.

| | words (BM25) | words and meaning |
| --- | --- | --- |
| the right conversation first | 19 / 20 | 19 / 20 |
| ... among the first 5 | 20 / 20 | 20 / 20 |
| the right message first | 15 / 20 | 15 / 20 |
| ... among the first 5 | 18 / 20 | 17 / 20 |
| automatic recall sends it | 17 / 20 | 15 / 20 |
| recall for 5 questions about nothing in the history | 0 / 5 | 0 / 5 |

The right conversation is always among the first five; where the right message is not, another message of the same conversation is, and `read_turn` gets the model there. As in the archive, meaning adds nothing on this material and costs a little: the passages are long and full of code.

### The same numbers after sharing the retrieval layer

The archive and the documents used to store and search their passages each in their own way; now they share one ([documents.md](documents.md#finding-passages)). The numbers of this page did not change: `measure_long_session` and `measure_repeated_compactions` gave the same counts, passage for passage, before and after (with the local model: words 28, 29, 30 of 30 first, among 3, among 5, recall 30 of 30; words and meaning 28, 29, 29, recall 29; after eight compactions 34 first and 36 among 5 of 36). `archive_results_match_the_golden_file` checks on every build that search and automatic recall still give exactly what they gave before, and `an_archive_stored_before_still_works` that an archive written by the earlier code is searched with the same results and can be written to.
