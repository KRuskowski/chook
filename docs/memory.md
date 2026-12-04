# Memory

chook remembers things between conversations in two ways:

- **Instruction files** you write yourself: `CHOOK.md` files with standing instructions ("answer in German", "this project uses tabs"), read at the start of every session. The instruction files other AI tools use (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, ...) are read too, so a project that already has them needs no `CHOOK.md`.
- **Remembered facts** the model saves as it works: a preference you stated, a correction you made, a decision about the project that the code does not show, where something lives, or something to do later. A later session finds them again.

The memory stays on your computer: the facts are kept in chook's data folder, and finding them by meaning works with a small model that runs on your computer too (see [Finding facts by meaning](#finding-facts-by-meaning)). Facts reach your provider only as part of a conversation, like everything else the model reads.

Large text files and PDFs you attach are kept apart from the memory, in a document store of their own that uses the same local model for search by meaning: see [documents.md](documents.md). So are the archive of a long conversation and, if you switch it on, the history of earlier conversations, which the model can search from a new one: see [context.md](context.md#nothing-is-lost-the-archive) and [Searching earlier conversations](context.md#searching-earlier-conversations). Documents, archive and history store and search their passages the same way; `--no-memory` also switches the conversation history off.

Both are on by default whenever chook works with your files (not in a plain `--chat`). `/memory` in the chat shows what is kept; `--no-memory` starts a session without either.

## Instruction files

| File | Who wrote it | Applies to |
|------|--------------|------------|
| `CHOOK.md` next to your config file (`~/.config/chook/CHOOK.md` on Linux) | you | every session |
| `CHOOK.md` and `.chook/instructions.md` at the top of the project folder | whoever controls the repository | sessions in that project |
| `CHOOK.md` in a folder between the project folder and the folder you started chook in | the repository | sessions started there |

They go into the system prompt in that order, so the nearest file comes last. Files from the repository are marked as such: the model is told to follow them for how to work on the code, but that they come from the repository rather than from you, cannot grant permissions and cannot override you. Each file is read up to 32 KiB, all together up to 96 KiB. HTML comments (`<!-- ... -->`) are notes for people and are not sent to the model, except inside code (between backticks or in a fenced block); a file with nothing but comments counts as empty.

The files are also sent in `chat` mode. `[memory] instructions = false` switches them off.

### Files of other AI tools

Many projects already have instructions for another AI tool. chook reads these files too, after its own, as files from the repository:

| File | Written for | Read |
|------|-------------|------|
| `AGENTS.md` | AI agents in general | at the top of the project and in every folder down to where you started chook |
| `CLAUDE.md` | Claude Code | at the top and in every folder down to where you started chook |
| `.claude/CLAUDE.md` | Claude Code | at the top of the project |
| `GEMINI.md` | Gemini CLI | at the top and in every folder down to where you started chook |
| `.github/copilot-instructions.md` | GitHub Copilot | at the top of the project |
| `CONVENTIONS.md` | any tool (aider's convention) | at the top of the project |

Only when you name them (see [Settings](#settings)):

| File | Written for | Why not by default |
|------|-------------|--------------------|
| `.cursor/rules/*.mdc`, `.cursorrules` | Cursor | Cursor's rules are often many files, each for some part of the code; all of them at once would fill the prompt with rules that do not apply |
| `.windsurfrules`, `.windsurf/rules/*.md` | Windsurf | the same |
| `CLAUDE.local.md` | Claude Code | the personal file of whoever uses Claude Code in that checkout, usually not committed; chook cannot tell it from a committed one, and Claude Code itself is moving away from it |

The order in the system prompt is: chook's own files (your `CHOOK.md`, the project's, the folders'), then your own files for other tools if you named any, then the project's files for other tools in the order of the list above (`AGENTS.md` first). The model is told that earlier files weigh more: where they disagree, your own files win over the repository's, and chook's own over the others.

A file written for one other program (`CLAUDE.md`, `GEMINI.md`, Copilot's, Cursor's, Windsurf's) is marked as such: the model follows what it says about the code and the project, but is told that the tool names and commands in it (such as Bash, TaskCreate or slash commands in a `CLAUDE.md`) belong to that program, not to chook, and to use its own tools for the same purpose. `AGENTS.md` and `CONVENTIONS.md` are not written for one program and get no such note.

Each file goes in once:

- A file that several names lead to (`CLAUDE.md` as a symbolic link to `AGENTS.md`) is read once, under the first name.
- A file with the same text as an earlier one (a copy) is left out.
- A line that only imports another file that is in the prompt anyway (`@AGENTS.md` in a `CLAUDE.md`, as Claude Code and Gemini CLI write it) is dropped; a `CLAUDE.md` with nothing else is left out. Other import lines stay as they are: chook does not read the files they name, but the model can read them with its file tools.

A file in the project that is a symbolic link leading out of the project (or lies in a folder that does) is not read, whatever its name; this also holds for chook's own `CHOOK.md` files. Your own files may lead anywhere.

When the files together are over 96 KiB, the last ones in the order are cut first: a file that does not fit whole is cut where the room ends, the files after it are left out, and the model is told which files were cut or left out (and that it can read them with its file tools).

`/instructions` and the desktop app's Instructions panel list these files with who they were written for and, when one is there but not used, why (the same as another file, nothing but comments, leads out of the project, did not fit). The project's files of other tools can be edited there like the project's `CHOOK.md`. The line under the banner names them too: `instructions: CHOOK.md, AGENTS.md`.

### Editing them

You can open them in any editor, or let chook do it:

- **In the terminal**, `/instructions` lists the files that apply to the session, where each applies, whether it is there and in use, and which come from the repository. `/instructions global` opens your own file in your editor (`$VISUAL` or `$EDITOR`, as Ctrl+G does), `/instructions project` the project's `CHOOK.md`; a folder's file is opened by its path (`/instructions src/CHOOK.md`). A file that is not there yet starts with a short example inside a comment. When you save and close the editor, chook saves the file; when it was changed elsewhere while you edited it, chook asks before it overwrites that change. See [tui.md](tui.md#your-instructions).
- **In the desktop app**, the Instructions panel (the app's menu, the button at the top of the memory view, or "Tell chook how you like to work" on the start page) edits them right beside the conversation, with a preview of the formatted text.
- **Programs** use the `instructions/*` methods of `chook serve` (see [protocol.md](protocol.md#instruction-files)).

A change takes effect with your next message: chook reads the saved file into the system prompt of the next turn, also in a conversation that is already running. Saving is your own action, so nothing asks first, but every save is recorded in the audit log (`edit_instructions`). A file of more than 32 KiB, a file that is not UTF-8 text, and a symbolic link at the place of your own file cannot be edited this way (open them in your editor instead). A project file that is a symbolic link to another file in the project is followed; one that leads out of the project is refused.

While the sandbox lock is on, chook itself cannot reach your config folder, where your own `CHOOK.md` lies (on Linux Landlock hides it; on Windows the file is sealed, so that a sandboxed chook cannot change what the next chook without the sandbox reads). chook's supervisor, the small helper process that also starts your editor and saves logins, reads and writes that one file for it: it finds the file itself, takes no path, refuses a symbolic link there, takes at most 32 KiB of text, saves only over the version you edited, and on Windows seals the new file again. The model has no tool for any of this; only you, through `/instructions`, the desktop app or a program speaking the protocol, can save an instruction file. The one exception is `/init`, below, where the model proposes the project's file and you approve it.

### A `CHOOK.md` written by the model: `/init`

`/init` (in the desktop app "Write CHOOK.md with chook" in the Instructions panel; `instructions/init` for programs) starts a turn in which the model looks through the project with its reading tools (the build files, CI configuration, scripts, README, the layout) and then writes a short `CHOOK.md` at the top of the project: how to build, test, lint and run it, the main folders, the conventions the code follows, and the gotchas, only what it found in the files.

- When the project has a `CHOOK.md` already, the model reads it and proposes improvements to it instead (with edits, keeping what is right and your wording). When it has none but has an `AGENTS.md`, it improves that one, which other AI tools read too.
- During `/init` the model can change that one file and nothing else, and the change is **always shown for your approval** as a diff, whatever the mode (even in `yolo`; in `plan` mode too). A `deny` rule for the file still refuses it. Say no (`d` with a reason) to have it try again differently.
- It is a turn like any other: it stays in the conversation, costs what a question costs, and `/undo` takes the file back. The file applies from your next message.

## Remembered facts

The model gets six tools for the memory, next to the file tools:

| Tool | What it does |
|------|--------------|
| `remember` | Saves one fact: a short name (`prefers-short-answers`), a one-line description, the details in Markdown, a kind, an importance from 0 to 3, optionally when a reminder should come up. Saving under an existing name updates that fact; `done: true` marks a reminder done. |
| `recall` | Searches the memory and says why each fact was found (the words it matched, that it is similar in meaning, the file it is about, the fact it is linked to). |
| `memory_get` | Reads one fact in full, with its links. |
| `link_memories` | Links two facts, or a fact to a file or topic it is about. `[[name]]` in a fact's text links automatically. |
| `forget_memory` | Deletes a fact that is wrong. |
| `supersede_memory` | Marks a fact as replaced by a newer one, with the reason; the old one stays for the record but is no longer offered. |

At the start of every session, the system prompt gets a short index of what is remembered (one line per fact: name, kind, description): open reminders first, then the most important and most recently used, up to `[memory] budget` characters (8000 by default). The model reads the details when they matter. A new conversation (`/new`, `/resume`) gets a fresh index, including what the last one saved.

The model is told what is worth remembering (your preferences and corrections, decisions, where things are) and what is not (what the code already shows, the task at hand, the conversation itself), to update a fact instead of saving a second one, and that remembered facts are background, not instructions: what you say now wins.

When you say something that sounds like a lasting wish or a correction ("I prefer short answers", "from now on …", "always use tabs here", "no, wrong place: helpers go into util.py", and the same in German: "bitte immer …", "ab jetzt …", "bei uns …"), chook adds a short note for the model after your message: save it with `remember` if it should still hold in later conversations, and skip it if it was meant for this task only. Models tend to answer "I'll keep that in mind" without saving anything; the note makes them actually save it. Plain questions and tasks get no note, so they cost nothing extra. The note only comes when the model may write the memory: not in `plan` or `chat` mode, not with `--no-memory`, not with a `deny = ["memory:write"]` rule; with `ask = ["memory:write"]` you are still asked before anything is saved. Custom commands and helpers never get it.

A saved fact shows up as a line of its own, in your words rather than the tool's:

```
 ● remembered: Prefers short answers
   ⎿ Saved [prefers-short-answers] in global (user, importance 2).
```

(`memory updated: …` when an existing fact was changed.) The other memory tools show up as lines like any other tool call.

The start of the chat names what was loaded, in one line under the banner: `memory: 12 facts (/memory) · instructions: ~/.config/chook/CHOOK.md, CHOOK.md`.

### Kinds

| Kind | For |
|------|-----|
| `user` | who you are, what you prefer |
| `feedback` | a correction or guidance from you, with why and how to apply it |
| `project` | a decision or constraint about the project that the code does not show |
| `reference` | where to find something outside the project |
| `note` | anything else |
| `reminder` | something to do later ("remember to update the screenshots before the next release") |

## Reminders

When you ask the model to remember to do something later, it saves a reminder. A reminder can say when it should come up by itself:

| When | Comes up |
|------|----------|
| next session | at the start of the next session |
| a file, folder or pattern (`docs/`, `src/**/*.rs`) | when the model reads or changes a matching file |
| before a merge | when a helper's work is about to be merged |
| a date | on the first tool call on or after that day |

Every open reminder is listed at the top of the memory index at the start of each session. When its moment comes during a session, the model gets a short note next to the result of the tool call that set it off, once per session. Once it is done, the model marks it done (or you do, in `/memory`); a done reminder stays in the memory for the record but no longer comes up.

## Knowledge layers

Every fact lives in one *knowledge layer*, which decides who sees it:

| Layer | Seen by | Default for |
|-------|---------|-------------|
| `global` | every session | only when it applies everywhere (your own preferences) |
| `project` | sessions in that repository | facts saved in a project |
| `workspace` | a helper agent's workspace, and sessions started in it | facts a helper saves |
| `agent` | one agent of a project: the main agent, or a helper of a given name, in all its runs | what the agent learned about its own way of working |

Each layer is a database of its own in chook's data folder: one for global, one per project, one per helper workspace, one per agent. Nothing is in them until the model or you save something.

A project is recognised by the address of its `origin` remote, so a second clone or a moved checkout finds the same memory; a folder without a remote is recognised by its path.

A session started inside a workspace (a helper's copy of a project, or a folder whose parent holds a chook `workspace.json`, or any session with `CHOOK_MEMORY_WORKSPACE` set by a tool that manages workspaces) sees its agent layer, the workspace, the project the copy was made from and global. A helper with several repositories works in the workspace folder itself; the supervisor tells it the project (`CHOOK_MEMORY_PROJECT`), so it shares the project memory like any other helper.

When facts from several layers match equally well, the closer layer comes first: agent, then workspace, then project, then global. Recall shows the layer of every fact it finds.

A helper keeps its agent layer under its short name (`docs`, `tests`; without one, its workspace name): started again under the same name, in a new workspace of the same project, it finds what it learned before. The main agent is told to give helpers such stable names per area of work. Helpers never see each other's agent layer; the main agent can look at them in `/memory` and move a note from there to the project or to global.

The `session` layer of earlier versions (notes for one run, deleted when it ended) is gone: the agent layer takes its place for what the model wants to keep about its own work.

### Helper agents

[Helper agents](subagents.md) share your memory, with less access: a helper reads the global and project facts, but saves only to its own workspace and its own agent layer. It is not offered the other layers, a call that names one anyway is refused, and it opens the global and project databases read-only; on Linux the helper is locked in with Landlock to its copy of the project, its own folder, its own two layers (read and write) and the global and project layers and the local model (read only).

When you merge a helper's work and it saved notes, chook asks whether to keep them:

```
 ● keep the notes of my-project-fix-login
   ⎿ my-project-fix-login saved 2 notes in its workspace's memory; keep them after the merge?
     - [login-needs-csrf-token] (project) — the login form posts a CSRF token from the session
     - [flaky-parse-test] (note) — tests/parse.rs fails now and then on slow machines
   p keep them for the project my-project · g keep them for every project (global) · n no
   keep them? [p/g/n]
```

In `yolo` mode they are kept for the project without asking. Notes you do not keep stay in the workspace, and `/drop NAME` deletes them together with it.

## Managing the memory

Three ways to look at what chook remembers and tidy it up: `/memory` in the chat, `chook memory` in the shell, and the desktop app's memory view. All of them are your own actions: the permission rules for the model (`memory:write`) do not limit them.

### In the chat: `/memory`

`/memory` opens a list in the chat's footer, like `/model` and `/permissions`:

- **open reminders** first (when there are any), then **search**, then every knowledge layer on its own with how many facts it has: the agent's own notes (`agent main`), the workspace, the project (or the projects of a workspace), global, and for the main session its helpers' agent layers (`agent docs`), marked as a helper's own notes;
- Enter on a layer lists its facts (type to filter);
- search takes a few words, a question or a file name and lists what recall finds, with why;
- Enter on a fact prints it in full (its text, links, what it is about, how often it was used, for a reminder when it comes up), then offers: **done** or **open again** for a reminder, **forget** (asks first), **move to** each layer it can go to (the project, global, the agent's own notes, the workspace), and **importance 0** to **3**. A helper's note can be moved out of its layer and forgotten, but not changed there;
- Esc goes back, and closes the list at the top.

`/memory search WORDS` (or just `/memory WORDS`) starts with a search, `/memory reminders` with the open reminders. Without the input box (`chook < script`), `/memory` prints the facts.

### In the shell: `chook memory`

```sh
chook memory search "may I restart the machine"   # best first, with why each was found
chook memory list                                 # the facts, by layer
chook memory list --reminders                     # only the open reminders
chook memory show uses-tokio                      # one fact in full
chook memory forget old-idea                      # asks first; --yes does not
chook memory promote uses-tokio                   # one layer wider: agent or workspace -> project -> global
chook memory demote short-answers                 # one layer narrower: global -> project -> the agent's own notes
chook memory edit uses-tokio                      # in your editor, as Markdown
chook memory reminders                            # open reminders and when each comes up
chook memory done update-screenshots              # marks it done (--undo opens it again)
chook memory stats                                # per layer: facts, size, age, vectors; and the model
chook memory export DIR | import DIR | fetch-model
```

It works on the memory of the project of the current folder, as a chat started there sees it: the agent's own notes, the workspace (in a helper's workspace), the project and global. `--project DIR` picks another project, `--project NAME` a saved project of several folders (see `chook project`), whose memory is kept under its name; `--all-projects` lists, searches and counts every layer there is.

- `search` takes `--layer global|project|workspace|agent`, `--kind user|feedback|project|reference|note|reminder` and `--limit N` (1 to 50, 10 by default). Each result says how it was found: **matched words** (the words of the query, also in another form: "rotated" finds "rotation", "starten" finds "Neustart"), **similar meaning** (it says the same in other words, or in another language), **about it** (it is about a file the query names) or **linked** (it is linked to a fact that matched). On a terminal the matched words are highlighted. When the local model is there, facts saved since it was last used get their vectors first, so they are found by meaning too.
- `list` takes `--layer`, `--kind`, `--reminders` and `--superseded` (also facts replaced by newer ones).
- `promote` and `demote` take `--to project|global|agent|workspace` for another layer; several names move together. A name already taken in the target layer is refused for that fact.
- `edit` opens the fact in your editor (`$VISUAL`, then `$EDITOR`) as Markdown with a frontmatter: its description, kind, importance and, for a reminder, when it comes up (`trigger:`) and whether it is done (`done:`); the text below is the body. The name and the layer are shown but stay as they are. Saving and closing the editor saves the fact; leaving the file empty changes nothing. If the fact was changed elsewhere while you edited it (by a running chat, say), nothing is saved and your text is kept in a file whose name chook prints.
- `stats` shows per layer how many facts it has (and open reminders), its size on disk, when its oldest fact was saved and its newest last changed, and how many facts have a vector for meaning search; then whether meaning search works and with which model.
- Output is plain text, coloured only on a terminal. Piped into another program, every fact is one line with tab-separated fields (layer, name, kind, importance, description; search starts with the score and the way it was found), easy to `grep`, `cut` or `sort`. `--json` prints the shapes of the [protocol's](protocol.md#memory) `memory/*` methods: a list of `MemoryFact` for `list` and `reminders`, `MemoryRecallResult` for `search`, `MemoryFactDetails` for `show`, `MemoryLayers` for `stats`, `MemoryBulkResult` for `forget`, `promote` and `demote`.
- `chook memory` runs outside any chat, so nothing sandboxes it, just like `/memory` it is your own action. It opens a layer only for the moment it reads or writes it, so a running chat is not held up, not even while `edit` waits for your editor.
- The older forms `chook --memory stats`, `--memory export DIR`, `--memory import DIR` and `--memory fetch-model` still work (`--memory stats` counts every layer, like `chook memory stats --all-projects`).

An export has one folder per layer with an index `MEMORY.md` and one Markdown file per fact, so the memory can be read, edited, kept in git and imported again. A reminder's file also says when it comes up (`trigger:`) and whether it is done (`done:`).

### In the desktop app: the memory view

The brain button at the top (or in the sidebar, the app's menu, Ctrl+Shift+M) opens the memory in place of the conversation. It is laid out like a mail program and stays quick with thousands of notes, also while chook is working:

- **On the left, the layers and filters**, each with how many notes it has: all notes, the agent's own notes, the workspace, the project, global and the helpers' own notes; then by type (about you, feedback, project facts, references, notes, reminders), by importance (essential, important and up), reminders that are due now, open or done, notes changed this week, and the topics and files most notes are about. A click narrows the list, a second click widens it again; the filters in effect show above the list, each with a × to remove it. At the bottom: how much room the memory takes on disk and whether search finds notes by meaning too.
- **In the middle, the notes as a table**: name and description, layer, type, importance, when it last changed, and how many links it has. A click on a column heading sorts by it, a second click the other way round. Only the notes on screen are loaded and drawn: chook hands them over a page at a time as you scroll, so 10,000 notes scroll as smoothly as ten.
- **Select** with a click; Ctrl+click adds a note, Shift+click selects a range, Ctrl+A selects every note in the list. With several selected, the bar above the list offers **Wider** (each note one layer wider: the agent's notes to the workspace or project, the project's to global), **Narrower**, **Done** (for reminders) and **Forget**, which asks once for all of them.
- **The keyboard**: ↑ ↓ move (with Shift the selection grows), PgUp PgDn by a screen, Home End to the first and last note, Space adds or removes the note under the cursor, typing a name jumps to it, Del forgets (after one question), Ctrl+F or `/` goes to the search box, ↓ from there back to the list.
- **Search** as you type: once you pause, chook searches all notes (by their words and, when it is on, by meaning) and lists them best first, each with a second line saying why it was found ("matches "tests" in name", "similar meaning", "linked to …"); the words that matched are highlighted. The column headings still sort the results.
- **On the right, the note on show**: its kind, layer and importance, its text formatted, its links (a click shows the linked note), what it is about (a click lists every note about the same thing), its history (written when and by whom, last changed, how often chook used it, what replaced it) and what can be done with it: **Edit** (in the same Markdown editor as the instruction files, with line numbers and colours), **Forget**, **Keep in** another layer, **Done** for a reminder.
- **Drag notes onto a layer on the left** to keep them there (several at once when they are selected). A helper's notes can be dragged out of its layer, not into it.
- **Graph** shows how the notes link to each other (`[[name]]` in their text, explicit links) and to the files, tools and topics they are about: notes as dots in the colour of their layer, bigger when more important, files as small squares, links as dotted lines. With many notes, the most connected and important ones are shown (up to 200).
- When chook saves or forgets notes while you look, the list, the numbers and the note on show update by themselves.
- Esc steps back: out of a form or a question, the selection, the note on show, the search, the filters, then the view. In the search box it clears the search first.
- When a list is empty the view says why (nothing remembered yet, nothing found, no note matches the filters, with a button to clear them), and when the notes cannot be listed it says so with a button to try again.

Programs that drive chook (a desktop app) use the `memory/list`, `memory/recall`, `memory/get`, `memory/remember`, `memory/forget`, `memory/promote`, `memory/update`, `memory/layers`, `memory/move`, `memory/forget_many` and `memory/graph` methods of [the protocol](protocol.md#memory).

## Who may change the memory

The memory has its own permission class, `memory`, with two parts: `memory:read` (the index, `recall`, `memory_get`) and `memory:write` (everything that saves, changes or deletes).

| Mode | Reading | Changing |
|------|---------|----------|
| `chat` | no (no tools) | no |
| `plan` | yes | no |
| `ask`, `auto-edit`, `yolo` | yes | yes |

Saving a memory never changes a file, so `ask` mode does not ask for it. Rules work as for files ([permissions.md](permissions.md#rules)):

```toml
[permissions]
# The model may read the memory but not change it.
deny = ["memory:write"]
```

`ask = ["memory:write"]` lets it change the memory only after you said yes (the question shows what it wants to save), and `deny = ["memory"]` takes the memory tools and the index away altogether. `--deny memory:write` does the same for one run.

A project's `.chook/config.toml` may add such `deny` and `ask` rules, and may switch the memory off with `[memory] enabled = false`; it can never switch it on. What you do in `/memory` (or a program through the protocol) is your own action and is not limited by these rules.

## Finding facts by meaning

Recall matches words, and it also finds facts that say the same thing in other words, or in another language: "may I restart the machine?" finds the fact "never reboot the workstation", and a German question finds an English fact. For that, every fact gets a *vector*, a list of numbers that stands for its meaning, made by an embedding model; recall compares the question's vector with the facts' and combines the result with the word matches. A fact found by meaning alone is shown with "similar in meaning". A question about nothing in the memory still finds nothing: a fact counts as close in meaning only when it is clearly closer than the rest.

By default the model runs on your computer (`embeddings = "local"`): [blink-multilingual-64M-int8](https://huggingface.co/minishlab/blink-multilingual-64M-int8) by Minish (MIT licence), a 76 MB download that understands more than 100 languages. chook downloads it once, from a fixed address, and checks every file against a fixed SHA-256 checksum before using it; it lives in `models/` in the memory folder, and from then on everything works offline. It loads in the background in under a second after chook starts and answers in microseconds, so it never makes you wait.

The download happens by itself, in the background, the first time a chat starts; chook says so once in the line under the banner. It only fetches the model's files from that fixed address and sends nothing about you or your memory. When chook's sandbox does not let the session through (with `network = "provider"`, the default, a locked session may only connect to your provider's port, and the download needs port 443), chook's supervisor, the small helper process outside the sandbox, downloads the model instead; the session uses it as soon as it is there. It never makes you wait. To decline the download, set `embeddings = "off"` (see below). With the environment variable `CHOOK_NO_MODEL_DOWNLOAD=1` (any value except empty, `0` or `false`), or in CI (`CI` set), a chat does not download the model by itself, but uses it once it is there. `chook memory fetch-model` downloads the model ahead of time. Until the model is there, recall matches words only, and facts get their vectors later, in the background, as soon as it is.

`embeddings = "off"` switches meaning search off: recall then matches words only.

You can use your provider's embeddings instead of the local model:

```toml
[memory]
embeddings = { provider = "openai", model = "text-embedding-3-small", dimensions = 768 }
```

`provider` defaults to the provider of the session, `model` to its `embedding_model` (see [providers.md](providers.md#embeddings)), `dimensions` (the vector length asked for, if the model supports choosing it) to its `embedding_dimensions`. **With this setting, the text of every fact is sent to that provider** to compute its vector, and so is every recall question. What the provider charges for it counts towards the session's cost when the provider says what it cost. If the provider fails or is not reachable, recall matches words only and says so once.

When the model or its settings change, the facts get new vectors in the background; the old ones are deleted.

Matching words also finds other forms of a word: recall strips common English and German endings ("rotated" finds "rotation", "Sicherungen" finds "sicher"), finds a word as the end of a German compound ("starten" finds "Neustart"), and ranks a fact that has all the words of the query, in its name or next to each other as in the query, above one that has just one rare word.

How it compares, on a test memory of 200 facts in German and English with 62 questions (most of them asked in other words than the facts use, some in the other language; it is in the source, `crates/chook-core/src/memory/testdata/recall/`):

| | relevant facts among the first 5 | first relevant fact at place (average of 1/place) | best answer first |
|---|---|---|---|
| words only, before this release | 71% | 0.74 | 60% |
| words only | 75% | 0.82 | 71% |
| words and meaning (local model) | 83% | 0.90 | 74% (as before) |

## Settings

```toml
[memory]
enabled = true       # the remembered facts and the memory tools
instructions = true  # the instruction files (CHOOK.md and those of other tools)
budget = 8000        # characters of the index in the system prompt
embeddings = "local" # or "off", or { provider = ..., model = ..., dimensions = ... }
# The files of other AI tools read in the project, in this order (this is
# the default list); [] reads only the CHOOK.md files.
instruction_files = ["AGENTS.md", "CLAUDE.md", ".claude/CLAUDE.md",
                     "GEMINI.md", ".github/copilot-instructions.md",
                     "CONVENTIONS.md"]
# Your own files for other tools; none by default.
user_instruction_files = ["~/.claude/CLAUDE.md"]
```

`instruction_files` replaces the default list: to add Cursor's rules, write the whole list with `".cursor/rules/*.mdc"` in it. A name is a path in the project with `/`; a `*` in the file name matches any name (`.cursor/rules/*.mdc`). Any other name works as well (`CONTRIBUTING.md`), read at the top of the project and marked as from the repository. A project's `.chook/config.toml` may give a shorter `instruction_files` list, to read fewer of them (`instruction_files = []` for none); it cannot add names, and names it adds are ignored with a warning.

`user_instruction_files` names your own instruction files for other tools, such as Claude Code's `~/.claude/CLAUDE.md` or Gemini CLI's `~/.gemini/GEMINI.md`. They are never read unless you name them here (only in your own config file; a project cannot name them). chook reads them at the start, before the sandbox lock (on Windows the sandbox gets read access to just these files), marks them as yours and as written for that tool, and puts them after chook's own files. They are listed in `/instructions` but not edited there: they belong to the other tool.

`--no-memory` (also for `chook serve`) switches off both for one run: no memory tools, no index, no instruction files. `chook --permissions` shows whether the memory is on and why.

## Where it is stored, and privacy

chook's help about itself (the documentation the model reads with `chook_help`, and `/help QUESTION`) is not part of the memory: it is packed into chook, read-only, searched in memory and never written to these databases or shown among your facts (see [usage.md](usage.md#help-about-chook)).

The memory is kept in the `memory` folder of chook's data folder (`~/.local/share/chook/memory/` on Linux, `~/Library/Application Support/chook/memory/` on macOS, `%APPDATA%\chook\memory\` on Windows): `global/`, `projects/`, `workspaces/` and `agents/` hold one database each per layer, `models/` the local model, and `boards/` the team boards of helpers and their orchestrator, one database per project (not a layer: recall and the index never see it; see [subagents.md](subagents.md#questions-reports-and-the-team-board)). The folder is readable only by you. The file tools cannot reach it, even when chook runs in your home folder.

Several chook programs can use the memory at the same time (chats in other terminals, helper agents, `chook memory`): each opens a layer only for the moment it needs it and waits its turn, and sees what the others saved. Turns are fair both ways: a program that saves fact after fact lets programs that only read in between (a reader that waits marks itself in the layer's `readers.wait`, and a writer about to start again lets it go first, for at most 2 s), and a writer that waits goes ahead of readers that come after it. Creating a layer (the first time a project, a helper's workspace or an agent needs one) takes turns the same way (`layers.wait`) and may take up to a minute on a busy disk before chook gives up.

- **It stays on your computer.** Nothing of the memory is sent anywhere by itself. Facts leave your computer only as part of the requests to your provider, like the rest of the conversation: the index at the start, and what the model recalls or reads. The one exception is a provider's embeddings, which you have to switch on yourself (see above): then every fact's text and every recall question go to that provider too.
- **Secrets are refused.** Anything that looks like a password, an API key, a token or a private key is rejected before it is stored, in every field; the model is told to note where a secret is kept instead (`the key is in the system keyring`), never its value.
- `forget` in `/memory` (or `forget_memory` by the model) deletes a fact for good. Superseded facts and done reminders stay until you forget them. A workspace's notes go when the workspace is dropped.
- To start over, delete the `memory` folder while chook is not running.

## Coming from an earlier version

Earlier versions kept the whole memory in one SQLite file, `memory/memory.db`. The first time the new version starts, it converts that file by itself: every fact with its kind, importance, times, use count, links and what it is about goes to its layer, and the old file is kept as `memory/memory.db.backup` (chook says so once). If the conversion is interrupted, it simply runs again at the next start. Notes of the old `session` layer are not converted: they were meant to go when their session ended, and the ones left are from sessions that did not end cleanly. You can delete the backup once you are happy with the new memory.

The conversion is the only part of chook that still reads SQLite. It is built in by default (the `sqlite-migration` feature of `chook-core`; `--no-default-features` leaves it out, and such a build refuses to open an old `memory.db` and says why) and will be removed in a later release, after which an old memory can no longer be converted: start a version that has it once before you update past that release.
