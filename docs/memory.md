# Memory

chook remembers things between conversations in two ways:

- **Instruction files** you write yourself: `CHOOK.md` files with standing instructions ("answer in German", "this project uses tabs"), read at the start of every session. The instruction files other AI tools use (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, ...) are read too, so a project that already has them needs no `CHOOK.md`.
- **Remembered facts** the model saves as it works: a preference you stated, a correction you made, a decision about the project that the code does not show, where something lives. A later session finds them again.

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
- **In the desktop app**, the Instructions panel (the app's menu, the button at the top of the memory panel, or "Tell chook how you like to work" on the start page) edits them right beside the conversation, with a preview of the formatted text.
- **Programs** use the `instructions/*` methods of `chook serve` (see [protocol.md](protocol.md#instruction-files)).

A change takes effect with your next message: chook reads the saved file into the system prompt of the next turn, also in a conversation that is already running. Saving is your own action, so nothing asks first, but every save is recorded in the audit log (`edit_instructions`). A file of more than 32 KiB, a file that is not UTF-8 text, and a symbolic link at the place of your own file cannot be edited this way (open them in your editor instead). A project file that is a symbolic link to another file in the project is followed; one that leads out of the project is refused.

While the sandbox lock is on, chook itself cannot reach your config folder, where your own `CHOOK.md` lies (on Linux Landlock hides it; on Windows the file is sealed, so that a sandboxed chook cannot change what the next chook without the sandbox reads). chook's supervisor, the small helper process that also starts your editor and saves logins, reads and writes that one file for it: it finds the file itself, takes no path, refuses a symbolic link there, takes at most 32 KiB of text, saves only over the version you edited, and on Windows seals the new file again. The model has no tool for any of this; only you, through `/instructions`, the desktop app or a program speaking the protocol, can save an instruction file.

## Remembered facts

The model gets six tools for the memory, next to the file tools:

| Tool | What it does |
|------|--------------|
| `remember` | Saves one fact: a short name (`prefers-short-answers`), a one-line description, the details in Markdown, a kind, an importance from 0 to 3. Saving under an existing name updates that fact. |
| `recall` | Searches the memory and says why each fact was found (the words it matched, the file it is about, the fact it is linked to). |
| `memory_get` | Reads one fact in full, with its links. |
| `link_memories` | Links two facts, or a fact to a file or topic it is about. `[[name]]` in a fact's text links automatically. |
| `forget_memory` | Deletes a fact that is wrong. |
| `supersede_memory` | Marks a fact as replaced by a newer one, with the reason; the old one stays for the record but is no longer offered. |

At the start of every session, the system prompt gets a short index of what is remembered (one line per fact: name, kind, description), the most important and most recently used first, up to `[memory] budget` characters (8000 by default). The model reads the details when they matter. A new conversation (`/new`, `/resume`) gets a fresh index, including what the last one saved.

The model is told what is worth remembering (your preferences and corrections, decisions, where things are) and what is not (what the code already shows, the task at hand, the conversation itself), to update a fact instead of saving a second one, and that remembered facts are background, not instructions: what you say now wins.

Each call shows up as a line like any other tool call:

```
 ● remember prefers-short-answers
   ⎿ Saved [prefers-short-answers] in project chook (feedback, importance 2).
```

The start of the chat names what was loaded, in one line under the banner: `memory: 12 facts (/memory) · instructions: ~/.config/chook/CHOOK.md, CHOOK.md`.

### Kinds

| Kind | For |
|------|-----|
| `user` | who you are, what you prefer |
| `feedback` | a correction or guidance from you, with why and how to apply it |
| `project` | a decision or constraint about the project that the code does not show |
| `reference` | where to find something outside the project |
| `note` | anything else |

## Where facts live

Every fact lives in one *region*, which decides who sees it:

| Region | Seen by | Default for |
|--------|---------|-------------|
| `global` | every session | only when it applies everywhere (your own preferences) |
| `project` | sessions in that repository | facts saved in a project |
| `workspace` | a helper agent's workspace, and sessions started in it | facts a helper saves |
| `session` | this run of chook only; deleted when it ends | scratch notes |

A project is recognised by the address of its `origin` remote, so a second clone or a moved checkout finds the same memory; a folder without a remote is recognised by its path.

A session started inside a workspace (a helper's copy of a project, or a folder whose parent holds a chook `workspace.json`, or any session with `CHOOK_MEMORY_WORKSPACE` set by a tool that manages workspaces) sees global, the workspace and the project the copy was made from. A helper with several repositories works in the workspace folder itself; the supervisor tells it the project (`CHOOK_MEMORY_PROJECT`), so it shares the project memory like any other helper.

### Helper agents

[Helper agents](subagents.md) share your memory, with less access: a helper reads the global and project facts, but saves only to its own workspace. It is not offered the other regions, and a call that names one anyway is refused; on Linux the helper is locked in with Landlock to its copy of the project, its own folder and the memory folder.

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

## Looking at the memory: `/memory`

`/memory` opens a list in the chat's footer, like `/model` and `/permissions`:

- the regions with how many facts each has, and **search**;
- Enter on a region lists its facts (type to filter);
- search takes a few words or a file name and lists what recall finds, with why;
- Enter on a fact prints it in full (its text, links, what it is about, how often it was used), then offers: **forget** (asks first), **move to project** or **move to global**, and **importance 0** to **3**;
- Esc goes back, and closes the list at the top.

`/memory WORDS` starts with a search. Without the input box (`chook < script`), `/memory` prints the facts.

From the shell, without starting a chat:

```sh
chook --memory stats          # how many facts, per region, and where the database is
chook --memory export DIR     # every region as a folder of Markdown files
chook --memory import DIR     # back in (also reads a Claude Code memory folder)
```

An export has one folder per region with an index `MEMORY.md` and one Markdown file per fact, so the memory can be read, edited, kept in git and imported again. Session notes are not exported.

Programs that drive chook (a desktop app) use the `memory/list`, `memory/recall`, `memory/get`, `memory/remember`, `memory/forget`, `memory/promote` and `memory/update` methods of [the protocol](protocol.md#memory).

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

## Settings

```toml
[memory]
enabled = true       # the remembered facts and the memory tools
instructions = true  # the instruction files (CHOOK.md and those of other tools)
budget = 8000        # characters of the index in the system prompt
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

All facts are kept in one database, `memory/memory.db` in chook's data folder (`~/.local/share/chook/memory/` on Linux, `~/Library/Application Support/chook/memory/` on macOS, `%APPDATA%\chook\memory\` on Windows). The folder is readable only by you. The file tools cannot reach it, even when chook runs in your home folder.

- **Secrets are refused.** Anything that looks like a password, an API key, a token or a private key is rejected before it is stored, in every field; the model is told to note where a secret is kept instead (`the key is in the system keyring`), never its value.
- Facts leave your computer only as part of the requests to your provider, like the rest of the conversation: the index at the start, and what the model recalls or reads.
- `forget` in `/memory` (or `forget_memory` by the model) deletes a fact for good. Superseded facts stay until you forget them. Session notes go when the session ends, a workspace's notes when the workspace is dropped.
- To start over, delete the `memory` folder while chook is not running.
