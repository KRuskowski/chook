# Architecture

chook is a Cargo workspace of three crates and, at run time, up to four kinds of processes. This page is for people working on chook or building a client for it.

## Crates

| Crate | What it holds | Depends on |
| --- | --- | --- |
| `crates/chook-protocol` | The protocol types: JSON-RPC 2.0 envelope, method names, params, results, events. serde only; JSON Schema generation behind the `schema` feature. | serde, serde_json |
| `crates/chook-core` | The engine library: config, providers and presets, keys and login, the OpenAI and Claude clients, the chat and agent loop (`engine`, `chat`, `agent`), file tools, permissions and settings, sandbox and Landlock lockdown, saved conversations, the memory (instruction files and facts kept across sessions), the supervisor and helper workspaces, the MCP client and its host, effort and model tables. Nothing in it draws on a terminal, except the login prompts. | chook-protocol |
| `crates/chook` | The `chook` program: command line, terminal UI (input box, pickers, renderer, spinner, themes, mascot), the approval prompt, `chook serve`, and the hidden `chook __supervisor` entry. | chook-core, chook-protocol |

A desktop app depends on `chook-protocol` only and talks to `chook serve --stdio`; it never links the engine. chook's own, `chook-gui`, lives in `gui/` as a Cargo workspace of its own (the root workspace excludes it), so the command line program's builds and lock file never pull in the GPU stack; see [gui/README.md](../gui/README.md).

## The engine

`chook_core::engine::Engine` runs one session: the conversation, model, effort, mode, file tools and helpers. `Engine::start` spawns a tokio task that owns the session; the handle is cheap to clone.

- **Commands** that change the session (send a message, retry, new/resume conversation, set model or effort, compact, rewind, merge a helper) are queued and run one after the other on that task. A command sent during a turn waits for it.
- **Out of band**: cancelling a turn, answering an approval, the status, the helper commands (list, send a message, cancel, drop, events), the memory commands, the workspaces, the documents, the MCP servers and the hooks never wait for a turn.
- **Reads during a turn** never wait either (see [protocol.md](protocol.md#during-a-turn) for the full list). A turn is one job that holds the session (`State`) for its whole length, so the task publishes a snapshot for them (`engine/live.rs`): an immutable copy of the conversation with what the context report needs (the model, the tools, the system prompt's parts, the provider's last count) and the open archive, swapped in whole under a lock after every job, at the start of a turn, before each request to the model and after each save. `session/history`, `session/context`, `session/checkpoints` and a dry-run `session/rewind` compute their answer from it with the same functions the task uses when idle. `session/list` reads the conversation files on a blocking thread, with the newest states the saver was handed (`store::Saves`) in place of what is not written yet, so it waits neither for the turn nor for the disk. `Engine::occupied` (a turn, a compaction, a merge or a model switch queued or running) decides: out of one, reads still go through the task (or wait until the commands before them are done), so they see every command sent before them; during one, they answer from the snapshot. No read ever waits on the task while it is occupied, and the snapshot lock is never held while taking another, so there is nothing to deadlock on. `files/read` (the editor opening a project file) needs no snapshot: the engine keeps a `user_files::Viewer` from the start, a copy of the sandbox's paths (`Sandbox::paths_view`: the folders, the extra folders and which may be written, chook's own folders, the secrets rule; no audit log, no checkpoints) with the agent's permission state (`ModeSwitch`, shared with the agent, so rules the user adds during the session count). During a turn the read runs on a blocking thread through it, with the same checks the task makes; chook writes files atomically (a temporary file renamed), so it reads the old or the new file. `files/write` keeps waiting for the turn.
- **Changes during a turn**: `mode/set` changes the agent's mode switch directly; `session/rename` stores the name in the shared state (the status shows it at once) and the task puts it into the conversation at its next step; `session/delete` of another conversation waits only for that conversation's pending write (`Saves::flush_id`). Everything else that changes the session queues, and `chook serve` sends `request_waiting` for it first.
- **Events**: everything the session does is reported as `chook_protocol::Event`s to the sink given at the start: deltas of the answer and the reasoning, tool lines with the summaries the terminal shows, approval requests, the end of a turn with tokens and cost, status changes, helper updates and the helpers' own events, notices.

Tool calls run on the session's task in a blocking section. When a call needs the user's yes, the agent hands an `ApprovalRequest` to the engine's approver, which sends `approval_requested` and blocks until `answer_approval` (or a cancel) arrives. So the engine never reads a terminal itself: the terminal UI asks on `/dev/tty`, a GUI shows a dialog, the supervisor answers for helpers.

The terminal UI (`crates/chook/src/repl.rs`) is one client of the engine: it parses the input and slash commands, sends commands and draws the events. `chook serve` (`crates/chook/src/serve.rs`) is another: it forwards JSON-RPC requests to the same engine API and the events as notifications. See [protocol.md](protocol.md).

## Processes

```
  ┌──────────────────────┐      ┌───────────────────────────────┐
  │ terminal UI          │      │ desktop app (gloomy, wgpu)    │
  │ (chook, same process │      │ separate process, unconfined: │
  │  as its engine)      │      │ GPU, display; no file tools   │
  └──────────┬───────────┘      └───────────────┬───────────────┘
             │ Rust calls + events              │ JSON-RPC 2.0, one message per line
             │                                  │ (chook serve --stdio)
  ┌──────────▼──────────────────────────────────▼───────────────┐
  │ engine: chat loop, file tools, permissions                  │
  │ LOCKED (Landlock, applied before the async runtime starts): │
  │ project folder + chook's data folder; no programs;          │
  │ with network = "provider": TCP only to the provider         │
  └──────────┬──────────────────────────────────────────────────┘
             │ fixed JSON-line requests, replies, relayed helper events
             │ (pipes set up before the lock)
  ┌──────────▼──────────────────────────────────────────────────┐
  │ supervisor (chook __supervisor)                             │
  │ UNLOCKED, but only a fixed set of checked requests: git     │
  │ workspaces, helpers, the editor, saving logins and rules,   │
  │ one checked web address or search query at a time           │
  └──────────┬────────────────────────────┬─────────────────────┘
             │ JSON-RPC (chook serve)     │ JSON-RPC (chook serve)
  ┌──────────▼───────────┐     ┌──────────▼───────────┐
  │ helper "login"       │     │ helper "docs"        │
  │ LOCKED to its clone  │ ... │ LOCKED to its clone  │
  │ and its .chook folder│     │ and its .chook folder│
  └──────────────────────┘     └──────────────────────┘
```

Beside the supervisor, each engine (and each helper) has a runner for the model's commands:

```
  engine ── command lines, output, exits (JSON lines; pipes set up before the lock) ──┐
  ┌──────────────────────────────────────────────────────────────────────────────────▼┐
  │ runner (chook __runner), LOCKED for commands: the project read, write and run,    │
  │ the system and the toolchains read and run, nothing else of the home folder,      │
  │ no network by default; each command in a tree of its own that cannot outlive it   │
  └───────────────────────────────────────────────────────────────────────────────────┘
```

- **The engine process** (the terminal chook, or `chook serve`) loads the config and the key, starts the supervisor and applies Landlock while it is still single-threaded; only then does the tokio runtime start. From then on it can reach only the project (each of its folders, read-only ones only for reading; see [projects.md](projects.md)), chook's data folder and the extra folders of the settings, and it cannot start programs. An interactive terminal session runs under a launcher process that starts it again when its folders change (`chook_core::relaunch`), since the lock cannot be widened.
- **The runner** (`chook __runner`, see [commands.md](commands.md)) runs the model's commands. The engine starts it before its own lock, with a setup that names the folders, the environment and the network of commands; it confines itself at once (on Linux: a user namespace where allowed, Landlock with execution allowed in the project, the toolchains and the system, a seccomp filter; on Windows the warden starts it in an AppContainer of its own) and from then on only starts, watches and ends commands, each in a process tree of its own (a pid namespace or process group, a job object), and reports their output and exit back. It exits, killing everything, when the engine's end of its pipe closes. The user's [hooks](hooks.md) run there too, as commands the engine starts for itself (with the event as stdin and stdout kept apart for their answer; not listed as the model's commands).
- **The supervisor** does what the locked engine may not: git, starting helpers, the user's editor (Ctrl+G), writing the user's config and key store, and fetching web pages for `web_fetch` (one address at a time, after the engine decided about the site; private addresses refused; see [web.md](web.md)) and running searches for `web_search`. The engine cuts the pages down itself, inside the lock. It is not locked, so it accepts only a fixed set of requests, checks every name and path, and never runs a shell or a command made from model text.
- **Helpers** are `chook serve --stdio` children of the supervisor, each locked into its own git clone. The supervisor sends the task, passes on messages sent to them, and relays their events (with `events` in its setup) as `helper_event` lines between its replies; the engine reports them as `helper` events tagged with the helper's short name. Their approval requests are relayed too: the engine hands them to a client that asked for them (the terminal UI does) and passes the answer back through the supervisor (`helper_approval`), or answers them `unavailable` itself; without a relay the supervisor answers `unavailable`.
- **The MCP host** (`chook __mcp-host`) is started before the lock too, when the session has [MCP servers](mcp.md): it starts the stdio servers (each in a Landlock fence of its own on Linux) and makes the HTTP requests, for the servers defined at the start only, and passes their messages to and from the engine as JSON lines. Without the lock it runs inside the engine's process. The protocol itself (eras, requests, cancellation) is the engine's (`chook_core::mcp`).
- **A GUI** runs as its own, unconfined process (GPU drivers, display sockets) and talks to `chook serve --stdio`. It holds no file tools: everything that touches the project goes through the locked engine.

## Memory

`chook_core::memory::session::SessionMemory` is a session's memory ([memory.md](memory.md)). `start_tools` (in the `chook` binary, also for `chook serve`) opens it before the Landlock lock: the instruction files (the user's `CHOOK.md` in the config folder is unreadable afterwards), the context (the project from the root; the workspace when chook runs in one or as a helper; the agent's name) and the knowledge layers in `<data dir>/memory/`, one muninn database each (global, per project, per workspace, per agent), which a process opens only for the moment it needs one, so the main session and helpers take turns. When layers have to be created first, the main session opens the memory on a thread after the lock instead (see [Resuming and saving a conversation](#resuming-and-saving-a-conversation)). The main session keeps the whole memory folder in the lock's read-write set; a helper only its workspace and agent layers, with the global and project layers and the local model read-only. After the lock, `SessionMemory::start` loads the local embedding model in the background and fills in missing vectors. It goes to the agent, and from there into the engine's shared state.

- The agent puts the instruction files and the memory index into the system prompt and offers the memory tools; calls are decided under the permission class `memory` (`read`, `write`) like any other tool call, so the terminal and `chook serve` behave the same.
- The engine serves `/memory` and the `memory/*` protocol methods out of band, deletes a workspace's notes on `helpers/drop`, and after a merge asks (an approval request with `choices`) whether to keep the helper's notes. Reminders a tool call brings up are added to its result.
- The supervisor passes the memory folder, the workspace name and the helper's name to each helper (`CHOOK_MEMORY_DIR`, `CHOOK_MEMORY_WORKSPACE`, `CHOOK_MEMORY_AGENT`); the helper opens its workspace and agent layers for writing and the others read-only, and adds exactly those folders to its own Landlock rules.

## Resuming and saving a conversation

What happens before `chook serve --resume ID` (or the terminal's `--resume`) answers `initialize`, in this order, and what each costs:

1. `start_tools` (before the Landlock lock, single-threaded): the config, the key, the folders, the instruction files, the hooks, the supervisor and the runner. The model of the conversation, when `-m` does not name one, is read from its file without the messages (`Store::model_of`).
2. The memory (`SessionMemory::open`): when every layer the session needs exists already (`Memory::opens_without_writing`: the global layer, the project's with the same key, name, folder and remote, the workspace's, the agent's, no older memory to convert), it is opened at once; this writes nothing and takes milliseconds. Otherwise the main session only makes the memory folder (for the lock's rules) and opens the memory on a thread after the lock (`SessionMemory::start`): creating a layer flushes some twenty files and folders, which on a busy disk took a minute (three new layers: 57 flushes, 85 s measured on a loaded workstation). Whatever needs the memory first (the system prompt of the first request, `/memory`, a memory tool) waits for it. A helper opens its memory at once, since its Landlock rules name the layer folders.
3. `Engine::start`: the conversation file is parsed once (1.4 MB: about 10 ms), the checkpoints and the history are only noted (opened when used), `session_started` and the status are sent. The status estimates the context from the messages' lengths (no tokenizer).
4. The initialize answer. Indexing earlier conversations for the history search and filling in vectors run on threads of their own afterwards (`start_history`, `chook-vectors`).

`session/history` sends each tool result as its one-line summary, not its output, so a 1.4 MB conversation is about 320 KB and answers in about 10 ms.

Saving: the conversation is saved after every round of tool calls and at the end of a turn, as two files (`conversations/ID.json` and `last.json`), each written to a temporary file, flushed to disk and renamed. The engine hands a copy to a `store::Saver`, whose thread (`chook-save`) does the writing: on a busy disk a flush took seconds, up to 99 s for one round of a 1.4 MB conversation, and the next request waited for it. When several states of a conversation wait, only the newest is written. Before the saved conversations are read (listing, resuming, deleting) and when the session ends, the engine waits until what was handed over is on disk (`Saver::flush`).

The desktop app shows "Loading the conversation… (N messages)" in the transcript from `session_started` until the history arrives, and says why when `session/history` fails, instead of an empty start page.

## Where state lives

| What | Where | Who writes it |
| --- | --- | --- |
| Settings, rules | `~/.config/chook/config.toml`, `.chook/config.toml` in a project | the user; the supervisor (`p` answers, `/login`) |
| MCP servers | `[mcp.servers]` in the config, `.mcp.json` in a project; approvals, servers switched off and the protocol era in `mcp/state.json`, the log in `mcp/mcp.log` (data folder) | the user; the engine |
| Keys | system keyring or chook's key file | the supervisor while the engine is locked |
| Conversations, audit log, input history | chook's data folder | the engine |
| Memory database (`memory/memory.db`) | chook's data folder | the engine; helpers write their workspace's region through `CHOOK_MEMORY_DIR` |
| Instruction files (`CHOOK.md`) | config folder, project | the user (read at the start, before the lock) |
| Helper workspaces | `workspaces_dir` | the supervisor (git, and the records in `.registry/`), each helper (its clone, or its folder of clones) |
| Temporary files | one private folder per process, see [Temporary files](#temporary-files) | the process that owns it |

The engine owns its state; clients see it only through commands, results and events. That is what lets a GUI, the terminal UI (with its helper panel, see [tui.md](tui.md)) and the workspace manager (`/workspaces` and `workspaces/*`, see [workspaces.md](workspaces.md)) share one engine without touching its files.

## Temporary files

chook never writes into the shared system temporary folder (`/tmp`, `%TEMP%`). Every process that needs temporary space (the editor file of Ctrl+G, a macOS screenshot on its way in, Neovim's colour export for `--import-theme`, and later command output or downloads) gets a folder of its own from `chook_core::scratch`:

| System | Folder |
| --- | --- |
| Linux | `$XDG_RUNTIME_DIR/chook/<id>/` when `XDG_RUNTIME_DIR` is private: a folder of the user's, mode 0700, on tmpfs (as systemd sets it up). Otherwise `<data dir>/tmp/<id>/`. |
| Windows, macOS, others | `<data dir>/tmp/<id>/` (on Windows `%APPDATA%\chook\tmp\<id>\`) |

- **Private.** `<id>` is the process ID and 16 random hex digits; the folder is 0700 and every file in it 0600 (Unix). Names of files in it carry 16 random hex digits as well (SipHash keyed with random numbers from the operating system), so nothing in it can be guessed or planted ahead of time. On Windows the data folder is the user's own.
- **Removed at the end.** `main` holds `scratch::guard()`, which removes the folder when `main` returns, whichever way the process ran (session, `chook serve`, supervisor, `chook memory`); paths that end with `std::process::exit` (the Windows warden, Ctrl+C during a login) call `scratch::cleanup()` first.
- **Leftovers of crashes.** While a process runs it holds a lock on `<id>/.lock` (`flock` on Unix, `LockFileEx` on Windows; the operating system drops it when the process dies, however it dies). The first use in a process, and the launcher after each session and the Windows warden after its sandboxed copy, remove every folder whose lock is free and older than a minute (a process that is creating its folder has not locked it yet). Locks decide, not process IDs: a reused process ID never makes a dead folder look alive, and the folders of chook processes running at the same time are never touched. Only names of the form `<digits>-<16 hex digits>` are considered.
- **A size limit.** A folder holds at most 256 MB (`scratch::LIMIT`). Beyond that new temporary files are refused, and chook says so once, in one line. Code that writes much into a temporary file asks first with `scratch::ensure_room(bytes)`.
- **Commands and MCP servers.** The model's commands get a `run-<random>` folder in the session's folder as their `HOME` and `TMPDIR` (writable in the runner's sandbox, and nothing else of the session's folder is), and each MCP server a `mcp-<server>-<random>` folder as its `TMPDIR` in the folder of the process that hosts it. They go with that process's folder; a killed session's or host's folder is swept like any other.
- **The sandbox.** `lockdown::restrict_with` creates the process's folder before the Landlock lock and adds it to the writable set; nothing else of `/tmp` or `$XDG_RUNTIME_DIR` is reachable, so a locked session cannot see other sessions' temporary files (with the data folder fallback they lie in the data folder, which every session may use anyway). Under the lock a session can empty its folder but not remove the folder itself, since that is a change to the folder above; the launcher or the next start removes the empty folder. Helpers are processes of their own and get their own folders (under `$XDG_RUNTIME_DIR`, or in their workspace's data folder). On Windows the folder lies in the data folder the AppContainer is granted, which is not sealed, so the sandboxed copy creates, uses and removes its folder there.

For code in chook:

| Call | What it gives |
| --- | --- |
| `scratch::file(prefix, ext)` | a new, empty `ScratchFile` `<prefix>-<random>.<ext>`, 0600; removed when dropped, or `keep()` it until the process ends |
| `scratch::dir(name)` | a new `ScratchDir` `<name>-<random>`, 0700; removed with its contents when dropped, or `keep()` it |
| `scratch::root()` | the process's folder (created on first use) |
| `scratch::ensure_room(bytes)` | fails when `bytes` more would go over the limit |
| `scratch::atomic_write(path, bytes)` | replaces `path` through a sibling `.<name>.chook-<random>.tmp`: written, `fsync`ed, renamed over it, the folder `fsync`ed; on failure the file is unchanged. `scratch::AtomicWrite` adds options: `keep_permissions()`, `private()` (0600), `permissions(p)`, `before_rename(f)` (sealing on Windows), `durable(false)` (no flushes, see below). Siblings older than an hour, left by a crash, are removed the first time a process writes into that folder. |

Conversations, workspace records, memory layer records, project definitions, the config file, instruction files, key files, the update check's cache and its record of a failed update, the AppImage's menu entries, the documents' and MCP servers' state files and the file tools' writes all go through `atomic_write`. A test (`crates/chook-core/tests/temp_files.rs`) fails when program code outside `scratch.rs` uses `std::env::temp_dir`, `tempfile::` or `TMPDIR`.

**Durable or not.** By default `atomic_write` flushes the sibling and, after the rename, its folder, so the new file survives a power loss too. On a busy disk a single flush can take half a second or more, so `AtomicWrite::durable(false)` skips both flushes: the rename is still atomic, a crash or kill of chook still leaves the old file or the new one, but after a power loss or a crash of the system the file may be the old one or empty. It is never the default, and only for state that chook rebuilds when it finds it missing or unreadable:

| Written without flushing | Why that is safe |
| --- | --- |
| A helper workspace's record (`.registry/<name>.json`) and its copy (`workspace.json`) while the workspace is created, queued, running, finished, renamed, taken in | An unreadable record counts as missing; `Workspaces::adopt` rebuilds it at the next start from the copy or from the clones. The helper's work is in its clone (git) and its conversation (flushed). Merged (also in part, with several repositories) and dropped are the user's decisions and are flushed. |
| The update check's cache (`update-check.json`) | Lost, it only means checking again. |

Everything else stays durable: conversations and `last.json`, the memory (muninn flushes its own files; `layer.json`), the config file, keys, instruction files, projects, the MCP approvals, the documents' state and the file tools' writes into the project. Besides, writes that change nothing are left out: a workspace record that would be the same apart from its time stamp is not written again, and a new workspace's record is written once, with its short name and session, instead of twice. A flush of the folder once per batch would not save anything here: a record and its copy lie in two folders, and nothing else writes several files into one folder at a time.

Not temporary in this sense, and so elsewhere: the local model's download, which is unpacked next to its final place in the memory folder (`models/<name>.partial`, renamed when complete: a rename cannot cross file systems), the launcher's restart file in the data folder, and text `chook memory edit` could not save, which it keeps in `<memory>/kept/` for the user (0600). On Windows the AppContainer's own `TEMP` (`%LOCALAPPDATA%\Packages\chook.…\AC\Temp`) stays set for system libraries; chook itself does not use it.
