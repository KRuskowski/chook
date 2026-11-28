# Architecture

chook is a Cargo workspace of three crates and, at run time, up to four kinds of processes. This page is for people working on chook or building a client for it.

## Crates

| Crate | What it holds | Depends on |
| --- | --- | --- |
| `crates/chook-protocol` | The protocol types: JSON-RPC 2.0 envelope, method names, params, results, events. serde only; JSON Schema generation behind the `schema` feature. | serde, serde_json |
| `crates/chook-core` | The engine library: config, providers and presets, keys and login, the OpenAI and Claude clients, the chat and agent loop (`engine`, `chat`, `agent`), file tools, permissions and settings, sandbox and Landlock lockdown, saved conversations, the memory store (facts kept across sessions, not yet wired into the chat), the supervisor and helper workspaces, effort and model tables. Nothing in it draws on a terminal, except the login prompts. | chook-protocol |
| `crates/chook` | The `chook` program: command line, terminal UI (input box, pickers, renderer, spinner, themes, mascot), the approval prompt, `chook serve`, and the hidden `chook __supervisor` entry. | chook-core, chook-protocol |

A desktop app depends on `chook-protocol` only and talks to `chook serve --stdio`; it never links the engine.

## The engine

`chook_core::engine::Engine` runs one session: the conversation, model, effort, mode, file tools and helpers. `Engine::start` spawns a tokio task that owns the session; the handle is cheap to clone.

- **Commands** that change the session (send a message, retry, new/resume/rename conversation, set model, effort or mode, merge a helper) are queued and run one after the other on that task. A command sent during a turn waits for it.
- **Out of band**: cancelling a turn, answering an approval, the status and the helper commands (list, send a message, cancel, drop, events) never wait for a turn.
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
  │ workspaces, helpers, the editor, saving logins and rules    │
  └──────────┬────────────────────────────┬─────────────────────┘
             │ JSON-RPC (chook serve)     │ JSON-RPC (chook serve)
  ┌──────────▼───────────┐     ┌──────────▼───────────┐
  │ helper "login"       │     │ helper "docs"        │
  │ LOCKED to its clone  │ ... │ LOCKED to its clone  │
  │ and its .chook folder│     │ and its .chook folder│
  └──────────────────────┘     └──────────────────────┘
```

- **The engine process** (the terminal chook, or `chook serve`) loads the config and the key, starts the supervisor and applies Landlock while it is still single-threaded; only then does the tokio runtime start. From then on it can reach only the project, chook's data folder and the extra folders of the settings, and it cannot start programs.
- **The supervisor** does what the locked engine may not: git, starting helpers, the user's editor (Ctrl+G), writing the user's config and key store. It is not locked, so it accepts only a fixed set of requests, checks every name and path, and never runs a shell or a command made from model text.
- **Helpers** are `chook serve --stdio` children of the supervisor, each locked into its own git clone. The supervisor sends the task, passes on messages sent to them, and relays their events (with `events` in its setup) as `helper_event` lines between its replies; the engine reports them as `helper` events tagged with the helper's short name. Their approval requests are relayed too: the engine hands them to a client that asked for them (the terminal UI does) and passes the answer back through the supervisor (`helper_approval`), or answers them `unavailable` itself; without a relay the supervisor answers `unavailable`.
- **A GUI** runs as its own, unconfined process (GPU drivers, display sockets) and talks to `chook serve --stdio`. It holds no file tools: everything that touches the project goes through the locked engine.

## Where state lives

| What | Where | Who writes it |
| --- | --- | --- |
| Settings, rules | `~/.config/chook/config.toml`, `.chook/config.toml` in a project | the user; the supervisor (`p` answers, `/login`) |
| Keys | system keyring or chook's key file | the supervisor while the engine is locked |
| Conversations, audit log, input history, memory database | chook's data folder | the engine |
| Helper workspaces | `workspaces_dir` | the supervisor (git), each helper (its clone) |

The engine owns its state; clients see it only through commands, results and events. That is what lets a GUI, the terminal UI (with its helper panel, see [tui.md](tui.md)) and later a workspace manager share one engine without touching its files.
