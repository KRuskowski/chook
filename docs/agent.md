# Working with files

chook can let the model look at the files in one folder, change them and run commands there. This is on by default: `chook` in a folder, interactive or with a question, gives the model tools to list, read, search, write and edit the files there, and to run commands (builds, tests, linters, git) in a sandbox. What it may do without asking depends on the session's *mode* and on your *rules*; [permissions.md](permissions.md) has every detail.

```sh
cd ~/src/my-project
chook "the test in tests/parse.rs fails, find out why and fix it"
chook                                  # interactive chat with the file tools
chook --mode ask "tidy up the README"  # ask before every change
chook --mode plan "explain how the config is loaded"   # read-only
chook --root ~/notes "summarise what I wrote about the move"
chook --chat "why is the sky blue?"    # a plain chat, no file tools
chook --add-dir ../web                 # two folders: paths start with a name
chook -P shop                          # a saved project of several folders
```

A session can also have several folders, a *project*: saved once with `chook project new` and opened with `-P NAME`, or added for one session with `--add-dir` and `/add-dir`. Then every path starts with the folder's name (`api/src/main.rs`), folders can be read-only, and each folder's instruction files, rules and git repository count. With one folder nothing changes. See [projects.md](projects.md).

## Modes at a glance

| Mode | What the model may do |
|------|-----------------------|
| `chat` | No file tools: a plain chat. |
| `plan` | Read-only: list, read and search. No commands. |
| `ask` | Reads are free; every change and every command asks you first. |
| `auto-edit` | **Default.** Changes inside the folder apply without asking, and you see each diff. Commands your rules allow run; other commands, helper agents and merges ask. |
| `yolo` | Nothing asks, merges and network retries included, except your own `ask` rules, the cost limit per question and five times the round limit ([what asks in which mode](permissions.md#what-asks-in-which-mode)). Deny rules and the sandbox still apply. |

Switch with **Shift+Tab** in the chat (the status line under the input box shows the mode), `/mode NAME`, `--mode NAME`, or `mode = "..."` in the config. `--read-only` is `--mode plan` and `--yes` is `--mode yolo`. Rules in your config (for example `deny = ["edit:Cargo.lock"]`) win over the mode; see [permissions.md](permissions.md#rules).

When chook starts in your home folder or in `/`, it says so in a dim line: the model could then reach far more than one project. It is allowed, but you may prefer `--root`.

`--chat` (or `agent = false` in the config file) starts a plain chat without the tools and without the sandbox; `--agent` is still accepted (it overrides `agent = false`).

## What the model can do

The model gets these file tools, all working inside the folder (the *root*):

| Tool | What it does | Permission class |
|------|--------------|------------------|
| `list_files` | List files and folders, optionally recursive or filtered by a glob. Honors `.gitignore`; skips `.git`, `target`, `node_modules`. | `read` |
| `read_file` | Read a text file (up to 256 KiB per call, or a range of lines). An image (PNG, JPEG, WebP, GIF) comes back as an image the model looks at, a PDF as its text, an Office document (Word, Excel, PowerPoint, OpenDocument) converted to Markdown as last saved, with a first line that says so; for a spreadsheet `sheet` and `range` (`Sales!A1:F200`) read cells, and a large one comes back as its sheets first (see [documents.md](documents.md#office-documents)); other binary files are refused. | `read` |
| `search` | Search file contents with a regular expression. | `read` |
| `write_file` | Create a file or replace its whole content. Missing folders are created. | `write` |
| `edit_file` | Replace one exact piece of text in a file; with `replace_all`, every occurrence of it (a rename throughout the file). | `edit` |
| `multi_edit` | Several exact replacements in one file at once, in order, each on the result of the one before. All or nothing: if one does not match, none is applied and the file stays as it was. | `edit` |
| `create_dir` | Create a folder (and the missing folders above it). | `write` |
| `delete_file` | Delete a file, or an empty folder. Asks in `auto-edit` mode too. | `delete` |
| `move_file` | Move or rename a file or a folder (up to 1000 files and folders) within the project's folders, creating missing folders above the new path. It never replaces a folder, and replaces an existing file only with `overwrite: true`. | `edit` for the old path, `write` for the new one, and `delete` too when it replaces a file |

In `plan` mode only the first three are offered.

It also gets `run_command`, `command_output` and `stop_command` to run commands: build the project, run its tests, linters, git and scripts, and check its own work. A command runs in a sandbox of its own: it can change the project, read and run the system's programs and your toolchains, and nothing else of your home folder; by default it has no network, and nothing it starts outlives it. Which commands run without asking is up to your rules (`allow = ["run:cargo test*"]`); [commands.md](commands.md) has the details.

In a git repository the model can also start [helper agents](subagents.md) that work in parallel, each in its own copy of the project; their changes reach your project only through a merge.

When the conversation (or the project) has large documents, it also gets `search_document` and `read_document` to search them ([documents.md](documents.md)); they only read, so they work in `plan` mode too and need no permission.

It can also read the web: `web_fetch` gets a page, cuts it down to its content (no navigation, ads or cookie banners) and gives it as Markdown, or indexes it like a large document when it is long; `web_search` searches through the service you set up, or your provider's own search. Each new site asks you first, also in `plan` mode, and addresses and queries leave your computer. [web.md](web.md) has the details.

The model also gets the [memory](memory.md) tools (`remember`, `recall` and others) for facts that last between conversations, and the system prompt carries your `CHOOK.md` instruction files and an index of what is remembered. In `plan` mode the memory can be read but not changed.

Once a long conversation was compacted to fit the model's context window, the model also gets `search_conversation` and `read_turn`, to look up what the summary left out: an earlier question, an answer, or a tool output that was cut down to a line ([context.md](context.md)).

Paths work as everywhere else: relative to the folder, or with the folder's name in front in a [project of several folders](projects.md) (`api/src/main.rs`). A move between two folders of a project works when both may be written; nothing is ever moved into, out of or within a read-only folder. Links are neither deleted nor moved (that would act on what they point to), and a folder holding a link, a `.git` folder, a file that looks like a secret or chook's own files is not moved.

With [MCP servers](mcp.md) set up (in your config, or approved from the project's `.mcp.json`), the model also gets their tools, named `mcp__<server>__<tool>`: a GitHub server's issues, a database's queries, a documentation search. Their calls are decided under the permission class `mcp`: in `auto-edit` a tool the server marks read-only runs without asking and every other one asks; each stdio server runs in a fence of its own on Linux.

Each call shows up as a line that is animated while it runs and then says how it ended: the bullet turns green when the call worked, red when it was refused or failed, and grey when it was not carried out, with a short result underneath:

```
 ● read src/main.rs (lines 1-120)
   ⎿ lines 1-120 of 300
 ● search /fn parse/ in src
   ⎿ 3 matching lines in 2 files
 ● read /etc/passwd
   ⎿ Access denied: `/etc/passwd` is outside the project folder.
 ● edit_file Cargo.lock
   ⎿ Not allowed: the user's permission rule `deny edit:Cargo.lock` …
```

When chook's error output is not a terminal (redirected to a file, say), the same calls are logged as plain one-liners instead: `✓ read src/main.rs (lines 1-120)`, `✗ read /etc/passwd: Access denied: …`, `– src/lib.rs: not applied, declined`.

### The task list

For a request of three or more distinct steps (changes in several places, a change with its tests, a plan of work) the model keeps a short task list with the tool `update_tasks`: it writes the plan before the first step (a few steps of a few words), keeps exactly one step in progress, marks each one done as soon as it is, and changes the list when the plan changes. For a question or a change of one or two simple steps it makes no list. Each call sends the whole list, which replaces the one before:

```json
{"tasks": [
  {"title": "Read the parser", "state": "done"},
  {"title": "Fix the off-by-one", "state": "in_progress"},
  {"title": "Run the tests", "state": "open", "helper": "tests", "note": "cargo test -p parse"}
]}
```

- A task is `open`, `in_progress`, `done` or `blocked`, with an optional `note` (why it is blocked, what came of it) and, for the [orchestrator](subagents.md#the-orchestrator), the short name of the `helper` working on it. Tasks of different helpers may be in progress at the same time, beside the model's own one.
- `id` is optional: a task keeps the id it had when its title stays the same, else it gets its position (`1`, `2`, ...).
- At most 20 tasks; a title is cut to 80 characters and a note to 160. A list that does not fit these rules (no title, an unknown state, a helper name that is no short name, too many tasks) is refused with the reason, and the list before stays. Two tasks of the model's own in progress are accepted, with a note to keep one.
- The tool changes no file and needs no permission, so the model has it in every mode with tools, `plan` included; helpers keep lists of their own.
- The list belongs to the conversation: it is saved with it, comes back with `chook -c` and `--resume`, and `/retry` takes back the changes of the answer it drops. When chook [compacts](context.md) the conversation, the summary carries the list as it was, so the model goes on with it.

In the chat the list sits above the input box ([tui.md](tui.md#layout)); the desktop app shows it as a card above the message field ([gui/README.md](../gui/README.md)); programs that drive chook get it as the event `tasks_updated` and in `status` and `session/history` ([protocol.md](protocol.md#the-task-list)).

## Images, PDFs and files

You can give the model files along with a question, and it can look at the pictures in the project.

**Attaching.** In the terminal: `chook -a plot.png "what is odd here?"` (repeat `-a` for more files), an image piped in (`grim - | chook "what is this?"`), `@path` in a message (`look at @shot.png and @notes.md`; Tab completes the path), `/attach PATH`, and `/screenshot` (see [tui.md](tui.md#files-and-images)). In the desktop app: the paperclip, dropping files on the window, pasting a picture or copied files with Ctrl+V, and the screenshot button ([gui/README.md](../gui/README.md)).

| Kind | What the model gets |
|------|---------------------|
| Images: PNG, JPEG, WebP, GIF | The picture, turned upright, scaled down to at most 1568 pixels on its long edge and about 1.2 megapixels, as PNG (drawings, screenshots) or JPEG (photos). Of an animated GIF the first frame. |
| Text files (UTF-8): code, logs, CSV, Markdown | The text with the file's name, up to about 20,000 tokens (some 80 KB). A longer one is indexed: the model gets an outline and searches it (see [Large documents](#large-documents)). |
| Office documents | Word, Excel and PowerPoint files and their OpenDocument counterparts are converted to text (Markdown, with headings, tables, the cells' references, notes and comments) and then go as text files do: small ones whole, large ones indexed. See [documents.md](documents.md#office-documents). |
| PDFs | For Claude (`protocol = "anthropic"`), the PDF itself, up to 100 pages: Claude reads the pages, pictures and tables included. For the other providers, its text only, up to about 20,000 tokens, with a note that the layout and pictures are lost. A longer one is indexed. |
| Anything else | Refused, with a message saying what can be attached. |

A file can be up to 32 MB; a message takes up to 20 files.

### Large documents

A text file or PDF too large to send whole is cut into passages, indexed on your computer, and searched by the model as it needs: it gets an outline (the table of contents with pages or lines, and the first lines) and two tools, `search_document` (the best passages, with their page, section, score and why they were found) and `read_document` (a page, a section or a passage with its neighbours). It cites the pages or sections it uses. Search matches words and, with the memory's local model, meaning. The documents belong to the conversation (they come back with `chook -c`) and can be kept for the project or for every project. In a plain chat, without tools, a large file is cut to 200 KB as before. [documents.md](documents.md) has the details and measurements.

**Privacy.** Images are written anew from their pixels, so nothing else from the file goes along: no EXIF data, no GPS position, no camera details, no comments, no colour profile. A file you attach from outside the project is read only after you said yes (in the terminal), and chook never reads files that look like they hold secrets (keys, `.env`, the folders of SSH, GnuPG and cloud tools, chook's own config) that way. Screenshots are taken only when you ask for one; the model has no tool for them.

**Cost.** Pictures cost prompt tokens like text, and they go to the model again with every later question of the conversation. A picture at the full size costs about 1,600 tokens with Claude, 258 to about 1,000 with Gemini, and 85 to about 1,000 with OpenAI-style models; a PDF for Claude about 1,500 to 3,000 tokens a page. The terminal shows the estimate on the file's chip before you send, the desktop app on the chip, and the footer and `turn_finished` count them as `attachment_tokens` (chook's estimate; the provider counts them in the prompt tokens).

**Models that do not see images.** chook knows which models see images (Claude, Gemini, GPT-4o/4.1/5, o3, o4-mini, Pixtral, Llama 4 and others) and which do not (gpt-oss, Llama 3, DeepSeek); `/model` and the desktop app's model list show it. Attaching an image for a model known not to see images asks whether to send without it; earlier pictures of the conversation then go as a line each (`[image `shot.png` (1280×720) left out: ...]`), and chook says so. For a model chook does not know, set it in the config:

```toml
[models."my-local-llava"]
vision = true
```

**Saved with the conversation.** The files go into the saved conversation as they were sent (the scaled-down image, the text, the PDF; for an indexed document its outline, with the passages in chook's data folder), not as a path, so `chook -c` and `--resume` still have them after the original files are gone. Saved conversations with many pictures get larger accordingly.

**The model reading images.** When the model reads an image with `read_file`, Claude gets it inside the tool's result. Chat completions APIs (OpenAI and compatible ones, Gemini's, LiteLLM) take only text in a tool's result, so the result says that the image follows, and the image comes right after it as a message of its own. This stays within the project folder, like every read.

## Changes

Every change is shown under its call as a summary and a coloured diff. In `auto-edit` and `yolo` mode it is applied right away. When a change needs your yes (`ask` mode, or an `ask` rule), chook asks on one line:

```
 ● edit_file src/parse.rs
   ⎿ Edit src/parse.rs (+1 -1)
     --- a/src/parse.rs
     +++ b/src/parse.rs
     @@ -40,7 +40,7 @@
     -    let end = start + len - 1;
     +    let end = start + len;
   apply? [y/s/p/n/d/q]
```

`y` yes, `s` yes to every edit of this file for the session, `p` yes and add a permanent rule to your config (shown and confirmed first), `n` no, `d` no and tell the model why, `q` stop the whole answer. The first prompt of a session explains the keys; [permissions.md](permissions.md#approving-a-call) has the details. In the chat, the question appears above the input box, which stays at the bottom of the window while the change waits for your answer.

Changes are written atomically: a file is either fully old or fully new, never half-written. An `edit_file` must match exactly one place in the file; if the file changed in the meantime, a later edit is re-applied to the new content only when it still matches exactly, and a `write_file` is refused rather than overwriting someone else's change.

An approval shows what a change does. A delete shows the lines that go (the first 40 of them, then how many more), a move `rename from` and `rename to`, and when it replaces a file, the lines of that file too:

```
 ● delete_file NOTES.md
   ⎿ Delete NOTES.md (12 lines)
     --- a/NOTES.md
     +++ /dev/null
     @@ -1,12 +0,0 @@
     -# Notes
     ...
   delete? [y/s/p/n/d/q]
 ● move_file src/util.rs → src/helpers.rs
   ⎿ Move src/util.rs to src/helpers.rs
     rename from src/util.rs
     rename to src/helpers.rs
```

Ctrl+C stops the loop at any point; everything up to then stays in the conversation and is saved, so `chook -c` continues it. How long one question may go on is below.

## Limits and loops

A question can take many rounds of tool calls: a broad look through a project ("do you see room for improvement?") reads dozens of files, makes a task list and reads more. That is honest work, and a small fixed cap would stop it in the middle. So chook has no hard cap in the chat; it has points where it asks you, and it watches for a model that goes in circles.

**Rounds.** After 200 rounds of tool calls on one question (`[agent] max_rounds`), chook pauses and asks:

```
   chook has used 200 rounds of tools on this question. Keep going?
   [Enter] another 200 rounds / [n] stop here
```

Enter lets the model go on for as many rounds again (then chook asks again). `n` stops the tool calls, and the model gets one last request: to sum up what it found so far, what is done, what is still open and how to go on. Its answer ends the turn, so you get a useful answer instead of a cut-off one; say "continue" later to let it pick up from there. The desktop app shows the same question as a card in the conversation, with *Keep going* and *Stop and sum up*. Ctrl+C at the question stops the turn at once, without the summary.

**Loops.** What really guards against a runaway model is loop detection. When the model makes the same call with the same arguments a third time within its last ten calls, or takes turns between the same two calls (A, B, A, B), with no successful change to a file in between, chook adds a note to that call's result: it already did this, the result was the same, change the approach or answer with what it has. A command (`run_command`) may change files, so only the very same command again and again counts; waiting for helpers (`wait_agents`, `agent_status`) and looking at a background command's output (`command_output`) never do. If the model goes on circling after the note, chook asks you as above ("The model seems to be going in circles: …"). The chat shows a line each time it tells the model.

**In `yolo` mode** chook does not ask at `max_rounds`: the model goes on, and a line in the chat says so, up to five times `max_rounds` (1000 rounds with the default). There chook asks after all, since the round limit is a safety net against a run that costs more than anyone wanted; after a *Keep going* the next question comes another five times `max_rounds` later. A model that goes on circling after chook's note is stopped instead of asking: it sums up what it found, and a message from you lets it go on. `max_turn_cost` asks in every mode, `yolo` included.

**Cost.** `[agent] max_turn_cost` asks the same once one question has cost that many dollars (the provider's figure, else the model's price, see [providers.md](providers.md); without either it cannot tell). Going on allows as much again.

```toml
[agent]
max_rounds = 200       # rounds of tool calls before chook asks; 0: no limit (loops are still caught)
max_turn_cost = 2.0    # dollars per question before chook asks (default: no limit)
```

The desktop app has *Tool rounds per question* under Settings › Behaviour; `chook config set agent.max_rounds 500` sets it from a script. A project's `.chook/config.toml` can only lower these limits, never raise them or switch them off. `chook --permissions` shows what applies.

Where nobody can be asked, the limits end the question instead: scripts (`--output json`, see [scripting.md](scripting.md#limits)) stop at once with exit code 4, and [helpers](subagents.md#limits) stop with a summary and tell their orchestrator. A program that drives `chook serve` gets the question if it asks for it (`continue_prompts`, see [protocol.md](protocol.md#limits-of-a-question)); otherwise the model sums up.

Why these numbers: other coding agents do the same in spirit. Claude Code has no small fixed limit in the chat (`--max-turns` exists for scripts) and stops on cost, time and loops; Gemini CLI has no turn limit by default and a loop detector for repeated identical calls. 200 rounds is far above what a normal question needs (the review that prompted this used 113 calls), yet a point where it is worth asking whether the work is still going somewhere.

## Undoing changes: checkpoints

Before the file tools change anything, chook keeps what each file was: its content and permission bits, or that it did not exist (a folder: that it was there, or not). It does this once per file and turn, before the first change of the turn to it, so a turn can always be put back as it was before it started. This works in any folder, with or without git, and has nothing to do with git's history.

- **`/undo`** puts back the files of the last turn that changed files: changed files get their earlier content, deleted ones come back, created ones go, moved ones go back where they were, created folders are removed (when empty). It shows what it will do and asks first.
- **`/rewind`** lists the conversation's questions with the files each turn changed, and goes back to before the one you pick. It then asks what to take back: the files and the conversation, the files only, or the conversation only. Taking the conversation back removes that question and everything after it, and puts the question's text back into the input box to change and send again. Every turn after the one you pick is rewound with it.
- In the desktop app, a question that changed files has an "Undo changes" button, and the app's menu has Rewind; programs use `session/checkpoints` and `session/rewind` ([protocol.md](protocol.md#checkpoints)).

chook never overwrites a change it did not make without asking. Before it puts a file back, it checks the file is still what chook left there; if something else changed it since (you, an editor, a formatter, a command), or between two of chook's own changes, the file is a conflict: nothing is done, chook lists such files and asks whether to overwrite them too, skip them, or stop. What a `PostToolUse` [hook](hooks.md) does to the file the call changed (a formatter, say) counts as part of chook's change: it is taken back with it, without asking.

What is kept lies next to the saved conversation in chook's data folder (`conversations/<id>.checkpoints/`): an index and a compressed copy of each content, stored once however many times it comes up. A conversation keeps at most 256 MiB of copies; a file larger than 64 MiB is not kept. When a change cannot be kept, it is still made, and a warning says it cannot be undone (`/rewind` then names that file and leaves it as it is). What a rewind put back is no longer kept. Settings:

```toml
[checkpoints]
enabled = true   # false: keep nothing, /undo and /rewind only take back the conversation
max_mb = 256     # most megabytes kept per conversation
```

What checkpoints do not cover:

- **Commands.** What `run_command` changes (a build's output, a formatter, a code generator, `git checkout`) and what other programs change is not kept: chook does not know which files a command will touch, and copying the whole project before every command would cost too much for a large one. chook does notice when a command (or anything else) changed a file chook changed too, and then asks before it overwrites that (see above); it does not take back a file only a command changed. To undo a command's changes use git, or ask the model to.
- **Helpers' merges.** A [helper](subagents.md) works in its own copy and its work arrives as a git merge commit. `/rewind` lists the merges of the turns it goes back over and says how to undo each: `git -C <folder> revert -m 1 <commit>`. chook does not run it for you (the sandbox lets chook start no programs).
- **`/retry`** asks again without taking back what the first answer changed; `/undo` first if you want that.

## Protection

1. **Path confinement.** Every path is resolved (links followed) and must lie inside the folder, or an extra folder from `[sandbox]`. Files that look like secrets are refused unless you pass `--allow-secrets`; `.git` is never changed; chook's own config, keys and data folder are out of reach even inside the folder.
2. **Modes and rules** decide what runs, what asks and what is refused, as above.
3. **The kernel sandbox** locks the whole process into the folder, chook's data folder and the extra folders and forbids starting programs (commands run in a sandbox of their own, see [commands.md](commands.md#the-sandbox)): Landlock on Linux, which with `network = "provider"` also limits TCP connections to the provider's port, and an AppContainer with a job object on Windows. The header at the start of the chat says how much of it holds (`/status` explains each row):

   ```
    (•> chook 0.2.10  work · gemini-2.5-flash · ~/src/app
        mode      auto-edit · edits without asking
        sandbox   Landlock fully enforced (ABI 7)
        network   TCP only to ports 443, 53
        commands  Landlock ABI 7, no network
   ```

   On Windows the same rows read `sandbox   AppContainer fully enforced (profile chook.session.4321.9f3a0c12, 2 folders)`, `network   not limited to the provider: an AppContainer gets the whole network or none` and `commands  AppContainer chook.run.4321.5d0e1f22, no network`. Helpers' logs and `chook serve` print the same as one line (`agent mode · root ~/src/app · auto-edit · Landlock fully enforced (ABI 7) · ...`).

4. **The audit log** records every call with its outcome and the rule (or mode) that decided it; for a command also the command line, its folder, the exit code and how long it ran.

Details, and what the sandbox does not cover: [permissions.md](permissions.md#the-sandbox).

Because of the lock, a few things go through the *supervisor*, a second chook process started before the lock (on Windows, outside the AppContainer): Ctrl+G opens your editor through it, `/login` keeps keys and settings through it, and `p` at a prompt writes the rule through it. You do not notice the difference. `/save` can only write inside the folder (or chook's data folder) and says so otherwise.

## Windows and macOS

On Windows chook runs in an AppContainer instead of under Landlock: the same folders, no programs (commands get an AppContainer of their own), but the network is not limited to the provider's port, and a provider on the same computer (`localhost`) means chook runs without it. [windows.md](windows.md#the-sandbox-appcontainer) has the details.

macOS has no sandbox for chook yet. The modes, rules, path checks, approvals and the audit log work the same there, and every command asks first; the startup line says "Landlock not enforced (Landlock exists only on Linux)", and the network is not restricted.

## In the interactive chat

- **Shift+Tab** switches the mode; `/mode` picks one from a list.
- `/permissions` lists the classes, their current policy and every rule with its source, and lets you change a class for this session or remove session rules.
- `/agent` shows the status line again; `/agent off` is `/mode chat`, `/agent on` goes back to the mode before. Earlier tool calls are then sent to the model as plain text, so the conversation stays readable for it.
- `/retry` drops the last answer *and the tool calls that led to it* and asks again. Files that were already changed stay changed; `/undo` puts them back first.
- `/undo` and `/rewind` take back what turns changed, the files, the conversation or both ([Undoing changes](#undoing-changes-checkpoints)).
- `/init` lets the model look through the project and propose a `CHOOK.md` ([memory.md](memory.md#a-chookmd-written-by-the-model-init)).
- `/compact [focus]` makes a long conversation smaller now, `/context` shows what fills the model's context window; chook also compacts by itself when the window fills up, and keeps what it took out searchable ([context.md](context.md)).
- A conversation can be continued without the tools (`chook --chat -c`); the tool calls are passed along as text.
- `/agents`, `/merge NAME` and `/drop NAME` list, merge and delete [helper agents](subagents.md); `/workspaces` manages all their workspaces ([workspaces.md](workspaces.md)).
- `/memory` shows what chook remembers: browse by region, search, look at a fact, forget it, move it or change its importance ([memory.md](memory.md)).
- Ctrl+G opens what you are typing in your text editor (`$VISUAL`, else `$EDITOR`, else `vi`; `notepad` on Windows). Save and close it, check the text, then press Enter to send. `[sandbox] exec = []` switches this off.
- `/commands` lists the model's commands, `/output [ID]` (or Ctrl+O) shows the whole output of one, `/stop ID` stops one ([commands.md](commands.md#in-the-chat)).
- `/attach`, `/detach`, `@path` and `/screenshot` attach files and screenshots to the next message (see [Images, PDFs and files](#images-pdfs-and-files)).
- `/mcp` lists the MCP servers with their state and tools, approves a project's, switches one off or on, restarts one; `/mcp:SERVER:PROMPT` sends a server's prompt ([mcp.md](mcp.md#in-the-chat)).

## Adding to a running turn

You do not have to wait for the model to finish before you say more. While it works, the input box stays yours: type, edit, go through your history, attach files, open Ctrl+G. Press Enter and the message is *queued*: it shows dimmed above the box (`› also update the README`, under it `queued · will be sent after the current step · Esc/Up to edit`) and goes to the model at the next safe point of the turn:

- **After the current step.** When the model has called tools, their results go back to it together with your message, marked as something you added while it worked, so it takes it into account for the task at hand instead of starting over. An answer that is being written is never cut off for it.
- **Or as the next question.** If the model finishes its answer before such a point, your message starts the next turn, as if you had sent it then.
- **Several messages** go in together, in the order you sent them.
- **Changed your mind?** Up or Esc in the empty box takes the message you queued last back into the box, to edit it (Enter queues it again) or delete it. Once the model has it, it cannot be taken back (the box says so).
- **Stopping.** Ctrl+C stops the turn as before (with text in the box it first empties the box). Esc in the empty box also stops it, but only when nothing is queued: with queued messages, Esc takes the last one back first. Whatever was still queued when the turn stopped comes back into the box, so nothing you typed is lost.
- **Questions.** When chook needs your yes for a change while you are typing, the question waits until you pause, and what you typed stays in the box: a `y` or Enter meant for your message never answers the question. Then the question has the keys until it is answered.

Commands typed during a turn either run at once or wait for the end of the turn:

| Runs at once | Waits for the end of the turn |
| --- | --- |
| `/help`, `/commands`, `/output`, `/stop`, `/attach`, `/detach`, `/agents`, `/helpers`, `/watch`, `/main`, `/cancel`, `/nick`, `/answer`, `/board`, `/folders`, `/skills`, `/hooks`, `/context` (the numbers as of the turn's last step), `/rename`, `/theme NAME`, `/mode NAME` (and Shift+Tab: the next tool call is decided in the new mode) | everything that needs the session idle: `/model`, `/effort`, `/compact`, `/clear`, `/resume`, `/retry`, `/undo`, `/rewind`, `/init`, `/permissions`, `/memory`, `/login`, `/exit`, custom commands and skills, and the pickers of `/mode` and `/theme` without a name |

A command that waits is listed with the queued messages, marked `(after this turn)`, and runs once the turn (and the turns of messages queued before it) is over. So that the order stays as you typed it, a message typed after such a command waits for the end of the turn too.

Messages that helpers get from their orchestrator take the same way: a running helper reads them after its current step ([subagents.md](subagents.md)). Programs using `chook serve` get the same behaviour from `turn/send` during a turn ([protocol.md](protocol.md#sending-during-a-turn)); the desktop app shows queued messages above its input box, and Esc or Up in the empty box takes the last one back there too.

## Options

| Option | Meaning |
|--------|---------|
| `--chat` | A plain chat without file tools. |
| `--mode MODE` | `chat`, `plan`, `ask`, `auto-edit` (default) or `yolo`. |
| `--read-only` | Same as `--mode plan`. |
| `-y`, `--yes` | Same as `--mode yolo`. |
| `--root DIR` | Work in `DIR` instead of the current folder. |
| `-P NAME`, `--project NAME` | Open the saved project `NAME`, made of several folders ([projects.md](projects.md)). |
| `--add-dir DIR`, `--add-dir-read-only DIR` | Add a folder for this session, read-write or read-only (repeatable). |
| `--allow RULE`, `--ask RULE`, `--deny RULE` | Rules for this run, e.g. `--deny edit:Cargo.lock` (repeatable). |
| `--permissions` | Print the effective permissions and sandbox settings for the folder and exit. |
| `--allow-secrets` | Let the model read files that look like secrets. |
| `--no-lockdown` | Skip the Landlock lock (path checks, modes and rules still apply). |
| `--workspaces` | List the workspaces of helper agents and exit (see [subagents.md](subagents.md)). |
| `--no-memory` | No memory and no instruction files for this run (see [memory.md](memory.md)). |
| `-a FILE`, `--attach FILE` | Attach a file to the question (repeatable): an image, a PDF, a text file or an Office document. |
| `--agent` | Accepted for compatibility; the tools are on by default. (`-a` attached nothing before and meant this; it now attaches a file.) |

With `--chat`, the options that need the tools are refused.

## Models

The file tools need a model that supports tool calls ("function calling") through the OpenAI API. Larger models follow the instructions most reliably. Small models sometimes describe a change instead of making it, or send an `edit_file` whose text does not match; they get an explanation back and usually correct themselves.

Some gateways drop a streamed tool call now and then, so an answer arrives completely empty. When that happens, chook asks the same question once more without streaming.
