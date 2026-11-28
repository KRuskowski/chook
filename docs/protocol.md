# The chook engine protocol

`chook serve --stdio` runs chook's engine as a JSON-RPC 2.0 server on stdin and stdout. A program that wants to drive chook (a desktop app, an editor plugin, a script, chook's own supervisor running a helper agent) starts it as a child process, writes requests to its stdin and reads responses and events from its stdout. The types are in the `chook-protocol` crate, the only chook crate a client needs; JSON Schemas of them are in [protocol/](protocol/).

`scripts/serve-client.py` is a small client written with Python's standard library only, and `crates/chook/tests/serve.rs` is one in Rust; both are good starting points.

## Starting the server

```sh
chook serve --stdio [options]
```

The options are the session options of the command line: `-p/--provider`, `-m/--model`, `--url`, `-s/--system`, `-e/--effort`, `--reasoning`, `-t/--temperature`, `--max-tokens`, `-c/--continue`, `-r/--resume ID`, `--chat`, `--mode`, `--root`, `-y/--yes`, `--allow/--ask/--deny RULE`, `--allow-secrets`, `--no-lockdown`. Keys and the config file are found as for `chook` itself (`CHOOK_API_KEY`, `CHOOK_CONFIG`, the keyring).

Like agent mode in the terminal, the server loads the config and the key, starts the helper supervisor and locks itself into the project folder with Landlock (Linux) before it reads anything. So the engine process can read and write the project, chook's data folder and nothing else; it cannot start programs, and with `network = "provider"` it can only reach the provider. A GUI that talks to it can run unconfined (it needs the GPU and the display) without giving the file tools any more reach.

stderr is a log: the agent status line at the start (`agent mode · root ... · Landlock fully enforced (ABI 7) · ...`) and an `error: ...` line for every turn that fails. Clients may show it or drop it.

## Framing

One JSON-RPC message per line: compact UTF-8 JSON, ended by `\n`, in both directions. JSON text never contains a raw line break (line breaks inside strings are escaped as `\n`), so every line is exactly one message, and every language can read the stream with its standard line reader and JSON parser. The stream can be logged, grepped and replayed with ordinary text tools.

LSP-style `Content-Length` headers would also work, but they buy nothing when the payload is always one JSON value and cost every client a framing parser; the helper supervisor already speaks JSON lines.

Empty lines are ignored. A line that is not a JSON-RPC message gets an error response with id `null` (code `-32700`).

## Lifecycle

1. The client sends `initialize` with the protocol version it speaks. Anything else first is answered with error `-32002`.
2. The server answers with its capabilities, the provider's models, the session's status and how the engine is confined. Only then do events start; the first is `session_started`.
3. The client sends requests; the server answers each (in any order: match them by id) and sends `event` notifications as the session works.
4. `shutdown` stops running helpers (their workspaces stay), ends the supervisor and the process. Closing stdin does the same.

Commands that change the session (`turn/send`, `turn/retry`, `session/*`, `model/set`, `effort/set`, `mode/set`, `helpers/merge`) run one after the other on the engine, in the order they arrived; one sent while a turn runs waits for the turn. `turn/cancel`, `approval/answer`, `status` and the other `helpers/*` methods (including `helpers/approve` and `helpers/rename`) are answered at once, also during a turn.

## Methods

Client to server. "Changed" is `{"notices": [{"kind": "note"|"warning"|"error"|"approval", "text": "..."}]}`: what to tell the user, in order.

| Method | Params | Result |
| --- | --- | --- |
| `initialize` | `{protocol_version, client_name?, client_version?, list_models?, helper_approvals?}` | `{protocol_version, server_version, capabilities: {approvals, helpers, reasoning, helper_approvals}, models: [ModelInfo], models_error?, status: Status, sandbox: SandboxReport}` |
| `shutdown` | none | `{}`; the process exits after it |
| `status` | none | `Status` |
| `session/new` | none | `SessionInfo`: a new, empty conversation (the old one stays saved) |
| `session/resume` | `{id?}` | `SessionInfo`; without an id, the most recent conversation |
| `session/list` | none | `{sessions: [{id, title, updated, model, provider, messages, root?}]}`, newest first |
| `session/rename` | `{name}` | `SessionInfo` |
| `turn/send` | `{text}` | `{queued}`; the turn runs in the background, its events end with `turn_finished` |
| `turn/retry` | none | `{queued}`: drops the last answer and asks the last question again |
| `turn/cancel` | none | `{}`: stops what the running turn waits for (see below) |
| `approval/answer` | `{id, decision, reason?}` | `{}`; error `-32000` for an id nobody waits for |
| `model/list` | `{refresh?, wait_secs?}` | `{models: [ModelInfo]}` |
| `model/set` | `{model, effort?}` | Changed |
| `effort/set` | `{effort}` | Changed; the level is moved to one the model takes |
| `mode/set` | `{mode}` | Changed |
| `helpers/list` | none | `{helpers: [HelperInfo], unavailable?, workspaces_dir?}` |
| `helpers/send` | `{name, text}` | `{}`: a message for a running helper, answered in a turn of its own |
| `helpers/cancel` | `{name}` | `{}`: stops a helper; what it changed so far is committed in its workspace |
| `helpers/merge` | `{name}` | Changed; shows the helper's changes as an `approval_requested` and merges on a yes |
| `helpers/drop` | `{name}` | Changed; deletes a finished helper's workspace (ask the user first) |
| `helpers/events` | `{name, limit?}` | `{events: [Event]}`: the newest events of a helper of this session (default 50) |
| `helpers/approve` | `{name, id, decision, reason?}` | `{}`: answers a helper's approval request (see [Helpers' approvals](#helpers-approvals)) |
| `helpers/rename` | `{name, new_name}` | Changed; a new short name for a helper of this session (the old one keeps working) |

`name` of a helper is its short name (`login`) or its workspace name (`myproject-login`). A short name is lower-case letters, digits and dashes, starting with a letter, at most 24 characters.

Values: `effort` is `low`, `medium`, `high`, `xhigh` or `max`; `mode` is `chat`, `plan`, `ask`, `auto-edit` or `yolo`; `decision` is `yes`, `session`, `permanent`, `no`, `decline`, `quit` or `unavailable` (the letters `y`, `s`, `p`, `n`, `d`, `q` of the terminal prompt are accepted too).

`ModelInfo` is `{id, tier?, levels, default_level?, start_level?, price?: {input, output}, current}`; tiers are `light`, `standard`, `frontier`, prices are dollars per million tokens.

`Status` is `{model, effort?, effort_wanted?, provider, mode, tools, busy, helpers: [name], budget: {spend?, max?}, session_cost?, last?: Usage, conversation?, title?}`.

`SandboxReport` is `{root?, locked, lock, network?, status_line?, helpers, helpers_note?}`.

`HelperInfo` is `{workspace, short_name?, state, model?, task, elapsed_secs?, files_changed?, error?, summary?, this_session, path?}`; states are `created`, `queued`, `running`, `done`, `failed`, `timeout`, `interrupted`, `merged`.

### Cancelling

`turn/cancel` stops what the turn waits for at that moment: the model's answer (the turn ends with outcome `stopped`, keeping what arrived), an approval (answered `quit`, the turn ends with `quit`), or `wait_agents` (the wait ends and the model carries on with the helpers still running, as Ctrl+C does in the terminal). A cancel that comes while a tool runs stops the next of those waits in the same turn.

### Approvals

When a call needs the user's yes, the engine sends `approval_requested` and waits. The request carries what the terminal shows: `title` (`edit_file calc.py`), `summary` (`Edit calc.py (+1 -1)`), `diff`, the question `verb` (`apply?`, `read?`, `start it?`, `merge?`), the permission `class`, the `target` an `s` answer covers (`edit of calc.py`), the `answers` that make sense, the `session_rule` an `s` adds and the `permanent_rule` a `p` writes to `permanent_file`. Ask for confirmation before sending `permanent`. The engine reports the rule it added as a notice of kind `approval`. A client that cannot ask anybody answers `unavailable`; the model is then told that the user has to allow such changes beforehand.

### Helpers' approvals

A helper agent runs with `--yes`, so it asks only where an `ask` rule says so. Its `approval_requested` arrives like all of its events, inside a `helper` event: `{"type": "helper", "name": "login", "workspace": "myproject-login", "event": {"type": "approval_requested", "id": 3, ...}}`. The `id` is the helper's own; it has nothing to do with the ids of the session's approvals.

- A client that sends `helper_approvals: true` in `initialize` (and gets `capabilities.helper_approvals: true` back, which needs helpers in the session) answers such a request with `helpers/approve {name, id, decision, reason?}`. The helper waits for the answer, up to its time limit. `decision` is as for `approval/answer`, except that `permanent` is refused: the rule would go into the user's config without the user seeing it written; use `session` instead. An `id` the helper does not wait for (answered already, or never asked) is an error, so a late answer cannot disturb the helper.
- Without it, the engine answers every helper request `unavailable` at once, as chook always did; the helper then skips that call and says so.

Either way the helper's `approval_resolved` follows, also inside a `helper` event. The terminal chat asks for them; its helper panel shows who waits.

## Events

Server to client: `{"jsonrpc": "2.0", "method": "event", "params": {"type": "...", ...}}`. Clients ignore types and fields they do not know.

| `type` | Fields | When |
| --- | --- | --- |
| `session_started` | `id?, title?, resumed, messages, notes` | at the start, after `session/new` and `session/resume`; `notes` are lines for under the banner (agent status, recap) |
| `user_message` | `text` | the question went into the conversation |
| `request_started` | `model` | a request to the model began (show a spinner) |
| `tool_preparing` | `name` | the model started writing a tool call |
| `reasoning_delta` | `text` | a piece of the model's reasoning |
| `assistant_delta` | `text` | a piece of the answer (Markdown) |
| `request_finished` | `interrupted` | the request ended; this round's answer is complete |
| `tools_started` | `count` | a round of tool calls begins |
| `tools_finished` | | the round is over |
| `tool_started` | `id, tool, label, step` | a line of work: a tool call, or a step under it (`step`: writing an approved change) |
| `tool_finished` | `id, outcome, title?, detail?, tool?` | the line's final form: `title` is the call (`read src/main.rs`), `detail` the result (`120 lines`); outcome `done`, `failed` or `skipped` |
| `tool_cleared` | `id` | the line goes away without a final form (a diff follows) |
| `change_shown` | `title, summary, diff` | a change applied without asking |
| `approval_requested` | see above | the engine waits for `approval/answer` |
| `approval_resolved` | `id, decision` | answered (by the client, or by a cancel) |
| `turn_finished` | `outcome, model, usage, budget, interrupted, added, nothing, returned?, retry, max_rounds, error?` | the turn is over; outcome `answer`, `stopped`, `quit`, `rounds` or `error` |
| `status_changed` | `Status` | model, effort, mode, budget, cost or helpers changed |
| `helper_update` | `name, workspace, state, model?, text?, outcome?` | a helper was queued, started, finished or renamed (`text`: `myproject-login finished · 2 files changed`, only when it finished) |
| `helper` | `name, workspace, event` | an event of a helper agent, as its own engine sent it |
| `notice` | `kind, text` | something to tell the user: `note`, `warning`, `error` or `approval` |
| `error` | `message` | something failed outside a turn |

`usage` is `{prompt_tokens?, completion_tokens?, cache_read?, cache_write?, cost?, elapsed_ms}` for all requests of the turn together; `budget` is the key's spend and limit including this turn, when the provider reports them. With `nothing`, the turn stopped or failed before anything came back, and the question was taken out of the conversation again (`returned` holds it, for the input box).

## Example

`>` is what the client sends, `<` what it reads (events shortened).

```text
> {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1,"client_name":"demo"}}
< {"jsonrpc":"2.0","id":1,"result":{"protocol_version":1,"server_version":"0.1.0","capabilities":{"approvals":true,"helpers":true,"reasoning":false},"models":[{"id":"gemini","tier":"standard","levels":["low","high"],"start_level":"low","current":true}],"status":{"model":"gemini","provider":"work","mode":"ask","tools":true,"busy":false,"helpers":[]},"sandbox":{"root":"/home/me/app","locked":true,"lock":"Landlock fully enforced (ABI 7)","helpers":true}}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"session_started","resumed":false,"messages":0,"notes":["agent mode · root /home/me/app · ask · Landlock fully enforced (ABI 7)"]}}
> {"jsonrpc":"2.0","id":2,"method":"turn/send","params":{"text":"fix add in calc.py"}}
< {"jsonrpc":"2.0","id":2,"result":{"queued":false}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"user_message","text":"fix add in calc.py"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"request_started","model":"gemini"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"request_finished","interrupted":false}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"tools_started","count":1}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"approval_requested","id":1,"title":"edit_file calc.py","summary":"Edit calc.py (+1 -1)","diff":"--- a/calc.py\n+++ b/calc.py\n...","verb":"apply?","class":"edit","target":"edit of calc.py","answers":["yes","session","permanent","no","decline","quit"],"session_rule":"allow edit:calc.py","permanent_rule":"allow = [\"edit:~/app/calc.py\"]","permanent_file":"/home/me/.config/chook/config.toml"}}
> {"jsonrpc":"2.0","id":3,"method":"approval/answer","params":{"id":1,"decision":"yes"}}
< {"jsonrpc":"2.0","id":3,"result":{}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"approval_resolved","id":1,"decision":"yes"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"tool_started","id":"t2","tool":"write","label":"writing calc.py","step":true}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"tool_finished","id":"t2","outcome":"done","detail":"Edited `calc.py` (+1 -1 lines).","tool":"write"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"tools_finished"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"request_started","model":"gemini"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"assistant_delta","text":"Done: add "}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"assistant_delta","text":"now adds."}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"request_finished","interrupted":false}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"turn_finished","outcome":"answer","model":"gemini","usage":{"prompt_tokens":1630,"completion_tokens":52,"cache_read":0,"cost":0.0004,"elapsed_ms":2310},"budget":{"spend":1.2504,"max":50.0},"interrupted":false,"added":true,"nothing":false,"retry":false,"max_rounds":30}}
> {"jsonrpc":"2.0","id":4,"method":"shutdown"}
< {"jsonrpc":"2.0","id":4,"result":{}}
```

## Errors

| Code | Meaning |
| --- | --- |
| `-32700` | the line is not a JSON-RPC message |
| `-32600` | invalid request (a second `initialize`, an unsupported protocol version) |
| `-32601` | no such method |
| `-32602` | the params do not fit the method |
| `-32603` | internal error |
| `-32000` | the request was understood but failed; the message says why |
| `-32002` | a request before `initialize` |

## Versioning

`protocol_version` is a single integer, now `1`. The client sends the version it speaks in `initialize`; the server refuses a version it does not speak (error `-32600`) and answers with its own.

The version goes up only for a change that breaks existing clients: a method, field or event type removed or renamed, a field's meaning or type changed, a required param added. Within a version, chook only adds: new methods, new optional params, new result fields, new event types and new fields on existing events, new values of open enumerations such as notice kinds. So a client must ignore unknown fields and event types, and should treat an unknown enumeration value as the most neutral one it knows.

The JSON Schemas in [protocol/](protocol/) are generated from the `chook-protocol` crate (`cargo run -p chook-protocol --features schema --example schema`) and checked by its tests (`cargo test -p chook-protocol --features schema`).
