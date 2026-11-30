# Hooks

Hooks are commands of your own that chook runs when something happens in a session: before the model's tool call runs (to refuse it), after it ran (to format the file the model wrote, run a linter), when you send a question (to add context), when a conversation starts, when a turn ends, and when a helper agent starts or stops.

```toml
# ~/.config/chook/config.toml

# Format every Rust file the model writes or edits.
[[hooks]]
event = "PostToolUse"
match = "write|edit:**/*.rs"
run = "rustfmt --edition 2024 {path}"

# Never let the model touch lock files.
[[hooks]]
name = "no-lock-files"
event = "PreToolUse"
match = "write|edit:**/*.lock"
run = "echo 'lock files are generated: change the manifest instead' >&2; exit 2"

# Tell the model which branch it is on.
[[hooks]]
event = "SessionStart"
run = "git branch --show-current"
```

Hooks run in the same sandbox as the model's commands ([commands.md](commands.md#the-sandbox)): they can read and change the project, read and run the system's programs and your toolchains, see nothing else of your home folder, and have no network unless `[run] network` says otherwise. Each one gets the event as JSON on stdin and answers with its exit code and, if it wants, JSON on stdout.

## What hooks can and cannot do

They can:

- **refuse** a tool call (`PreToolUse`) or a question (`UserPromptSubmit`), with a reason the model or you see;
- **add text to the model's context**: for the next question (`SessionStart`), with the question (`UserPromptSubmit`), or after a tool's result (`PostToolUse`, e.g. what a linter said);
- **change files in the project**, like any command in the sandbox (a formatter);
- **report** something to you in their line (`message`).

They cannot:

- **allow** anything. A hook that answers `allow` only says it has no objection: the call still goes through your mode and rules, and asks you where they say so. Deny rules, plan mode and the sandbox hold whatever a hook says. So no hook, and certainly no project's, is a way around your permissions.
- reach outside the sandbox: your home folder, chook's own files (config, keys, audit log), the network when it is off. On a system where commands are not sandboxed (macOS, `--no-lockdown`, Linux without Landlock), your own hooks run as you, and a project's hooks do not run at all.
- see the model's full answer or the conversation; they get the event's fields below.
- ask you anything: stdin holds the event, and there is no terminal.
- change the tool call's arguments. A `PreToolUse` hook refuses or lets it go on.

## Events

| Event | When | `match` names | Can refuse | Can add context |
|-------|------|---------------|------------|-----------------|
| `PreToolUse` | before a tool call is decided and runs | tools, paths, command lines | yes: the call does not run, the model gets the reason | no |
| `PostToolUse` | after a tool call ran (not when it was refused or declined) | tools, paths, command lines | no; exit 2 is a note for the model | yes, after the tool's result |
| `UserPromptSubmit` | a question goes to the model | (no `match`) | yes: the question is not sent and comes back to the input box | yes, with the question |
| `SessionStart` | the session starts, `/clear` starts a new conversation, `/resume` opens one | (no `match`) | no | yes, with the next question |
| `Stop` | a turn ended (answered, stopped, failed) | (no `match`) | no | no |
| `HelperStart` | a helper agent started working | the helper's name | no | no |
| `HelperStop` | a helper finished, failed, timed out or was stopped | the helper's name | no | no |

`PreToolUse` and `PostToolUse` see every tool call the model makes: the file tools, `run_command`, MCP tools, the memory tools, `web_fetch` and `web_search`, starting helpers, merges, `use_skill`. The engine's own tools on the conversation itself (`search_conversation`, `search_history`, `read_turn` and the task list's `update_tasks`) run no hooks: they change no file and reach nothing outside chook. What a `PostToolUse` hook does to the file a file tool changed counts as part of that change for `/undo` and `/rewind` ([agent.md](agent.md#undoing-changes-checkpoints)): it is taken back with it instead of being reported as changed by something else.

## Settings

Each hook is a `[[hooks]]` table:

| Key | Meaning |
|-----|---------|
| `event` | One of the events above (required). |
| `run` | The command line (required), run by the commands' shell (`[run] shell`: `/bin/sh -c`, or `cmd.exe` on Windows) in the project's first folder. `{path}` is the absolute path of the file of a file tool's call, `{tool}` the tool's name, `{event}` the event, each quoted for the shell; `{{` and `}}` are braces. |
| `match` | Which calls it is about (default: all of the event). See below. |
| `name` | Its name in lines, lists and the audit log (default `<event>-<n>`). |
| `timeout` | Seconds before it is stopped with everything it started (default 60, at most 600). |
| `fail` | What a hook that fails (an exit code other than 0 and 2, a time-out, a command that cannot start) means for an event it could refuse: `"open"` (default: nothing, the call goes on) or `"closed"` (refused). |

Hooks of the same event run one after the other: yours first, in the order of your config file, then the project's. The first that refuses ends it; the ones after it do not run. They run while the turn waits, so keep them quick. Ctrl+C (Esc in the desktop app) stops a running hook with the answer.

`project_hooks = false` at the top of your config file ignores every project's hooks. `--no-hooks` (also for `chook serve`) runs none in one session.

### `match`

`SELECTORS[:GLOB]`, much like a permission rule ([permissions.md](permissions.md#rules)):

- `SELECTORS` is one or more permission classes or tool names, separated by `|`: `edit`, `write|edit`, `delete`, `run`, `mcp`, `memory`, `spawn`, `web`, `read_file`, `mcp__github__*`, or `*` for every tool.
- `GLOB` is matched against the call's path for `read`, `write`, `edit` and `delete` (relative to the project, or absolute; `*` stays within a folder, `**` spans folders, a folder covers what is in it), the command line for `run` (`*` matches anything, spaces included), `<server>:<tool>` for `mcp`, the site for `web` (`web:*.github.com`, or `web:search` for searching), and the helper's name for `HelperStart` and `HelperStop`.

| `match` | Fits |
|---------|------|
| `write\|edit:**/*.rs` | writing or editing any Rust file |
| `edit:src` | editing anything in `src/` |
| `run:git push*` | `run_command` with a line starting `git push` |
| `mcp:github:create_*` | the `github` server's `create_` tools |
| `docs-*` (for `HelperStart`) | helpers named `docs-…` |

## Input

A hook's stdin is one JSON object. Every event has:

| Field | |
|-------|---|
| `event` | the event |
| `hook` | the hook's name |
| `cwd` | the folder it runs in |
| `session_id` | the conversation's id, once it was saved |

and its own fields:

| Event | Fields |
|-------|--------|
| `PreToolUse` | `tool`, `class` (the permission class), `arguments` (as the model sent them), `path` and `abs_path` (file tools), `command` (`run_command`), `mcp` (`server:tool`) |
| `PostToolUse` | the same, and `result` (what the model got, at most 4000 bytes) and `outcome` (`done` or `failed`) |
| `UserPromptSubmit` | `prompt`, `attachments` (how many files), `model` |
| `SessionStart` | `source` (`start`, `new`, `resume`), `model`, `messages` |
| `Stop` | `outcome` (`answer`, `stopped`, `quit`, `rounds`, `error`), `answer` (at most 4000 bytes), `model`, `error` |
| `HelperStart`, `HelperStop` | `helper`, `workspace`, `state`, `model` |

```json
{"event":"PostToolUse","hook":"fmt","cwd":"/home/me/src/app","tool":"edit_file","class":"edit","arguments":{"path":"src/parse.rs","old":"…","new":"…"},"path":"src/parse.rs","abs_path":"/home/me/src/app/src/parse.rs","result":"Edited `src/parse.rs` (+1 -1 lines).","outcome":"done"}
```

## Answers

| Exit code | Means |
|-----------|-------|
| 0 | Fine. stdout may hold a JSON answer (below). For `UserPromptSubmit` and `SessionStart`, any other text on stdout is context for the model. |
| 2 | Refused (`PreToolUse`, `UserPromptSubmit`): stderr is the reason. For `PostToolUse`, stderr is a note for the model after the tool's result (a linter's complaint). For the other events, it is shown to you. |
| anything else | The hook failed: a warning with the first line of stderr; with `fail = "closed"` the call or question is refused. |

The JSON answer on stdout, every field optional:

```json
{"decision": "deny", "reason": "the release branch is frozen", "context": "text for the model", "message": "text for you"}
```

- `decision`: `deny` refuses (`PreToolUse`, `UserPromptSubmit`; for `PostToolUse` the `reason` becomes a note for the model); `allow` changes nothing (see above).
- `context`: added to the model's context (`UserPromptSubmit`, `SessionStart`, `PostToolUse`).
- `message`: shown in the hook's line.

Claude Code's names are understood too, so many of its hooks work unchanged: `"block"` and `"approve"` for `decision`, `additionalContext`, `systemMessage`, and the same inside `hookSpecificOutput` (`permissionDecision`, `permissionDecisionReason`). Its events with other names (`Notification`, `PreCompact`, `SubagentStop`, …) do not exist in chook.

What the model gets is marked with the hook's name: `[from the hook \`fmt\`]`. A refused call's result says `Not run: the user's hook \`no-lock-files\` refused this call: <reason>`.

## A project's hooks

A project can bring hooks in its `.chook/config.toml`, in the same form. **They do not run until you approve them**, because a project must never start programs on your computer just by being opened. At the start chook says which ones wait:

```
the project has 1 hook that does not run until you approve it: fmt (/hooks)
```

`/hooks` lists every hook with its event, `match`, command, origin and state; `/hooks approve NAME` (or `all`) shows exactly what a hook would run and when, and asks. The approval is kept in chook's data folder (`hooks/state.json`) for this project and exactly this definition: when the project changes its event, `match`, command, time limit or `fail`, it waits for approval again. Nothing in the project can approve anything, and the model has no tool for it. In the desktop app, the menu (≡) lists hooks that wait ("Approve hook NAME…") and shows the same before it approves.

A project's hooks run in the sandbox like yours, only after yours, and never on a system without a command sandbox. `project_hooks = false` in your config ignores them all.

Helpers run your hooks in their copy of the project; a project's hooks there only once approved for the project.

## In the chat

Each hook that runs gets a line of its own, like a tool call:

```
 ● hook `fmt` (PostToolUse)
   ⎿ ok · 0.2 s · added context
 ● hook `no-lock-files` (PreToolUse)
   ⎿ refused: lock files are generated: change the manifest instead
```

The desktop app shows the same as a tool card with a lightning icon. `chook serve` reports each as `tool_started` and `tool_finished` lines with tool `hook`, then a `hook_finished` event with the details ([protocol.md](protocol.md#hooks)).

## The audit log

Every hook that runs is a line in `audit.log` ([permissions.md](permissions.md#the-audit-log)), with the event, what it was about, the command line, how it ended and what it decided:

```json
{"time":"2026-11-30T10:12:44.020Z","tool":"hook:PreToolUse","paths":["deps.lock"],"outcome":"denied","bytes":0,"detail":"lock files are generated: change the manifest instead","decision":"denied","rule":"hook no-lock-files","source":"user /home/me/.config/chook/config.toml:8","command":"echo 'lock files are generated: change the manifest instead' >&2; exit 2","cwd":".","id":4,"exit":2,"ended":"exit 2","duration_ms":21}
```

## When hooks do not run

- commands are off in the session (`[run] enabled = false`, a plain chat, chook started in your home folder or in `/`): hooks run through the command runner, so none run, and chook says so once;
- `--no-hooks`;
- a project's hook that is not approved, or on a system without a command sandbox.

## Examples

Run the tests of the crate the model just changed, and tell the model what failed:

```toml
[[hooks]]
name = "tests"
event = "PostToolUse"
match = "edit|write:crates/**/*.rs"
run = "cargo test -q --offline 2>&1 | tail -20 >&2; test ${PIPESTATUS[0]} -eq 0 || exit 2"
timeout = 300

[run]
shell = "bash"
```

Refuse `git push` in any form a rule might miss, reading the command from stdin:

```toml
[[hooks]]
event = "PreToolUse"
match = "run"
run = "grep -q '\"command\":\"[^\"]*git[^\"]*push' && { echo 'no pushing from chook' >&2; exit 2; } || true"
```

Add the open ticket to every question:

```toml
[[hooks]]
event = "UserPromptSubmit"
run = "cat .ticket 2>/dev/null"
```
