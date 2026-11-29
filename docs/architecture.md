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

- **Commands** that change the session (send a message, retry, new/resume/rename conversation, set model, effort or mode, merge a helper) are queued and run one after the other on that task. A command sent during a turn waits for it.
- **Out of band**: cancelling a turn, answering an approval, the status, the helper commands (list, send a message, cancel, drop, events) and the memory commands (list, recall, get, remember, forget, promote, update) never wait for a turn.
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
- **The runner** (`chook __runner`, see [commands.md](commands.md)) runs the model's commands. The engine starts it before its own lock, with a setup that names the folders, the environment and the network of commands; it confines itself at once (on Linux: a user namespace where allowed, Landlock with execution allowed in the project, the toolchains and the system, a seccomp filter; on Windows the warden starts it in an AppContainer of its own) and from then on only starts, watches and ends commands, each in a process tree of its own (a pid namespace or process group, a job object), and reports their output and exit back. It exits, killing everything, when the engine's end of its pipe closes.
- **The supervisor** does what the locked engine may not: git, starting helpers, the user's editor (Ctrl+G), writing the user's config and key store, and fetching web pages for `web_fetch` (one address at a time, after the engine decided about the site; private addresses refused; see [web.md](web.md)) and running searches for `web_search`. The engine cuts the pages down itself, inside the lock. It is not locked, so it accepts only a fixed set of requests, checks every name and path, and never runs a shell or a command made from model text.
- **Helpers** are `chook serve --stdio` children of the supervisor, each locked into its own git clone. The supervisor sends the task, passes on messages sent to them, and relays their events (with `events` in its setup) as `helper_event` lines between its replies; the engine reports them as `helper` events tagged with the helper's short name. Their approval requests are relayed too: the engine hands them to a client that asked for them (the terminal UI does) and passes the answer back through the supervisor (`helper_approval`), or answers them `unavailable` itself; without a relay the supervisor answers `unavailable`.
- **The MCP host** (`chook __mcp-host`) is started before the lock too, when the session has [MCP servers](mcp.md): it starts the stdio servers (each in a Landlock fence of its own on Linux) and makes the HTTP requests, for the servers defined at the start only, and passes their messages to and from the engine as JSON lines. Without the lock it runs inside the engine's process. The protocol itself (eras, requests, cancellation) is the engine's (`chook_core::mcp`).
- **A GUI** runs as its own, unconfined process (GPU drivers, display sockets) and talks to `chook serve --stdio`. It holds no file tools: everything that touches the project goes through the locked engine.

## Memory

`chook_core::memory::session::SessionMemory` is a session's memory ([memory.md](memory.md)). `start_tools` (in the `chook` binary, also for `chook serve`) opens it before the Landlock lock: the instruction files (the user's `CHOOK.md` in the config folder is unreadable afterwards), the context (the project from the root; the workspace when chook runs in one or as a helper; the agent's name) and the knowledge layers in `<data dir>/memory/`, one muninn database each (global, per project, per workspace, per agent), which a process opens only for the moment it needs one, so the main session and helpers take turns. The main session keeps the whole memory folder in the lock's read-write set; a helper only its workspace and agent layers, with the global and project layers and the local model read-only. After the lock, `SessionMemory::start` loads the local embedding model in the background and fills in missing vectors. It goes to the agent, and from there into the engine's shared state.

- The agent puts the instruction files and the memory index into the system prompt and offers the memory tools; calls are decided under the permission class `memory` (`read`, `write`) like any other tool call, so the terminal and `chook serve` behave the same.
- The engine serves `/memory` and the `memory/*` protocol methods out of band, deletes a workspace's notes on `helpers/drop`, and after a merge asks (an approval request with `choices`) whether to keep the helper's notes. Reminders a tool call brings up are added to its result.
- The supervisor passes the memory folder, the workspace name and the helper's name to each helper (`CHOOK_MEMORY_DIR`, `CHOOK_MEMORY_WORKSPACE`, `CHOOK_MEMORY_AGENT`); the helper opens its workspace and agent layers for writing and the others read-only, and adds exactly those folders to its own Landlock rules.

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

The engine owns its state; clients see it only through commands, results and events. That is what lets a GUI, the terminal UI (with its helper panel, see [tui.md](tui.md)) and the workspace manager (`/workspaces` and `workspaces/*`, see [workspaces.md](workspaces.md)) share one engine without touching its files.
