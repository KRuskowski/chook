# The chook engine protocol

`chook serve --stdio` runs chook's engine as a JSON-RPC 2.0 server on stdin and stdout. A program that wants to drive chook (a desktop app, an editor plugin, a script, chook's own supervisor running a helper agent) starts it as a child process, writes requests to its stdin and reads responses and events from its stdout. The types are in the `chook-protocol` crate, the only chook crate a client needs; JSON Schemas of them are in [protocol/](protocol/).

`scripts/serve-client.py` is a small client written with Python's standard library only, and `crates/chook/tests/serve.rs` is one in Rust; both are good starting points.

## Starting the server

```sh
chook serve --stdio [options]
```

The options are the session options of the command line: `-p/--provider`, `-m/--model`, `--url`, `-s/--system`, `-e/--effort`, `--reasoning`, `-t/--temperature`, `--max-tokens`, `-c/--continue`, `-r/--resume ID`, `--chat`, `--mode`, `--root`, `-P/--project NAME`, `--add-dir DIR`, `--add-dir-read-only DIR`, `-y/--yes`, `--allow/--ask/--deny RULE`, `--allow-secrets`, `--no-lockdown`, `--no-memory`, `--no-hooks`. Keys and the config file are found as for `chook` itself (`CHOOK_API_KEY`, `CHOOK_CONFIG`, the keyring).

Like agent mode in the terminal, the server loads the config and the key, starts the helper supervisor and locks itself into the project folder with Landlock (Linux) before it reads anything. So the engine process can read and write the project, chook's data folder and nothing else; it cannot start programs (the model's commands go to the runner it started before the lock, see [commands.md](commands.md)), and with `network = "provider"` it can only reach the provider. A GUI that talks to it can run unconfined (it needs the GPU and the display) without giving the file tools any more reach.

stderr is a log: the agent status line at the start (`agent mode · root ... · Landlock fully enforced (ABI 7) · ...`) and an `error: ...` line for every turn that fails. Clients may show it or drop it.

## Framing

One JSON-RPC message per line: compact UTF-8 JSON, ended by `\n`, in both directions. JSON text never contains a raw line break (line breaks inside strings are escaped as `\n`), so every line is exactly one message, and every language can read the stream with its standard line reader and JSON parser. The stream can be logged, grepped and replayed with ordinary text tools.

LSP-style `Content-Length` headers would also work, but they buy nothing when the payload is always one JSON value and cost every client a framing parser; the helper supervisor already speaks JSON lines.

Empty lines are ignored. A line that is not a JSON-RPC message gets an error response with id `null` (code `-32700`).

## Lifecycle

1. The client sends `initialize` with the protocol version it speaks. Anything else first is answered with error `-32002`.
2. The server answers at once with its capabilities, the session's status and how the engine is confined. Only then do events start; the first is `session_started`. The provider's models follow in a `models_changed` event (a gateway that has to wake up can take a minute to list them).
3. The client sends requests; the server answers each (in any order: match them by id) and sends `event` notifications as the session works.
4. `shutdown` stops running helpers (their workspaces stay), ends the supervisor and the process. Closing stdin does the same.

Requests are answered in any order. Commands that change the session run one after the other on the engine, in the order they arrived; reads never wait for a turn. See [During a turn](#during-a-turn) for which is which.

## During a turn

The engine runs a turn (and a compaction, a merge it waits on the user for, a model switch) as one job, which can take minutes in a long agent turn. What a request does meanwhile depends on what it is:

**Reads answer at once, also during a turn.** `status`, `session/list`, `session/history`, `session/context`, `session/checkpoints`, `session/rewind` with `dry_run: true`, `history/search`, `model/list`, `helpers/list`, `helpers/events`, `board/list`, `memory/list`, `memory/recall`, `memory/get`, `memory/layers`, `memory/graph`, `workspaces/list`, `workspaces/get`, `instructions/list`, `instructions/read`, `files/read`, `documents/list`, `mcp/list`, `commands/list`, `commands/output`, `hooks/list`, `custom_commands/list`, `custom_commands/expand`. During a turn the ones about the current conversation (`session/history`, `session/context`, `session/checkpoints`, a dry-run rewind) see it as of the turn's last step: the engine publishes a consistent copy before each request to the model and after each round of tool calls, so a read never sees half a change. `session/context` then has `during_turn: true` (the numbers are those of the turn's last request). `session/list` lists the saved conversations from their files, with the newest state of the current one even when it is not on disk yet; it waits neither for the turn nor for the disk. `files/read` during a turn reads the file as the turn left it so far, with the same checks as out of a turn (see [Files](#files)); chook replaces a file whole when it changes it, so a read sees it before or after a change, never half of one. Everything a client opens to look at answers at once this way: a project file for the editor (`files/read`), what a question changed and what a rewind would do (`session/checkpoints`, a dry-run `session/rewind`), the helpers' workspaces with their changed files (`workspaces/list`, `workspaces/get`), the instruction files, the documents; the diffs of changes come with their events (`change_shown`, `approval_requested`). Out of a turn, reads see every command sent before them.

**Changes that apply at once, also during a turn.** `turn/send` with text (it steers the turn, see [Sending during a turn](#sending-during-a-turn)), `turn/withdraw`, `turn/cancel`, `approval/answer`, `turn/continue`, `mode/set` without `default` (from the turn's next tool call on), `session/rename` (the status and the lists show the new name at once; it goes into the conversation and its file at the turn's next step), `session/delete` of another conversation, the `memory/*` changes, `helpers/send`, `helpers/cancel`, `helpers/drop`, `helpers/approve`, `helpers/rename`, `helpers/answer`, `board/promote`, `team/*`, `workspaces/drop`, `workspaces/rename`, `workspaces/prune`, `workspaces/resume`, `instructions/write`, `documents/keep`, `documents/forget`, `mcp/approve`, `mcp/enable`, `mcp/restart`, `mcp/prompt`, `commands/stop`, `hooks/approve`, `sandbox/set` when it needs no restart (from the next command on).

**Changes that wait for the turn.** `session/new`, `session/resume`, `session/compact`, `session/rewind` (not a dry run), `model/set`, `provider/set`, `providers/reload`, `effort/set`, `mode/set` with `default: true`, `helpers/orchestrate`, `helpers/merge`, `workspaces/merge`, `files/write` (the file tools are the turn's while it runs: the user's save comes after the turn, so it never mixes with a change of the model's to the same file, and goes into the checkpoint of the question it belongs to). They queue and run after the turn, in the order they arrived; their answer comes then. When one arrives while a turn (or another long job) runs, the server first sends the event `request_waiting` `{id, method}` with the request's id, so a client can show "after this turn" instead of a spinner:

```
> {"jsonrpc":"2.0","id":12,"method":"effort/set","params":{"effort":"low"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"request_waiting","id":12,"method":"effort/set"}}
< ... the turn's events, then turn_finished ...
< {"jsonrpc":"2.0","id":12,"result":{"notices":[...]}}
```

Starting a turn queues in its own way: `turn/retry`, `instructions/init` and `turn/send` with a custom command answer at once with `{queued: true}` when a turn runs and start after it. `folders/add` and `folders/remove` are refused during a turn (error `-32000`): the client restarts the engine for them; so is a `sandbox/set` that needs a restart.

A command that waits applies after everything sent before it, but reads sent after it do not wait for it: a `session/history` sent after a `session/resume` that waits for the turn still shows the conversation of the turn.

## Methods

Client to server. "Changed" is `{"notices": [{"kind": "note"|"warning"|"error"|"approval", "text": "..."}]}`: what to tell the user, in order.

| Method | Params | Result |
| --- | --- | --- |
| `initialize` | `{protocol_version, client_name?, client_version?, list_models?, helper_approvals?, update_check?, continue_prompts?}` | `{protocol_version, server_version, build?: {commit?, date?, target}, capabilities: {approvals, helpers, reasoning, helper_approvals, update_check, documents, continue_prompts}, models: [ModelInfo], models_error?, models_pending?, status: Status, sandbox: SandboxReport, fact?}`; the answer never waits for the provider's model list: `models` has it only when it was there already, else `models_pending` is true and a `models_changed` event brings it, or why it could not be read (chook 0.2.8 and earlier waited up to 20 s for it here, and then answered without it); with `list_models: false` the list is not asked for at all; `server_version` is chook's version (`0.2.11`), `build` how it was built (`commit`: the short hash of the source's commit and `date` its date, both absent for a build outside a git checkout; `target`: the platform, `x86_64-unknown-linux-gnu`; `build` itself is absent before chook 0.2.3), so a client can show them and warn when they differ from its own; `fact` is a chicken fact for a start screen (none with `fun = false` or `CHOOK_ANIMATIONS=off`); with `update_check: true` the engine looks for a newer chook release once a day and reports it with an `update_available` event, unless the user switched that off, which `capabilities.update_check: false` says ([updates.md](updates.md)) |
| `shutdown` | none | `{}`; the process exits after it |
| `status` | none | `Status` |
| `session/new` | none | `SessionInfo`: a new, empty conversation (the old one stays saved) |
| `session/resume` | `{id?}` | `SessionInfo`; without an id, the most recent conversation |
| `session/list` | none | `{sessions: [{id, title, updated, model, provider, messages, root?}]}`, newest first |
| `session/rename` | `{name}` | `SessionInfo`; at once also during a turn |
| `session/history` | none | `{id?, title?, messages: [HistoryMessage], compactions?: [HistoryCompaction], tasks?: [TaskItem]}`: the current conversation message by message, to show a resumed one in full; also the messages a compaction summarized, with where (see [Long conversations](#long-conversations)), and the task list (see [The task list](#the-task-list)) |
| `session/compact` | `{focus?}` | `Compacted`: compacts the conversation now (`/compact`); waits for a running turn; error `-32000` "nothing to compact yet" when there is nothing to summarize or cut down |
| `session/context` | none | `ContextReport`: what fills the model's context window, part by part (`/context`); during a turn with `during_turn: true`, as of the turn's last request |
| `session/checkpoints` | none | `CheckpointList`: every question of the conversation with the files its turn changed (see [Checkpoints](#checkpoints)) |
| `session/rewind` | `{turn, scope?, conflicts?, dry_run?}` | `Rewound`: puts the files back as they were before a question and/or takes the conversation back to before it; waits for a running turn (a dry run does not) |
| `session/delete` | `{id}` | `{id, title, archive, documents, history, checkpoints}`: deletes a saved conversation with its archive, its documents, its passages in the conversation history and its checkpoints (ask the user first); the booleans say what there was besides the conversation. Error `-32000` for the current conversation, an unknown id, or one another chook process has open |
| `history/search` | `{query, limit?}` | `HistorySearchResult`: passages of earlier conversations that match `query` (see [Long conversations](#long-conversations)); answered at once, also during a turn |
| `turn/send` | `{text, attachments?, command?}` | `{queued, id?, position?}`; the turn runs in the background, its events end with `turn_finished`. Sent while a turn runs, the message waits (`queued: true` with its `id` and `position`) and goes into that turn at its next step (see [Sending during a turn](#sending-during-a-turn)). `attachments` are files for the model (see [Attachments](#attachments)); `text` may be empty when there are some. `command` `{name, arguments}` sends a custom command instead of `text` (see [Custom commands and skills](#custom-commands-and-skills)); an unknown one fails with `-32000` |
| `turn/retry` | none | `{queued}`: drops the last answer and asks the last question again |
| `turn/cancel` | `{helpers?}` | `Stopped` `{turn, helpers: [name]}`: stops what the running turn waits for and, unless `helpers` is false, every queued or running helper of the session (see [Cancelling](#cancelling)); messages queued for the turn come back with `queued_message_withdrawn` |
| `turn/withdraw` | `{id?}` | `{withdrawn, id?, text?}`: takes back a queued message (the one sent last without `id`) before the model saw it; `withdrawn: false` when it went in already |
| `approval/answer` | `{id, decision, reason?}` | `{}`; error `-32000` for an id nobody waits for, and for `session` or `permanent` when the request does not offer it (it keeps waiting; see [Approvals](#approvals)) |
| `turn/continue` | `{id, keep_going}` | `{}`: answers `continue_requested`: go on, or stop with a summary (see [Limits of a question](#limits-of-a-question)); error `-32000` for an id nobody waits for |
| `model/list` | `{refresh?, wait_secs?}` | `{models: [ModelInfo]}` |
| `model/set` | `{model, effort?}` | Changed |
| `provider/set` | `{provider, model?, effort?}` | `ProviderChanged` `{notices, provider, model, restart?}`: goes on with the conversation through another provider of the user's settings (see [Providers](#providers)) |
| `providers/reload` | none | Changed: the user's settings changed; the engine reads its provider's address and key again (see [Providers](#providers)) |
| `effort/set` | `{effort}` | Changed; the level is moved to one the model takes |
| `mode/set` | `{mode, default?}` | Changed; with `default: true` also the mode new sessions start in (written to the user's config file) |
| `helpers/list` | none | `{helpers: [HelperInfo], unavailable?, workspaces_dir?}` |
| `helpers/send` | `{name, text}` | `{}`: a message for a running helper, answered in a turn of its own |
| `helpers/cancel` | `{name}` | `{}`: stops a helper; what it changed so far is committed in its workspace |
| `helpers/merge` | `{name}` | Changed; shows the helper's changes as an `approval_requested` and merges on a yes |
| `helpers/drop` | `{name}` | Changed; deletes a finished helper's workspace (ask the user first) |
| `helpers/events` | `{name, limit?}` | `{events: [Event]}`: the newest events of a helper of this session (default 50) |
| `helpers/approve` | `{name, id, decision, reason?}` | `{}`: answers a helper's approval request (see [Helpers' approvals](#helpers-approvals)) |
| `helpers/rename` | `{name, new_name}` | Changed; a new short name for a helper of this session (the old one keeps working) |
| `helpers/answer` | `{name, id, text}` | `{}`: the user answers a helper's question (`helper_question`) directly (see [Helpers' questions, reports and the board](#helpers-questions-reports-and-the-board)) |
| `helpers/orchestrate` | `{on}` | Changed: whether the model is the orchestrator of its helpers, for the rest of the session (`/orchestrate on\|off`); `status` says which applies (`orchestrate`). Without helpers the notice says why and nothing changes |
| `board/list` | `{since?, kind?, query?}` | `{entries: [BoardEntry], unavailable?}`: the team board of the conversation; `since` only entries with a higher id, `query` a search by words and meaning (best first; without one, oldest first) |
| `board/promote` | `{ids}` | Changed; keeps decisions and interfaces of the board as notes in the project's memory |
| `team/reply` | `{id, text}` | `{}`: only for a helper engine: the answer to its `team_call` (the supervisor sends it) |
| `team/notice` | `{text}` | `{}`: only for a helper engine: news for its model, added to its next tool result (the supervisor sends it) |
| `memory/list` | `{region?, layer?, superseded?, kinds?, min_importance?, reminders?, changed_days?, about?, query?, sort?, desc?, limit?, offset?, cursor?, facets?}` | `MemoryList`: the facts the session sees, filtered, sorted, searched and paged, with its knowledge layers, the counts per layer, kind and so on (`facets`), and without `limit` its open reminders (see [Memory](#memory)) |
| `memory/recall` | `{query?, region?, limit?, kind?}` | `{results: [MemoryRecalled]}`: the facts that matter for a query, best first, each with why and the words that matched |
| `memory/get` | `{name}` | `MemoryFactDetails`: one fact with its body and links |
| `memory/remember` | `{name, description, body?, kind?, importance?, region?, about?, trigger?}` | `MemoryRemembered`: saves a fact (a reminder with `trigger`), or updates the one of that name in the target layer |
| `memory/forget` | `{name}` | `{fact: MemoryFact}`: deletes a fact with its links; `fact` is how it was |
| `memory/promote` | `{name, to}` | `{fact: MemoryFact}`: moves a fact to another layer (`project`, `global`), keeping its links |
| `memory/update` | `{name, description?, body?, kind?, importance?, done?}` | `{fact: MemoryFact}`: changes some fields of a fact; `done` marks a reminder done (`true`) or open again (`false`) |
| `memory/layers` | none | `MemoryLayers`: every layer the session sees with its numbers (facts, size, age, vectors), and whether meaning search works |
| `memory/move` | `{names, layer?, to?}` | `MemoryBulkResult`: moves one or several facts to a layer (by its id, or the session's layer of kind `to`), each on its own |
| `memory/forget_many` | `{names}` | `MemoryBulkResult`: deletes several facts, each on its own |
| `memory/graph` | `{region?, limit?}` | `MemoryGraph`: how the facts link to each other and to the files, tools and topics they are about |
| `workspaces/list` | none | `WorkspaceList`: every helper workspace of the project, also from earlier sessions and dropped ones (see [Workspaces](#workspaces)) |
| `workspaces/get` | `{name}` | `WorkspaceInfo` with the changed files of each repository and the helper's final answer |
| `workspaces/merge` | `{name}` | Changed; shows the changes of all its repositories as one `approval_requested` and merges them on a yes |
| `workspaces/drop` | `{name}` | Changed; deletes the workspace's folder and its memory notes; its record stays as `dropped` (ask the user first) |
| `workspaces/rename` | `{name, new_name}` | Changed; a new short name for any workspace of the project |
| `workspaces/resume` | `{name, text, model?}` | Changed; a new turn of a finished helper in its workspace, continuing its conversation |
| `workspaces/prune` | none, or `{stale}`, or `{all}` | `WorkspacePruned`: drops every workspace that holds nothing unmerged (merged, also another way, or finished without changes) and forgets the dropped ones; with `stale: true` drops the merged and the stale ones, unmerged work included; with `all: true` every workspace whose helper is not at work, keeping a copy of unmerged work (ask the user first for both) |
| `instructions/list` | none | `InstructionsList`: the instruction files (`CHOOK.md`) that apply to the session (see [Instruction files](#instruction-files)) |
| `instructions/read` | `{file}` | `InstructionsText`: one file's text and revision |
| `instructions/write` | `{file, text, revision}` | `InstructionsWritten`: saves the file, unless it changed since `revision` |
| `instructions/init` | none | `{queued}`: a turn in which the model proposes the project's `CHOOK.md` (or improvements to it), always shown for approval (`/init`) |
| `files/read` | `{path}` | `FileText`: a project file's text and revision, for the user's editor (see [Files](#files)) |
| `files/write` | `{path, text, revision}` | `FileWritten`: saves the file as the user, unless it changed since `revision` |
| `documents/list` | none | `DocumentList`: the indexed documents the session can search: the conversation's, the project's, global ones (see [Documents](#documents)) |
| `documents/keep` | `{document, to?}` | `{document: DocumentInfo}`: keeps a document for `project` (the default) or `global`, or gives it back to the `conversation` |
| `documents/forget` | `{document}` | `{document: DocumentInfo}`: deletes a document with its index (ask the user first); `document` is how it was |
| `mcp/list` | none | `McpList`: the session's MCP servers with their state, tools and prompts (see [MCP servers](#mcp-servers)) |
| `mcp/approve` | `{server}` | Changed; the user approves a server of the project's `.mcp.json` for this project, and it starts. Only on the user's word, after showing its `approval` |
| `mcp/enable` | `{server, enabled}` | Changed; switches a server off or on in this project (kept for later sessions) |
| `mcp/restart` | `{server}` | Changed; starts a server again (after a crash, say) |
| `mcp/prompt` | `{server, prompt, arguments?}` | `{text}`: a server's prompt with its arguments (`{name: value}`), as the text of a message to send; waits for the server |
| `folders/add` | `{path, read_only?, name?}` | `FoldersChanged`: the folders after a restart with one more (see [Folders](#folders)) |
| `folders/remove` | `{name}` | `FoldersChanged`: the folders after a restart without that one |
| `sandbox/set` | `{network?, network_commands?, protect_git?}` | `SandboxChanged`: changes the commands' network or the protection of `.git` for this session (see [The sandbox](#the-sandbox)); answered at once, also during a turn |
| `commands/list` | none | `CommandList`: the model's commands of this session, running ones first (see [Commands](#commands)) |
| `commands/output` | `{id, since?}` | `CommandOutput`: what command `id` printed from byte `since` (default 0) |
| `commands/stop` | `{id}` | `{}`: stops a running command and everything it started |
| `hooks/list` | none | `HookList`: the session's hooks with their state (see [Hooks](#hooks)) |
| `hooks/approve` | `{name}` | Changed; the user approves a project's hook (`all`: every one waiting) for this project. Only on the user's word, after showing its `approval` |
| `custom_commands/list` | none | `CustomCommandList`: the custom commands and skills (see [Custom commands and skills](#custom-commands-and-skills)) |
| `custom_commands/expand` | `{name, arguments?}` | `CustomCommandText`: the command's text with its arguments filled in, and what it sets for its turn |

`name` of a helper is its short name (`login`) or its workspace name (`myproject-login`). A short name is lower-case letters, digits and dashes, starting with a letter, at most 24 characters. Once a helper was merged or dropped, a new helper of the session may take its short name; from then on the name means the new one (in `helper_update`, `helper` and `helpers/list`, where the old workspace goes by its workspace name).

Values: `effort` is `low`, `medium`, `high`, `xhigh` or `max`; `mode` is `chat`, `plan`, `ask`, `auto-edit` or `yolo`; `decision` is `yes`, `session`, `permanent`, `no`, `decline`, `quit` or `unavailable` (the letters `y`, `s`, `p`, `n`, `d`, `q` of the terminal prompt are accepted too). `approval/answer` also takes `choice`, for a request with `choices` (below).

`ModelInfo` is `{id, tier?, levels, default_level?, start_level?, price?: {input, output}, vision?, context?, current, recommended}`; tiers are `light`, `standard`, `frontier`, prices are dollars per million tokens, `vision` says whether the model sees images (absent when chook does not know), `context` is its context window in tokens (absent when chook does not know it). `recommended` marks the one model of a list chook recommends: the one it chooses for a provider without a default model (the user's `[models] prefer` first, then the order in [providers.md](providers.md#the-model-chook-chooses)); a client shows it first. Lists of models are sorted by name.

`Status` is `{model, effort?, effort_wanted?, provider, mode, tools, busy, helpers: [name], budget: {spend?, max?}, session_cost?, helpers_cost?, last?: Usage, turn?: Usage, conversation?, title?, memory?: {enabled, facts, instructions: [path], off?}, context?: ContextStatus, project?, folders: [FolderInfo]}`. `model` is empty while the session has no model: its provider has no default model (no `model` in its section, no `-m`), and the engine then chooses a chat model from the provider's list right after the start (embedding, speech and picture models are left out; a notice says which one and how to keep it, and a `status_changed` follows). Commands sent meanwhile wait for that choice. When the list cannot be read, `model` stays empty, a warning notice says so, and `turn/send` ends with `turn_finished` `outcome: "error"`, an `error` starting with `pick a model first` and the question in `returned`, until `model/set` picks one (or `providers/reload` finds one in the settings). chook 0.2.7 and earlier ended `chook serve` with `provider ... has no default model` instead. `context` is the meter of the status line, see [Long conversations](#long-conversations). `session_cost` is what the session's own requests cost so far (answers, summaries), `helpers_cost` what its helpers cost on top of it (absent until a helper reported a cost; the session's total is the two together); `last` is the last complete answer, `turn` the running turn so far (absent between turns). All of them move on after every request of a turn, see [Usage during a turn](#usage-during-a-turn). `project` is the saved project the session opened (`-P`); `folders` are its folders, the first being the one it started in (empty without file tools); `FolderInfo` is `{name, path, writable}`. `memory` is absent in a chat without file tools; `facts` is how many facts the index in the system prompt lists, `instructions` the instruction files it got (`CHOOK.md` and those of other tools, as shown to the user), `off` why the memory is off. `tasks` is the model's task list (`[TaskItem]`, absent while there is none, see [The task list](#the-task-list)); `orchestrate` whether the model is to be the orchestrator of its helpers (absent without helpers). `sandbox` is what holds the session in now (`SandboxStatus`, absent in a chat without file tools, see [The sandbox](#the-sandbox)); `workspaces` is what the project's helper workspaces take, `{count, disk_bytes, disk_pending, merged, stale: [name], stale_days, unmerged?: [name]}` (`WorkspaceUsage`, absent without helpers): how many have a folder, their size together as measured so far (`disk_pending` while some are still measured), how many merged ones are left, the stale ones by name, and the finished ones whose changes were never merged by name (absent when there are none; chook keeps those until they are merged or dropped, and deletes the others by itself, see [subagents.md](subagents.md#cleaning-up)); a client can show a hint when the size grows large or `stale` or `unmerged` is not empty, and offer `workspaces/prune` with `stale` or `all`. `argument_repairs` counts the session's tool calls whose arguments chook brought into the format of the tool's schema before they ran (absent while there are none; see [providers.md](providers.md#model-quirks-chook-takes-care-of)).

`SandboxReport` is `{root?, locked, lock, network?, status_line?, helpers, helpers_note?, project?, folders: [FolderInfo]}`; `root` is the first folder.

From chook 0.2.10 on it also has `summary: [StatusRow]`: what `status_line` says, as short rows for a header, each `{label, value, detail?, fix?}`. `label` is a short word (`project`, `folder` or `folders`, `mode`, `sandbox`, `network`, `also`, `commands`, `helpers`), `value` a few words (`yolo · no questions`, `Landlock fully enforced (ABI 7)`, `off · they need a git repository`), `detail` the longer explanation (what the mode skips and still asks; for helpers that are off, how to turn them on), and `fix: true` marks a detail that says what to do. The terminal chat shows the rows as its start header and `/status` with the details. The list is empty in a chat without file tools and from older engines; `status_line` stays as it was.

`HelperInfo` is `{workspace, short_name?, state, model?, task, elapsed_secs?, files_changed?, error?, summary?, this_session, path?, question?, reports?}` (`question`: the `HelperQuestion` it waits on; `reports`: its latest `HelperReport`s, at most five); states are `created`, `queued`, `running`, `done`, `failed`, `timeout`, `interrupted`, `merged`, and `dropped` (only in `workspaces/*`: `helpers/list` leaves dropped workspaces out). `path` is the helper's folder: its clone, or with several repositories the folder of its clones.

`HistoryMessage` is `{role, text, model?, interrupted, tool_calls: [{id, name, title}], tool_call_id?, is_error, attachments?: [Attachment], elided?, recalled?: [n]}`; `elided` says the model gets a stub in place of this tool output or these files, `recalled` the messages (numbered from 1) automatic recall sent passages of with this question; `attachments` are the files of a question, or those a tool result gave the model; `role` is `user`, `assistant` or `tool`. An answer that called tools lists them with the title of the terminal's line (`read src/main.rs`); a `tool` message is the result of the call `tool_call_id` names, and its `text` is the one-line summary the terminal shows (`120 lines`), not the full output. `session/history` runs on the engine like the other `session/*` methods, so during a turn it waits for the turn.

### Attachments

`turn/send` takes `attachments`, a list of `AttachmentInput`, each either

- `{"name": "plot.png", "data": "<base64>"}`: the file itself (standard base64 with padding, at most 32 MB before encoding). A client that runs outside the engine's sandbox, such as a desktop app with files from the user's Downloads folder, sends the bytes: the locked engine could not read them.
- `{"path": "img/plot.png"}`: a file the engine reads itself, relative to the project or absolute. It has to be inside the project; anything else is refused with `-32602` ("send the file's bytes instead").

At most 20 files go with one message. The engine looks at each file's first bytes: images (PNG, JPEG, WebP, GIF) are turned upright, scaled down to at most 1568 pixels on their long edge and about 1.2 megapixels and written again as PNG or JPEG without their metadata (EXIF, GPS, comments); text files (UTF-8) of up to about 20,000 tokens are sent whole; PDFs go as documents to the Claude API (up to 100 pages) and as their text to the other providers (up to about 20,000 tokens); a larger text or PDF is indexed instead (see [Documents](#documents)), or, in a session without the file tools, cut to 200 KB; anything else is refused with `-32602` before the turn starts. What was made of them is saved with the conversation.

Events and the history carry `Attachment`s ([attachment.json](protocol/attachment.json)): `{name, kind, media_type, size, width?, height?, pages?, lines?, tokens, truncated, note?, thumbnail?, data?, document?}`. `kind` is `image`, `text` or `pdf`; `size` the bytes of the file as attached; `width` and `height` an image's size as the model gets it; `tokens` chook's estimate of the prompt tokens with the session's model; `note` what the user should know (`scaled down from 4000×2250`, a cut text); `thumbnail` a PNG of an image, at most 256 pixels on its long edge, base64; `data` the image as the model gets it, base64 (`media_type` says PNG or JPEG), for a larger view; `document` `{id, chunks, text_tokens}` marks a file that was indexed: the model got its outline (`tokens` is the outline's) and searches it.

- `user_message` has the question's files in `attachments`.
- `tool_attachments` `{id, attachments}` follows the line of a tool call that gave the model files (`read_file` of an image), so that a client can show them under that line.
- `turn_finished`'s `usage.attachment_tokens` is the estimate for the attachments of the last request.
- `capabilities.attachments` in the result of `initialize` says that `turn/send` takes them.

The estimates follow each provider's rules (the Claude API counts 28 × 28 pixel patches, Gemini 258 tokens per tile of up to 768 pixels, OpenAI-style models 85 plus 170 per tile of 512 pixels); `chook_protocol::attach` has them, with the size an image is scaled to, so a client can show the cost of an image before it sends it.

### Cancelling

`turn/cancel` is the user's Stop. It stops what the turn waits for at that moment: the model's answer (the turn ends with outcome `stopped`, keeping what arrived), an approval (answered `quit`, the turn ends with `quit`), a `continue_requested` (the turn ends with `stopped`, without a summary), or `wait_agents` (see below). A cancel that comes while a tool runs stops the next of those waits in the same turn.

It also stops every helper of the session that is queued or running, also when no turn runs: their work so far is committed in their workspaces (state `interrupted`, `helper_update` events follow), a helper's running commands end with it, and a queued one never starts. The turn then ends right after its round of tool calls, also after a `wait_agents` (outcome `stopped`); the rest of that round is not run, so the model cannot send a helper on (`message_agent`) or start a new one, and until the next `turn/send` it starts none. `helpers: false` stops only the turn: a `wait_agents` then ends and the model carries on with the helpers still running. Without `helpers`, the user's `[helpers] stop_with_main` decides (true by default). The result says what was stopped: `turn` (a turn was running or waiting to start) and `helpers`, the names of the helpers stopped (short names where they have one), for a line such as `stopped: main agent + 3 helpers (api, docs, ui)` (`chook_protocol::Stopped::summary` writes it). `helpers/cancel` still stops a single helper.

### Sending during a turn

A `turn/send` (text and attachments; not a custom command, which waits for the turn and runs as a turn of its own) that arrives while a turn runs does not wait for the turn to end. Like typing into Claude Code while it works, the message *steers* the running turn:

1. It waits in the session's queue. The result is `{"queued": true, "id": 3, "position": 0}` and an event `message_queued` `{id, position, text, attachments?}` comes first. A client shows it as pending, for example dimmed under the conversation.
2. At the turn's next safe point, after the current round of tool calls (between their results and the next request to the model), every waiting message goes in, in the order sent, joined by blank lines into one user message: `message_injected` `{ids, text, step, new_turn: false}` (`step`: the rounds of tool calls done in this turn), then `user_message`. The model gets it marked as something the user added while it worked, so it takes it as news for the task at hand. A request that streams is never cut off for it, and a `UserPromptSubmit` hook sees it like a question (one that refuses it sends it back, below).
3. When the turn ends before such a point (the model answered without tools, or a limit stopped it), the waiting messages start the next turn together: `turn_finished` of the old turn, then `message_injected` with `new_turn: true` and `step: 0`, then the new turn's events as for any question.
4. `turn/withdraw` `{id}` takes one back before it went in (`{id?}` without an id: the one sent last); `queued_message_withdrawn` `{id, text}` follows. `turn/cancel` takes all of them back, and so does `q` at an approval; their `queued_message_withdrawn` events have `reason` (`the turn was stopped`, or the hook that refused them), so the client can put the text back into its input box.

Messages a helper gets from its orchestrator (`message_agent`, `helpers/message`) reach the helper's engine as `turn/send` and take the same way: a running helper reads them after its current step. Out of a turn, `turn/send` starts a turn as always (`{"queued": false}`).

```
> {"jsonrpc":"2.0","id":7,"method":"turn/send","params":{"text":"also update the README"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"message_queued","id":1,"position":0,"text":"also update the README"}}
< {"jsonrpc":"2.0","id":7,"result":{"queued":true,"id":1,"position":0}}
< ... tool_finished of the running round ...
< {"jsonrpc":"2.0","method":"event","params":{"type":"message_injected","ids":[1],"text":"also update the README","step":2,"new_turn":false}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"user_message","text":"also update the README"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"request_started","model":"..."}}
```

The JSON Schemas are `accepted.json`, `withdraw-params.json`, `withdrawn.json` and the three events in `event.json`.

### Approvals

When a call needs the user's yes, the engine sends `approval_requested` and waits. The request carries what the terminal shows: `title` (`edit_file calc.py`), `summary` (`Edit calc.py (+1 -1)`), `diff`, the question `verb` (`apply?`, `read?`, `start it?`, `merge?`), the permission `class`, the `target` an `s` answer covers (`edit of calc.py`), the `answers` that make sense, the `session_rule` an `s` adds and the `permanent_rule` a `p` writes to `permanent_file`. Ask for confirmation before sending `permanent`. The engine reports the rule it added as a notice of kind `approval`. A client that cannot ask anybody answers `unavailable`; the model is then told that the user has to allow such changes beforehand.

Show only the `answers` a request lists. An answer of `session` or `permanent` that the request does not list is refused with error `-32000` and a message that says why; the request keeps waiting for another answer, and no rule is added or written.

A command that runs without the sandbox (`CommandSandbox.confined` is false: macOS, `--no-lockdown`, Linux without Landlock, Windows with the provider on this computer) always asks, whatever the mode and the rules. Its request carries `unconfined: true` (the field is absent otherwise), its `summary` ends in `runs without the sandbox: chook asks for every such command`, and `answers` is `["yes", "no", "decline", "quit"]`: no rule could let such a command through, so neither `session_rule` nor `permanent_rule` is set. Say so next to the buttons; a `yes` runs the command this once.

Some requests offer several ways to say yes: they carry `choices`, a list of `{id, label}`, and `answers` is then `["yes", "no"]`. Show the labels; answer `{"id": ..., "decision": "yes", "choice": "<id>"}`, or `no`. A `yes` without a `choice` takes the first. Today the only such request comes after a successful `helpers/merge` (or `request_merge`) when the helper saved notes in its workspace's memory: `verb` is `keep them?`, `class` is `memory`, `diff` lists the notes one per line (`- [name] (kind) — description`), and the choices are `project` (keep them for the project) and `global` (for every project). `no` leaves them in the workspace, which is deleted right after the merge (unless the user keeps merged workspaces, `[helpers] keep_merged`; then `helpers/drop` deletes them with it). In `yolo` mode no question comes; they are kept for the project. What happened is reported as a notice and in the merge's result.

### Limits of a question

A question may take many rounds of tool calls; at the limits of `[agent]` (`max_rounds`, 200 rounds by default; `max_turn_cost`; a model that goes on making the same calls after chook told it so) the engine pauses ([agent.md](agent.md#limits-and-loops)). A client that sends `continue_prompts: true` in `initialize` (and gets `capabilities.continue_prompts: true` back; never for a helper's engine) gets the question as an event and answers it:

```json
< {"jsonrpc":"2.0","method":"event","params":{"type":"continue_requested","id":12,"reason":"rounds","rounds":200,"text":"chook has used 200 rounds of tools on this question. Keep going?","more":"another 200 rounds"}}
> {"jsonrpc":"2.0","id":9,"method":"turn/continue","params":{"id":12,"keep_going":true}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"continue_resolved","id":12,"keep_going":true}}
```

`reason` is `rounds`, `loop` or `cost` (then with `cost`, the dollars so far). Show `text`, with a button for going on (`more` says what that gives) and one for stopping. `keep_going: true` lets the turn go on for as many rounds (or dollars) again; `false` stops the tool calls, and the model is asked once more, with the tools still offered, to sum up what it found; the turn then ends with outcome `rounds` (`stopped` for a cost limit), `summarized: true` and that summary as its answer. A model that calls tools instead does not get them run, and is asked once more without tools. `turn/cancel` while the question waits ends the turn as `stopped`, without the summary.

A client without `continue_prompts` never gets the question: the turn stops at the limit, the model sums up, and a `notice` says so, as for a helper. Scripts (`--output json`) stop at once ([scripting.md](scripting.md#limits)).

### Helpers' approvals

A helper agent runs with `--yes`, so it asks only where an `ask` rule says so, and where the answer follows the user's mode: whether to run a command again with more network (`verb` `"run again with the network?"`). In `yolo` mode the engine answers that one itself (yes, within the project's limits) and sends a `notice` instead; the client sees neither the request nor its `approval_resolved`. Its `approval_requested` arrives like all of its events, inside a `helper` event: `{"type": "helper", "name": "login", "workspace": "myproject-login", "event": {"type": "approval_requested", "id": 3, ...}}`. The `id` is the helper's own; it has nothing to do with the ids of the session's approvals.

- A client that sends `helper_approvals: true` in `initialize` (and gets `capabilities.helper_approvals: true` back, which needs helpers in the session) answers such a request with `helpers/approve {name, id, decision, reason?}`. The helper waits for the answer, up to its time limit. `decision` is as for `approval/answer`, except that `permanent` is refused: the rule would go into the user's config without the user seeing it written; use `session` instead. A request that does not offer `session` (a helper's command that runs without the sandbox, `unconfined: true`) refuses that too. An `id` the helper does not wait for (answered already, or never asked) is an error, so a late answer cannot disturb the helper.
- Without it, the engine answers every helper request `unavailable` at once, as chook always did; the helper then skips that call and says so.

Either way the helper's `approval_resolved` follows, also inside a `helper` event. The terminal chat asks for them; its helper panel shows who waits.

### Helpers' questions, reports and the board

Helpers talk to their orchestrator (the main session's model) while they work; [subagents.md](subagents.md#questions-reports-and-the-team-board) describes how. A client sees it as top-level events of the main session, with the helper's `name` and `workspace`:

- `helper_question` `{name, workspace, question: HelperQuestion}`: the helper waits for an answer. `HelperQuestion` is `{id, question, options?, escalated, note?}`; `options` are answers the helper suggests (any text is a valid answer). It comes again with `escalated: true` and the orchestrator's `note` when the orchestrator passes the question on to the user: show it to them then. The user may answer at any time with `helpers/answer {name, id, text}`; an `id` the helper does not wait for any more is an error.
- `helper_question_resolved` `{name, workspace, id, by, answer?}`: settled, `by` the `orchestrator`, the `user`, `timeout` (nobody answered within `question_timeout`; the helper decides itself) or `gone` (the helper stopped waiting).
- `helper_report` `{name, workspace, report: HelperReport}`: `HelperReport` is `{kind, text, at}`, `kind` one of `progress`, `warning`, `blocker`, `done_early`, `at` Unix seconds. chook itself reports overlapping claims on the board this way, as a `warning` of the helper that made the second claim (with `name: "orchestrator"` and an empty `workspace` when that was the orchestrator).
- `memory_changed` `{change, names, by}`: the memory changed. `change` is `saved`, `linked`, `forgot`, `superseded`, `moved` or `updated`; `names` names the facts concerned as they were named (`name`, `region/name` or `@<layer>/name`, may be empty); `by` is `model` (a memory tool call of the model, also in a turn) or `user` (a `memory/*` change of a client). A client showing the memory asks for what it shows again.
- `board_posted` `{entry: BoardEntry}`: an entry went up on the team board. `BoardEntry` is `{id, author, workspace?, kind, text, paths?, at, promoted?}`; `kind` is `decision`, `interface`, `claim`, `question` or `note`, `author` the helper's name or `orchestrator`, `promoted` the name of the project memory note it was kept as (`board/promote`).

Inside a helper's own engine the same tools are `team_call` events `{id, tool, arguments}`, answered with `team/reply`; the supervisor carries them between helper and orchestrator, and the orchestrator's clients never see them. A program that runs a helper engine itself (without chook's supervisor) answers them, or the helper's calls time out.

## Memory

The `memory/*` methods are for a client's memory view (a desktop app's equivalent of `/memory`, see [memory.md](memory.md)). The memory is kept in knowledge layers: `global`, `project`, `workspace` and `agent` (the field is still called `region`). They act as the user: the session's permission rules for the model (`memory:write`) do not limit them, but the session's access does (a helper's session writes only its workspace and its agent layer). They never wait for a turn. In a chat without file tools they fail with `-32000`; with the memory switched off (`--no-memory`, `[memory] enabled = false`), `memory/list` answers `{"enabled": false, "off": "<why>", "facts": [], "regions": []}` and the others fail with `-32000`.

A fact is named by `name`, `region/name` (`project/prefers-tabs`) when the same name is in several regions, or `@<layer>/name` (`@3f2a9c/prefers-tabs`), which names it in exactly one layer, also when several layers of a kind are visible (the projects of a workspace, the helpers' agent layers); `layer` is the id that `MemoryFact.layer` and `MemoryRegion.id` give. Without a region or layer, the first match in the order agent, workspace, project, global wins.

Values: `region` and `to` are `global`, `project`, `workspace` or `agent`; `kind` is `user`, `feedback`, `project`, `reference`, `note` or `reminder`; `importance` is 0 (trivia) to 3 (must never be forgotten); `via` is `text` (matched the words), `entity` (about a file or thing the query names), `link` (linked to a fact that matched) or `top` (empty query: the most important and recent). Times are RFC 3339 strings.

| Type | Fields |
| --- | --- |
| `MemoryFact` | `name, kind, region, layer, region_label, description, importance, source, created, updated, last_used?, use_count, superseded, reminder?: {trigger?, when?, done?}` |
| `MemoryFactDetails` | `fact: MemoryFact, body, links_out: [{rel, name}], links_in: [{rel, name}], about: [string], dangling: [name], superseded_by?, superseded_reason?` |
| `MemoryRegion` | `kind, label, facts, writable, id, helper` |
| `MemoryList` | `facts: [MemoryFact], reminders: [MemoryFact], regions: [MemoryRegion], enabled, off?, path?` |
| `MemoryRecalled` | `fact: MemoryFact, score, via, reasons: [string], matched: [word]` |
| `MemoryRemembered` | `fact: MemoryFact, created, links: [name], dangling: [name], also_in: [label], similar: [name]` |
| `MemoryLayer` | `id, kind, label, path?, facts, superseded, open_reminders, bytes, oldest?, newest?, vectors, missing_vectors, writable, helper` |
| `MemoryLayers` | `layers: [MemoryLayer], meaning: {mode, ready, note?}` |
| `MemoryBulkResult` | `done: [MemoryFact], failed: [{name, error}]` |
| `MemoryGraph` | `nodes: [{key, label, fact?: MemoryFact}], edges: [{from, to, rel}], left_out` |

- `region` is the knowledge layer: `global`, `project`, `workspace` or `agent` (the agent's own notes, kept across its runs; `session`, its old name, is still accepted in requests). `region_label` is what to show: `global`, `project chook`, `workspace chook-fix-readme`, `agent main`. `source` is who wrote the fact: `main` (the model in a main session), a helper's workspace name, or `user` (`memory/remember`).
- `kind` is `user`, `feedback`, `project`, `reference`, `note` or `reminder`. A reminder has `reminder`: `trigger` is when it comes up by itself (`session`, `path:<file, folder or glob>`, `merge`, `date:YYYY-MM-DD`; absent: only listed), `when` the same for people (`next session`, `when docs/ is touched`), `done` (RFC 3339) once it is done. Show open reminders first: `memory/list` gives them in `reminders` (of every layer the session sees, whatever `region` asks for).
- `memory/list` lists facts ordered by layer (agent, workspace, project, global; for a main session then its helpers' agent layers), then name; superseded facts only with `superseded: true`; `layer` lists one layer only. `regions` are the layers the session sees, in that order, with their fact counts (superseded included), their `id`, whether the session may write there, and `helper` for a helper's agent layer (which a main session may look at and move notes out of, but not into: it is never `writable`); it is the same for every filter. `path` is the memory folder.
- **A page of `memory/list`.** With `limit` (1 to 500) the answer is one page of the filtered, ordered facts, from `offset` (default 0) or from `cursor` (the `next_cursor` of the page before; none after the last page), with `total`, the number of facts that match, and `offset`. Each fact of a page has `links`, the number of its links to and from other facts. A page has no `reminders` (filter with `reminders` instead). This is how a client lists thousands of facts: it asks for the pages it shows, never the whole memory in one answer; any page can be asked for at once (a scrollbar dragged to the end). Without `limit` everything comes in one answer, as before.
- **Filters of `memory/list`**, all optional and combined: `kinds` (a list of kinds), `min_importance` (0 to 3), `reminders` (`open`, `due`: open and come up now, their day has come or they come up at the start of a session, or `done`), `changed_days` (changed in the last that many days), `about` (an entry as `memory/get` lists it in `about`: `topic:build`, `file:src/agent.rs`), `layer`, `region`, `superseded`.
- **Order of `memory/list`**: `sort` is `layer` (the default: layers in the order of `regions`, then name), `name`, `kind`, `importance`, `updated`, `created`, `used` (how often recalled or read), `links` or `rank`; `desc: true` reverses it. Ties go by name.
- **Search with `memory/list`**: `query` keeps only what recall finds for it (words, meaning, the files and topics it names, the links of the best hits; up to 1,000 facts; helpers' layers are not searched), ranked best first unless `sort` says otherwise, and `found` says for each fact of the page (in the same order) why it was found: `{score, via, reasons, matched}` as in `memory/recall`.
- **Counts of `memory/list`**: with `facets: true` the answer has `facets`: `total` (the facts of the layer asked for, or of all of them), `layers` (`[{key: layer id, label, count}]`, every layer the session sees, whatever the filters), `kinds` (`[{key, label, count}]`, only kinds that occur), `importance` (four counts, 0 to 3), `open_reminders`, `due_reminders`, `changed_week` (changed in the last 7 days) and `about` (the 30 files, tools and topics most facts are about, `key` as `about` takes it, `label` without its prefix). Except for `layers`, the counts ignore the other filters, so a list of filters can show them as they are. Ask for them with the first page; they cost a pass over the facts.
- `memory/recall`: `limit` 1 to 50, default 10; `kind` keeps facts of one kind. `score` only compares results of one answer. `via` is `text` (matched the words), `meaning` (close in meaning without sharing the words, when meaning search is on), `entity`, `link` or `top`. `matched` are the words of the fact (lower case, as they appear in it) that matched the query's words, also by their stem (`rotation` for "rotated") or as the end of a compound (`neustart` for "starten"), for highlighting; it is empty for a fact found otherwise. A look through `memory/recall` or `memory/get` does not count as the fact being used.
- `memory/layers`: the layers in the order of `regions`, each with its current facts, superseded ones, open reminders, `bytes` on disk, when its oldest fact was saved and its newest last changed (RFC 3339), and how many current facts have a vector for meaning search (`vectors`) and still lack one (`missing_vectors`). `meaning.mode` is `local`, `provider` or `off`; `ready` says the model answers now; `note` says why not, for people (`the local model is not downloaded yet`).
- `memory/move` moves every fact of `names` to the layer `layer` (an id from `regions`), or else to the session's layer of kind `to` (its own project, its own agent layer). Each fact moves on its own: those that cannot (already there, the name taken there, a layer the session may not write, a helper's agent layer as the target) are listed in `failed` with why, the others in `done` as they are now. Links stay. `memory/promote` is the same for one fact by kind.
- `memory/forget_many` deletes every fact of `names`, each on its own; `done` lists them as they were.
- `memory/graph`: the nodes are the current facts (with `fact`) and what they are about (`key` is the entity: `file:src/agent.rs`, `tool:cargo`); `edges` connect nodes by their place in `nodes`, `rel` being `relates` (a `[[link]]` or an explicit link), `contradicts`, `part_of`, `supersedes` or `about` (a fact to what it is about). With more than `limit` facts (default 200, at most 1000) the most connected and important stay and `left_out` says how many did not; what only one remaining fact is about is then left out too.
- `memory/remember`: `name` is kebab-case (at most 64 characters), `description` one line (at most 200), `body` Markdown (at most 8 KiB) with `[[name]]` links. Without `region`: the workspace when the session is in one, else the project. `trigger` makes the fact a reminder. Saving under an existing name in the target region updates that fact (`created: false`). Anything that looks like a secret (a key, a token, a password, a private key) is refused with `-32000`, and nothing is stored.
- `memory/promote` refuses a name that is already taken in the target layer, and a layer the session may not write.
- `memory/update` checks the new values like `memory/remember`; `done` on a fact that is not a reminder is refused.
- Errors (a fact that does not exist, a region the session cannot write, a refused secret) are `-32000` with a message for the user; malformed params are `-32602`.

The JSON Schemas are `memory-*.json` in [protocol/](protocol/): `memory-list-params`, `memory-list`, `memory-recall-params`, `memory-recall-result`, `memory-name-params` (`memory/get`, `memory/forget`), `memory-fact-details`, `memory-remember-params`, `memory-remembered`, `memory-promote-params`, `memory-update-params`, `memory-fact-result`, `memory-layers`, `memory-move-params`, `memory-names-params` (`memory/forget_many`), `memory-bulk-result`, `memory-graph-params` and `memory-graph`.

```text
> {"jsonrpc":"2.0","id":7,"method":"memory/remember","params":{"name":"prefers-tabs","description":"The user indents Python with tabs","kind":"feedback","importance":2}}
< {"jsonrpc":"2.0","id":7,"result":{"fact":{"name":"prefers-tabs","kind":"feedback","region":"project","region_label":"project app","description":"The user indents Python with tabs","importance":2,"source":"user","created":"2026-11-28T09:12:03Z","updated":"2026-11-28T09:12:03Z","last_used":null,"use_count":0,"superseded":false},"created":true,"links":[],"dangling":[],"also_in":[],"similar":[]}}
> {"jsonrpc":"2.0","id":8,"method":"memory/recall","params":{"query":"python tabs"}}
< {"jsonrpc":"2.0","id":8,"result":{"results":[{"fact":{"name":"prefers-tabs",...},"score":1.4,"via":"text","reasons":["matches \"python\" in description; \"tabs\" in name, description","importance 2, updated this week"]}]}}
> {"jsonrpc":"2.0","id":9,"method":"memory/promote","params":{"name":"prefers-tabs","to":"global"}}
< {"jsonrpc":"2.0","id":9,"result":{"fact":{"name":"prefers-tabs","region":"global","region_label":"global",...}}}
> {"jsonrpc":"2.0","id":10,"method":"memory/move","params":{"names":["@3f2a9c/uses-tokio","@3f2a9c/old"],"layer":"1"}}
< {"jsonrpc":"2.0","id":10,"result":{"done":[{"name":"uses-tokio","region":"global","layer":"1",...}],"failed":[{"name":"@3f2a9c/old","error":"global already has a memory named `old`; forget or rename one first"}]}}
```

## Documents

A large text file or PDF attached to a question is indexed instead of sent whole ([documents.md](documents.md)): the attachment in `user_message` and in the history carries `document`, and the model searches it with the `search_document` and `read_document` tools, whose lines come as `tool_started`/`tool_finished` like any call (`search_document "failed logons"` → `5 passages: p. 66, p. 67`). While it is indexed, `document_indexing` events report the progress (`stage` `reading`, `chunking`, `vectors`, `indexing`; `done` of `total`), and `document_indexed` follows once it is searchable, before the `user_message`. `capabilities.documents` says the session indexes files (it has the file tools); without, large files are cut as before and the methods fail with `-32000`.

`DocumentInfo` ([document-result.json](protocol/document-result.json)) is `{id, name, format, size, pages?, lines?, chunks, text_tokens, headings, scope, scope_label?, vectors, added, in_conversation, url?}`: `format` is `pdf`, `markdown`, `code`, `text`, or for an Office document converted to text `word`, `spreadsheet` or `presentation`; `chunks` the passages it was cut into; `text_tokens` about what the whole text would cost; `scope` where it is kept: `conversation` (deleted with it), `project` (`scope_label` names the project) or `global`; `vectors` that meaning search is ready for it (until then search matches words); `added` RFC 3339. `DocumentList` is `{documents, enabled, off?, meaning}`: this conversation's first, then the project's and global ones, newest first within each; `meaning` that the local model is loaded. `document` in the params is a document's id or name. The methods act as the user, never wait for a turn, and need no approval.

```text
> {"jsonrpc":"2.0","id":11,"method":"documents/keep","params":{"document":"NIST.SP.800-53r5.pdf","to":"project"}}
< {"jsonrpc":"2.0","id":11,"result":{"document":{"id":"d3fa2c1b0","name":"NIST.SP.800-53r5.pdf","format":"pdf","size":6073678,"pages":492,"chunks":795,"text_tokens":418110,"headings":357,"scope":"project","scope_label":"app","vectors":true,"added":"2026-11-29T17:10:00+01:00","in_conversation":false}}}
```

The JSON Schemas are `document-*.json` in [protocol/](protocol/): `document-list`, `document-params` (`documents/forget`), `document-keep-params` and `document-result`. A page `web_fetch` indexed is a document like any other, with its address in `url`.

## Web

The model's `web_fetch` and `web_search` calls ([web.md](web.md)) come as `tool_started`/`tool_finished` lines like any call (`web_fetch docs.rs/serde` → `docs.rs · "serde - Rust" · 120 KB → 9 KB · indexed, 12 passages`), and before the `tool_finished` the engine sends what they got, naming the line in `tool_id`:

- `web_fetched` with `page` (`WebPage`): `{requested, url, domain, title?, status, kind, bytes, kept, tokens, indexed, document?, chunks?, cached, truncated, redirects}`: the address asked for and where it led, its host as the permission rules see it, the HTTP status (`304` when the cache was confirmed), `kind` (`html`, `markdown`, `text`, `json`, `pdf`), the bytes received and the bytes of text kept, about how many tokens those are, whether the page was indexed (then `document` is its id and `chunks` its passages, and a `document_indexed` event with `url` follows) and whether it came from the cache;
- `web_searched` with `query`, `via` (`provider`, `searxng`, `brave`, `tavily`), `results` (`[{title, url, domain, snippet?}]`) and `error?`. Searches the provider ran inside its answer (Claude's server tool) get a line of their own after the request's text, with `via: "provider"`.

A new site asks first: `approval_requested` with `class: "web"`, `verb: "fetch?"`, `target: "fetch from <host>"` and the rules `allow web:<host>` (session) and `allow = ["web:<host>"]` (permanent). Show the address as text and open it only when the user clicks it.

```text
< {"jsonrpc":"2.0","method":"event","params":{"type":"web_fetched","tool_id":"t7","page":{"requested":"https://docs.rs/serde","url":"https://docs.rs/serde/latest/serde/","domain":"docs.rs","title":"serde - Rust","status":200,"kind":"html","bytes":120344,"kept":9120,"tokens":2280,"indexed":false,"cached":false,"truncated":false,"redirects":1}}}
```

The schemas are in [event.json](protocol/event.json) (`WebPage`, `WebResult`).

## Workspaces

The `workspaces/*` methods are for a workspace manager (a desktop app's equivalent of `/workspaces`, see [workspaces.md](workspaces.md)). Where `helpers/*` work on the helpers of the session, they work on every workspace of the project: those of earlier sessions, those whose helper has finished, and dropped ones until they are pruned. `name` is the workspace name (`shop-price`) or a short name (a helper's of this session first, else one that only one workspace of the project has). Without helpers (`--chat`, no git repository) `workspaces/list` answers `{"workspaces": [], "unavailable": "<why>", "repos": []}` and the others fail with `-32000`.

`workspaces/list`, `workspaces/get`, `workspaces/drop` and `workspaces/prune` run git and measure folders on a thread of their own, so they take a moment but never hold up events or other requests. `workspaces/merge` asks like `helpers/merge` (it always asks, as `/merge` does): one `approval_requested` with `verb` `merge?`, `class` `merge` and a `diff` of all repositories, each repository's part starting with a line `# repository <name> (<n> files, +<a> -<r>)` and its paths starting with the repository's folder (`a/web/index.html`); then, when the helper kept notes, the `keep them?` request described under [Approvals](#approvals).

| Type | Fields |
| --- | --- |
| `WorkspaceList` | `workspaces: [WorkspaceInfo]` (oldest first), `unavailable?`, `workspaces_dir?`, `repos: [name]` (the project's repositories, in merge order), `disk_bytes?` (all folders together), `disk_pending`, `stale_days?`, `keep_merged` |
| `WorkspaceInfo` | `name, short_name?, state, task, last_task?, model?, branch, session?, this_session, live, created, updated?, started?, finished?, elapsed_secs?, disk_bytes?, disk_pending, stale, path?, multi, repos: [WorkspaceRepo], files_changed?, added?, removed?, error?, summary?, adopted` |
| `WorkspaceRepo` | `name, source, path, base_commit, base_branch?, into?, ahead?, behind?, files_changed?, added?, removed?, merged_commit?, shared?, files: [WorkspaceFile]` |
| `WorkspaceFile` | `path, added?, removed?` |
| `WorkspacePruned` | `dropped: [name], removed: [name], freed_bytes, notices: [{kind, text}]` |

- `state` is one of the helper states above, `dropped` included. `live`: a helper works or waits in it right now. `this_session`: it was started or resumed in this session (so `helpers/*` and `helper` events know it). `session` is the id of the conversation that started it (`session/list`). `adopted`: it was made by an older chook and taken in from its folder.
- `multi`: it holds clones of several repositories; `repos` lists them in merge order (a one-repository workspace has one entry, named like the project). `path` is the helper's folder: its clone, or the folder of its clones.
- Per repository: `source` is your repository, `path` the clone, `base_commit` and `base_branch` where the clone started, `into` the branch of your repository now (what a merge goes into), `ahead` the commits the workspace made, `behind` the commits your repository got since `base_commit`, `files_changed`, `added` and `removed` the diffstat of the workspace's changes, `merged_commit` the merge commit once that repository is merged (also the project's commit that already had the work, when chook found it merged another way). `shared: true` marks a repository the helper only reads: it is not copied, `path` is your repository itself, and it has no counts and nothing to merge (absent otherwise; the totals leave it out). `files` (only from `workspaces/get`) lists each changed file relative to the repository, with `added` and `removed` lines (`null` for a binary file).
- The totals `files_changed`, `added` and `removed` add up the repositories; `disk_bytes` is what the workspace's folder takes (files counted once; objects shared with your repositories through hard links count fully). Values that cannot be had are `null`: a dropped workspace has no folder, so no counts and no size. Sizes are measured off the request's way: chook answers with the size it measured before, measures what it does not know yet for a moment, and leaves the rest to a thread of its own; such a workspace has `disk_pending: true` (with the older size, or none), and so does the list. Ask again a second later to get them; a list never waits for a large workspace on a slow disk.
- `stale`: the helper finished, its work was never merged, and the workspace did not change for `stale_days` days (`[helpers] stale_days`, 14 by default). `keep_merged`: merged workspaces are kept; otherwise they are deleted right after the merge, so a merged one shows up only as `dropped`.
- Times are RFC 3339 strings.
- `workspaces/merge` with several repositories merges them in order and stops at the first that fails (after checking all of them first: nothing is merged when one has uncommitted changes in the way, a conflict or a merge in progress). The notices then say which were merged; `state` stays `done` until all are, and merging again merges the rest. `merged_commit` tells them apart.
- `workspaces/drop` refuses a workspace a helper works in (cancel it first with `helpers/cancel`). `workspaces/resume` takes a workspace whose helper has finished (`done`, `failed`, `timeout`, `interrupted`); merged and dropped ones cannot be resumed. `workspaces/rename` checks `new_name` like `helpers/rename`.
- `workspaces/prune` leaves workspaces alone that hold unmerged work or whose helper is at work. `dropped` names the workspaces whose folders (and memory notes) it deleted: merged ones, those whose changes the project has already (merged another way, which chook checks first), and finished ones without changes; `removed` the records it removed (the dropped workspaces and the merged ones just pruned); `freed_bytes` what the deleted folders took. With `{"stale": true}` it deletes the merged and the stale workspaces instead (their records stay, as `dropped`): their changes were never merged, so ask the user first and list them. With `{"all": true}` it deletes every workspace whose helper is not at work; for unmerged work chook first keeps a copy for 14 days in the `discarded` folder of its data folder, and a notice per workspace says where. Ask the user first for this one too. chook 0.2.9 and earlier: plain `workspaces/prune` deleted only merged workspaces, and `all` was unknown.
- chook deletes workspaces that hold nothing unmerged by itself, at the end of each turn, after a stop and at the start (see [subagents.md](subagents.md#cleaning-up)); a `notice` says so, and `workspaces/list` then shows them as `dropped`.

The JSON Schemas are `workspace-list.json`, `workspace-info.json`, `workspace-params.json` (`workspaces/get`, `merge`, `drop`), `workspace-rename-params.json`, `workspace-resume-params.json` `workspace-prune-params.json` and `workspace-pruned.json` in [protocol/](protocol/).

```text
> {"jsonrpc":"2.0","id":5,"method":"workspaces/list"}
< {"jsonrpc":"2.0","id":5,"result":{"workspaces":[{"name":"shop-price","short_name":"price","state":"done","task":"Show the new price in api and web","last_task":null,"model":"gemini","branch":"shop-price","session":"2026-11-28_10-02-11","this_session":true,"live":false,"created":"2026-11-28T10:03:40+01:00","updated":"2026-11-28T10:04:02+01:00","started":"2026-11-28T10:03:40+01:00","finished":"2026-11-28T10:04:02+01:00","elapsed_secs":22,"disk_bytes":64678,"path":"/home/me/.local/share/chook/workspaces/shop-price","multi":true,"repos":[{"name":"web","source":"/home/me/src/shop/web","path":"/home/me/.local/share/chook/workspaces/shop-price/web","base_commit":"b154f73b95e4...","base_branch":"main","into":"main","ahead":1,"behind":0,"files_changed":1,"added":1,"removed":1,"merged_commit":null,"files":[]},{"name":"api",...}],"files_changed":2,"added":2,"removed":2,"error":null,"summary":null,"adopted":false}],"unavailable":null,"workspaces_dir":"/home/me/.local/share/chook/workspaces","repos":["web","api"]}}
> {"jsonrpc":"2.0","id":6,"method":"workspaces/merge","params":{"name":"price"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"approval_requested","id":4,"title":"merge helper shop-price","summary":"Merge helper shop-price into web (main), api (main) (2 files, +2 -2)","diff":"# repository web (1 file, +1 -1)\ndiff --git a/web/index.html b/web/index.html\n...","verb":"merge?","class":"merge",...}}
> {"jsonrpc":"2.0","id":7,"method":"approval/answer","params":{"id":4,"decision":"yes"}}
< {"jsonrpc":"2.0","id":6,"result":{"notices":[{"kind":"note","text":"Merged `shop-price`: web into main (af7ffce44d), api into main (3fb0cffe71) (2 files). Its workspace was deleted after the merge (freed 64.7 KB); its commits stay in the project's history."}]}}
> {"jsonrpc":"2.0","id":8,"method":"workspaces/prune","params":{"stale":true}}
< {"jsonrpc":"2.0","id":8,"result":{"dropped":["shop-cache"],"removed":["shop-price"],"freed_bytes":412000000,"notices":[{"kind":"note","text":"deleted 1 workspace and forgot 1 dropped one, freed 412 MB"}]}}
```

## Instruction files

The `instructions/*` methods are for an editor of the instruction files (the desktop app's Instructions panel; `/instructions` in the terminal does the same, see [memory.md](memory.md#editing-them)). They act as the user: no approval is asked, and every save is recorded in the audit log as `edit_instructions`. Without file tools (`--chat`) they fail with `-32000`. With the instruction files switched off (`--no-memory`, `[memory] instructions = false`) they still work; `instructions/list` then says `enabled: false` and why in `off`, and a saved file applies in sessions that use them.

A file is named by its `id` from `instructions/list`: `global` for the user's own `CHOOK.md` next to the config file, the file's path in the project with `/` (`CHOOK.md`, `.chook/instructions.md`, `src/CHOOK.md`, `AGENTS.md`), or, for the user's own files of other tools, the path as shown (`~/.claude/CLAUDE.md`). Only the files the list names can be read and written; any other name is an error.

| Type | Fields |
| --- | --- |
| `InstructionsList` | `files: [InstructionFileInfo], enabled, off?, limit` |
| `InstructionFileInfo` | `id, scope, author, tool, path, exists, size, loaded, not_loaded?, editable, not_editable?` |
| `InstructionsText` | `file: InstructionFileInfo, text, revision` |
| `InstructionsWritten` | `saved, file: InstructionFileInfo, revision, current?, note?` |

- `files` are in the order the system prompt takes them: first chook's own, the nearest last: the user's file (`scope` `global`, `author` `user`), the project's `CHOOK.md` (`project`; listed also when it is not there yet, so that it can be written), `.chook/instructions.md` (`project`) and the `CHOOK.md` of each folder between the project's top and the folder the session started in (`folder`) when they exist. Then the files of other AI tools that exist: the user's own that the config names (`scope` `global`, `author` `user`), then the project's (`AGENTS.md`, `CLAUDE.md`, `.claude/CLAUDE.md`, `GEMINI.md`, `.github/copilot-instructions.md`, `CONVENTIONS.md` by default; `project` at the project's top, `folder` below it). Project and folder files have `author` `repository`: they are shared with everyone who uses the repository, and the model is told so.
- `tool` says who a file was written for: `chook`, `agents` (`AGENTS.md`, for AI agents in general), `claude_code`, `gemini`, `copilot`, `cursor`, `windsurf` or `other`. For a file of one other program the model is told that its tool names and commands are that program's. Older servers leave it out; read a missing `tool` as `chook`.
- `not_loaded` says why a file that is there is not in the system prompt: it holds the same as an earlier file (a copy, or a symbolic link to it), only imports files that are in use anyway (`@AGENTS.md`), holds nothing but comments, leads out of the project, or did not fit in the 96 KiB the files may have together.
- `path` is what to show: the user's file with the home folder as `~`, the others relative to the project. `size` is in bytes. `loaded`: the file is in the system prompt, or will be from the next turn on. `limit` is the most bytes a file may have, 32768.
- `editable` is false, with the reason in `not_editable`, for a file of more than `limit` bytes, one that is not UTF-8, a symbolic link at the place of the user's file, a project file that leads out of the project, the user's file when the engine cannot reach it (under the sandbox lock without a supervisor, or in a helper), and the user's own files of other tools, which are read but never written. The project's files of other tools are project files and can be written.
- `revision` identifies a file's content (an empty or missing file has the revision of an empty text). `instructions/write` saves `text` (UTF-8, at most `limit` bytes, no NUL) only when the file is still at `revision`; otherwise it writes nothing and answers `saved: false` with the text the file has now in `current` and its `revision`: show both versions, then reload (take `current`) or overwrite (write again with the new `revision`). A missing `revision` is `-32602`. Missing folders (`.chook/`) are created.
- After a save, `note` says when it takes effect: the system prompt takes the new text from the next turn on (the next `turn/send`), and `status_changed` lists it in `memory.instructions` then.
- The user's own file lies outside the project. While the engine is locked (Landlock, an AppContainer), the supervisor reads and writes it for the engine: it finds the file itself (no path ever crosses the pipe), refuses a symbolic link there, and on Windows seals the new file again so that a sandboxed process cannot change it.

The JSON Schemas are `instructions-list.json`, `instructions-file-params.json` (`instructions/read`), `instructions-text.json`, `instructions-write-params.json` and `instructions-written.json` in [protocol/](protocol/).

```text
> {"jsonrpc":"2.0","id":4,"method":"instructions/list"}
< {"jsonrpc":"2.0","id":4,"result":{"files":[{"id":"global","scope":"global","author":"user","tool":"chook","path":"~/.config/chook/CHOOK.md","exists":true,"size":18,"loaded":true,"not_loaded":null,"editable":true,"not_editable":null},{"id":"CHOOK.md","scope":"project","author":"repository","tool":"chook","path":"CHOOK.md","exists":false,"size":0,"loaded":false,"not_loaded":null,"editable":true,"not_editable":null},{"id":"AGENTS.md","scope":"project","author":"repository","tool":"agents","path":"AGENTS.md","exists":true,"size":1240,"loaded":true,"not_loaded":null,"editable":true,"not_editable":null},{"id":"CLAUDE.md","scope":"project","author":"repository","tool":"claude_code","path":"CLAUDE.md","exists":true,"size":11,"loaded":false,"not_loaded":"it only imports files that are in use anyway","editable":true,"not_editable":null}],"enabled":true,"off":null,"limit":32768}}
> {"jsonrpc":"2.0","id":5,"method":"instructions/read","params":{"file":"global"}}
< {"jsonrpc":"2.0","id":5,"result":{"file":{"id":"global",...},"text":"Answer in German.\n","revision":"18-a797329f47539c70"}}
> {"jsonrpc":"2.0","id":6,"method":"instructions/write","params":{"file":"global","text":"Answer in German.\nKeep it short.\n","revision":"18-a797329f47539c70"}}
< {"jsonrpc":"2.0","id":6,"result":{"saved":true,"file":{"id":"global",...,"size":33},"revision":"33-6f2f766ff8558754","current":null,"note":"Saved ~/.config/chook/CHOOK.md. chook follows it from your next message."}}
> {"jsonrpc":"2.0","id":7,"method":"instructions/write","params":{"file":"global","text":"Answer in Dutch.\n","revision":"18-a797329f47539c70"}}
< {"jsonrpc":"2.0","id":7,"result":{"saved":false,"file":{"id":"global",...},"revision":"33-6f2f766ff8558754","current":"Answer in German.\nKeep it short.\n","note":null}}
```

`instructions/init` (no params, result `{queued}` like `turn/send`) starts the turn of `/init` ([memory.md](memory.md#a-chookmd-written-by-the-model-init)): the model looks through the project and writes the project's `CHOOK.md`, or improves the `CHOOK.md` or `AGENTS.md` there. Its events are those of any turn; the change comes as an `approval_requested` in every mode, and nothing but that file can change in this turn. It fails like `turn/send` would (an `error` notice and a `turn_finished` with outcome `error`) in a session without file tools or in `chat` mode.

## Files

`files/read` and `files/write` are for an editor of the project's files (the desktop app's editor). They act as the user, through the sandbox of the model's file tools:

- A `path` is what the file tools take: relative to the project (`src/main.rs`; with several folders, starting with the folder's name), or absolute in an extra folder of `[sandbox]`. It leads only where the tools' paths lead: no further than the project's folders, not through links out of them, never to chook's own files or to files that look like secrets (`.env`, keys).
- The user's permission rules that **deny** apply: `read:<glob>` keeps a file from being read, `edit:<glob>` (`write:<glob>` for a new file) from being saved. Rules that ask and the mode's defaults do not: they are about the model, and a save is the user's own act. A session that only reads (`--read-only`) or a read-only folder cannot be saved to.
- A file is read up to 8 MiB, as UTF-8 text (else an error). An Office document (Word, Excel, PowerPoint, OpenDocument) is read as its text converted to Markdown, with `editable` false and `not_editable` saying `converted from .docx — edit the original in Word; ...`; `files/write` refuses to save over it ([documents.md](documents.md#office-documents)). `text` has LF line endings; `crlf` says the file ends its lines in CRLF, and a save keeps them so. `editable` is false, with the reason in `not_editable`, when a save would be refused.
- `files/write` saves `text` (UTF-8, at most 8 MiB, no NUL) only when the file is still at `revision`; otherwise it writes nothing and answers `saved: false` with the text the file has now in `current` and its `revision` (reload, or write again over that revision to overwrite). It is a `write_file` through the sandbox: written atomically, recorded in the audit log with the decision source `user (editor)`, and kept in the checkpoint of the conversation's latest question: `checkpoint` is that question's `turn` (as in `session/checkpoints`), and rewinding it puts the file back; `checkpoint_recorded` is sent with the question's files. Before the conversation's first question nothing keeps it (`checkpoint` null, `note` says so). `note` is what to tell the user.
- `files/read` answers at once, also during a turn: it then reads the file as the turn left it so far, through a copy of the sandbox's paths and the session's permissions as they are now (rules added in the session included), so the same paths are refused. A file chook changes is replaced whole, so a read sees it before or after the change; a file something else writes into in place is read again when its size or time changed during the read. A client that keeps a file open reads it again after events that may have changed it (`change_shown`, `tool_finished` of a tool that changes files, `command_finished`, `checkpoint_recorded`, `rewound`, `turn_finished`) and compares the `revision`. `files/write` waits for a running turn (`request_waiting` first), as the file tools are the turn's meanwhile. Without file tools (`--chat`) they fail with `-32000`, as does a path or a save that is refused (the message says why).

| Type | Fields |
| --- | --- |
| `FileText` | `path, text, revision, size, crlf, editable, not_editable?` |
| `FileWritten` | `saved, path, revision, current?, checkpoint?, note?` |

The JSON Schemas are `file-params.json` (`files/read`), `file-text.json`, `file-write-params.json` and `file-written.json` in [protocol/](protocol/).

```text
> {"jsonrpc":"2.0","id":4,"method":"files/read","params":{"path":"src/lib.rs"}}
< {"jsonrpc":"2.0","id":4,"result":{"path":"src/lib.rs","text":"fn a() {}\n","revision":"11-5d2f8a3c1b9e0f47","size":11,"crlf":false,"editable":true,"not_editable":null}}
> {"jsonrpc":"2.0","id":5,"method":"files/write","params":{"path":"src/lib.rs","text":"fn a() -> u8 { 1 }\n","revision":"11-5d2f8a3c1b9e0f47"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"checkpoint_recorded","turn":0,"files":["src/lib.rs"]}}
< {"jsonrpc":"2.0","id":5,"result":{"saved":true,"path":"src/lib.rs","revision":"19-0a6c4e2b8d1f3957","current":null,"checkpoint":0,"note":"Saved src/lib.rs. Undo changes on the last question (or /rewind) puts it back."}}
```

## Checkpoints

Before the file tools change anything, the engine keeps what each path was, per turn (see [agent.md](agent.md#undoing-changes-checkpoints)). A turn is named by the index of its question in the conversation's messages (`turn`; the same index as in `session/history`).

| Type | Fields |
| --- | --- |
| `CheckpointList` | `turns: [CheckpointTurn], unavailable?, bytes, limit` |
| `CheckpointTurn` | `turn, number, question, time?, files: [CheckpointFile], merges: [CheckpointMerge], unrecorded: [path]` |
| `CheckpointFile` | `path, change, note?` |
| `CheckpointMerge` | `helper, repo?, commit, revert` |
| `RewindParams` | `turn, scope?, conflicts?, dry_run?` |
| `Rewound` | `turn, dry_run, applied, files: [RewoundFile], conflicts, merges, unrecorded, conversation, question?, messages, notices` |
| `RewoundFile` | `path, action, outcome, detail?` |

- `session/checkpoints` lists every question, oldest first, also those whose turn changed nothing (they can still be rewound in the conversation). `number` counts the questions from 1; `question` is the start of its text. `change` is `created`, `modified`, `deleted`, `folder_created`, `folder_deleted` or `other`; a move shows as the old path `deleted` (`note` `moved to ...`) and the new one `created`. `unavailable` says why files cannot be put back in this session (no data folder, `[checkpoints] enabled = false`); `bytes` and `limit` are what the conversation keeps and may keep.
- `session/rewind` goes back to before the question `turn`, over every turn from there on. `scope` is `both` (default), `files` or `conversation`. With the files, every path those turns changed gets back what it was before the first of them changed it; `action` says how (`restore`, `recreate`, `remove`, `remove_folder`, `recreate_folder`, `nothing`). A path whose state is not what chook left there (changed by something else since, or between two of chook's changes) is a conflict: with `conflicts` `stop` (default) nothing at all is done, the result has `applied: false`, the count in `conflicts` and those files with `outcome` `conflict` and why in `detail`; ask the user, then send again with `skip` (leave them, do the rest) or `overwrite`. `dry_run: true` only says what would happen. With the conversation (and not stopped), the question and everything after it are removed from the conversation and saved; `question` is its text, for the input box, and `messages` how many messages are left. What was put back is no longer listed.
- `merges` are helpers' merges in those turns: git merge commits, which are not undone; `revert` is the command that undoes one (`git -C <folder> revert -m 1 <commit>`). `unrecorded` are files whose earlier state was not kept (larger than 64 MiB, or the conversation's limit was reached); they stay as they are. `notices` say all of this in words for the user.
- Changes made by `run_command` and by other programs are not kept; one that touched a file chook changed shows as a conflict.
- Events: `checkpoint_recorded` `{turn, files}` at the end of a turn that changed files (`files` as the model saw them), for a client to offer an undo on that question; `rewound` (`Rewound`) after a rewind that did something, also when another client asked for it. A client that shows the conversation reloads it (`session/history`) when `conversation` is set.

The JSON Schemas are `checkpoint-list.json`, `rewind-params.json` and `rewound.json` in [protocol/](protocol/).

```text
> {"jsonrpc":"2.0","id":8,"method":"session/checkpoints"}
< {"jsonrpc":"2.0","id":8,"result":{"turns":[{"turn":0,"number":1,"question":"refactor","time":"2026-11-29T21:40:02+01:00","files":[{"path":"src/util.rs","change":"deleted","note":"moved to src/helpers.rs"},{"path":"src/helpers.rs","change":"created","note":"moved from src/util.rs"},{"path":"NOTES.md","change":"deleted","note":null}],"merges":[],"unrecorded":[]}],"unavailable":null,"bytes":102,"limit":268435456}}
> {"jsonrpc":"2.0","id":9,"method":"session/rewind","params":{"turn":0,"scope":"files"}}
< {"jsonrpc":"2.0","id":9,"result":{"turn":0,"dry_run":false,"applied":true,"files":[{"path":"src/util.rs","action":"recreate","outcome":"done","detail":null},{"path":"src/helpers.rs","action":"remove","outcome":"done","detail":null},{"path":"NOTES.md","action":"recreate","outcome":"done","detail":null}],"conflicts":0,"merges":[],"unrecorded":[],"conversation":false,"question":null,"messages":7,"notices":[]}}
```

## Long conversations

How chook keeps a conversation inside the model's window is in [context.md](context.md). For a client:

- `ContextStatus` (in `Status.context`) is `{window?, used, reported, auto_compact, threshold, compactions}`: the model's window in tokens (absent when unknown), the tokens the next request takes (`reported`: it rests on the provider's count of the last request; else chook's estimate alone), whether and at which share of the window chook compacts by itself, and how often this conversation was compacted. A meter is `used / window`.
- `ContextReport` (`session/context`) is `{model, window?, used, reported, parts: [{name, tokens}], compactions, summary?, archived_messages, archived_passages, meaning, auto_compact, threshold, auto_recall, compact_model?, history, history_recall}`. `parts` are chook's estimate per part, in this order: `system prompt`, `instructions`, `memory index`, `tools`, `summary`, `messages`, `tool results`, `attachments`, `recalled`. `archived_*` count what the archive keeps searchable; `meaning` says it also searches by meaning; `history` and `history_recall` see below.
- `Compacted` (the result of `session/compact` and the event `context_compacted`) is `{reason, tokens_before, tokens_after, summarized, elided, at, archived, summary?, model?, note?}`: `reason` is `manual`, `auto` or `overflow`; `summarized` and `elided` count the messages newly summarized and cut down to a stub; `at` is the index of the first message still sent word for word (a transcript's divider goes before it); `archived` the passages written to the archive; `summary` the summary in force and `model` who wrote it; `note` something to tell the user (the summary failed, so only stubs).
- `HistoryCompaction` (in `session/history`) is `{at, summary?, reason, created, tokens_before, tokens_after}`, oldest first; the last one is in force. `messages` always holds the whole conversation.
- Once a conversation was compacted, the model has two more tools, `search_conversation` and `read_turn`; their lines come as `tool_started` and `tool_finished` like any other.
- With the conversation history on (`[context] history`, see [context.md](context.md#searching-earlier-conversations)), the model also has `search_history`, and `read_turn` takes a `conversation`. `ContextReport` says it: `history` is `off`, `project` or `all`, `history_recall` whether automatic recall looks there too.
- `HistorySearchResult` (`history/search`) is `{enabled, mode, meaning, hits: [HistoryHit]}`: `enabled` false (and no hits) while the history is off; `meaning` says search also went by meaning. A `HistoryHit` is `{conversation, title, created, project, message, role, call?, first_line, last_line, text, score, words, meaning}`: the conversation's id (for `session/resume`), title and when it started (RFC 3339), its project, the message (numbered from 1) with who wrote it and for a tool output the call, the lines of the message the passage covers, the passage, a score for ordering, the query's words it has and whether it is close in meaning. Best first; an empty query finds nothing (but says whether the history is on).
- The JSON Schemas are `history-search-params.json`, `history-search-result.json`, `session-delete-params.json` and `session-deleted.json` in [protocol/](protocol/).

## MCP servers

The `mcp/*` methods are the terminal's `/mcp` ([mcp.md](mcp.md)): they show the servers and act on them as the user. Without file tools, or without any server configured, `mcp/list` answers with no servers and `unavailable` says why; the other methods fail with `-32000`. Changes of a server's state come as `mcp_server` events with the whole `McpServerInfo`.

| Type | Fields |
| --- | --- |
| `McpList` | `servers: [McpServerInfo], problems: [string], unavailable?` |
| `McpServerInfo` | `name, origin, transport, command, approval?, state, detail?, confinement?, protocol?, enabled, approved, tools: [McpToolInfo], resources, prompts: [McpPromptInfo]` |
| `McpToolInfo` | `name, model_name, title?, description, read_only` |
| `McpPromptInfo` | `name, description, arguments: [{name, description, required}]` |

- `origin` is `user` (the user's config) or `project` (the project's `.mcp.json`); `transport` is `stdio` or `http`; `command` the exact command line or the address.
- `state` is `needs_approval` (a project server not approved for this definition: it does not run), `off` (switched off; `detail` says where), `starting`, `ready` (its tools are offered; `detail` is its name and version) or `failed` (`detail` says why, with its last stderr line).
- `approval`, for project servers: what approving lets it do (the command, the folder, the environment variables it would get from the user's), for a dialog. A changed `.mcp.json` makes a server `needs_approval` again.
- `confinement` says how a running server is fenced in (`Landlock (ABI 7): ...`, `not confined (...)`); `protocol` the MCP version it speaks.
- `model_name` is the name the model calls a tool by, and so the `tool` of its `tool_started` and `tool_finished` events (`mcp__github__get_issue`); the title of a finished line is `<server> · <tool> {arguments}`. `read_only` is the server's mark when chook believes it (see [mcp.md](mcp.md#permissions)).
- Calls of MCP tools that need a yes come as `approval_requested` with `class` `mcp`, `title` `<server> · <tool> {arguments}` and the arguments as `diff`; `session_rule` is `allow mcp:<server>:<tool>`.

The JSON Schemas are `mcp-list.json`, `mcp-server-params.json` (`mcp/approve`, `mcp/restart`), `mcp-enable-params.json`, `mcp-prompt-params.json` and `mcp-prompt-text.json` in [protocol/](protocol/).

```text
> {"jsonrpc":"2.0","id":9,"method":"mcp/list"}
< {"jsonrpc":"2.0","id":9,"result":{"servers":[{"name":"db","origin":"project","transport":"stdio","command":"uvx mcp-server-sqlite --db-path data/app.db","approval":"runs: uvx mcp-server-sqlite --db-path data/app.db\nproject folder: read","state":"needs_approval","detail":null,"confinement":null,"protocol":null,"enabled":true,"approved":false,"tools":[],"resources":0,"prompts":[]}],"problems":[],"unavailable":null}}
> {"jsonrpc":"2.0","id":10,"method":"mcp/approve","params":{"server":"db"}}
< {"jsonrpc":"2.0","id":10,"result":{"notices":[{"kind":"note","text":"approved db for this project; it starts"}]}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"mcp_server","name":"db","state":"starting",...}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"mcp_server","name":"db","state":"ready","detail":"sqlite 0.6.2","protocol":"2025-06-18","tools":[{"name":"read_query","model_name":"mcp__db__read_query",...}],...}}
```

## Providers

A session starts with one provider and model: `-p`, `--url` and `-m` when given, else for a continued conversation (`--continue`, `--resume ID`) the provider and model it was saved with, else a project's `model`, else the provider and model the user chose last, else the user's default and its model (see [providers.md](providers.md#the-provider-and-model-you-chose-last)). It lists that provider's models (`model/list`); `model/set` picks among them. `model/set`, `effort/set` and `provider/set` are the user's choice: the engine keeps the provider, model and effort level in chook's data folder, and the next `chook serve` without `-p`, `-m` starts with them; `initialize` reports them in `status` at once, also while the provider's list is still on its way (`models_pending`). A remembered model that the list, once it is in, no longer has (and had before) gives way to the provider's model in the settings or one chosen from its list, with a notice and a `status_changed`; a continued conversation's model that its provider does not list is looked for with the providers the user chose it with and the default provider, and the conversation goes on with the one that lists it (notice, `status_changed`), else a warning notice says so. `session/resume` of a conversation of another provider switches to that provider and model when the engine's sandbox can reach it (in place, `status_changed`), else a note says to pick one of its models (`provider/set` with a restart). A saved conversation always carries the provider and model it uses now. `ConfigReport.last_choice` (`{provider, model?}`) is what a new session starts with by itself; a client that offers a choice of providers for new sessions marks it, and passes `-p` only for another one. The other providers of the user's settings, with where their keys come from, are in `chook config show --json` ([config-report.json](protocol/config-report.json)), and `chook config models PROVIDER --json` lists one provider's models as they are now ([provider-models.json](protocol/provider-models.json): `ModelInfo` as in `model/list`, the one chook would choose marked `recommended`, or `problem` with why not, as for a login). A client asks the providers it shows one at a time, each on its own: a gateway that has to wake up first then holds up only its own list.

`provider/set {provider, model?, effort?}` goes on with the conversation through another provider of the settings: the engine reads it from the config as it is now, key included (under the kernel lock the engine cannot read the config folder or run a `key_cmd`, so its supervisor does that, and starts helpers with the new provider from then on; helpers already running keep theirs). Without `model` the provider's default model is used; for a provider without one, the engine chooses a chat model from its list (as at the start, see `status`) and says which one and how to keep it in the notices; when the list cannot be read, the switch is refused. It waits for a running turn. The answer is `ProviderChanged` ([provider-changed.json](protocol/provider-changed.json)):

- without `restart`, the session uses `provider` and `model` now; a `status_changed` follows, and the next request goes to the new provider with the conversation so far. A client asks `model/list` again for the new provider's models.
- with `restart`, nothing has changed yet: the engine's sandbox (`network = "provider"`) lets it connect only to the ports of the provider it started with, and the new one needs another. As after `folders/add` (see [Folders](#folders)) the client starts `chook serve` again with `CHOOK_RESTART` set to it; the new engine goes on with the conversation through the new provider and model, whatever `-p`, `--url` and `-m` say. Later restarts (folders, the sandbox) keep the provider switched to and the model in use.

`providers/reload` tells a running engine that the user's settings changed (a provider added, changed or removed, a key kept or removed): it reads its own provider again and, when its address, key or headers changed, uses them from the next request (with a note). When its provider is gone from the settings or has no key any more, the engine says so (a warning) and goes on with what it has; a new address on a port its sandbox does not reach takes effect after a restart. Nothing changed: no notices. The desktop app sends it to every session after a change in Settings.

## Folders

A session may have several folders ([projects.md](projects.md)): a saved project (`-P NAME`), or folders added with `--add-dir`. Then every path in tool lines and approvals starts with the folder's name (`api/src/main.rs`). `initialize` and `status` carry the folders in `folders` (and the project in `project`).

The engine is locked to its folders (Landlock, an AppContainer), and that lock cannot be widened while it runs. So `folders/add` and `folders/remove` change nothing in the running engine; they check what they can, save the conversation and answer what the next engine takes over:

| Type | Fields |
| --- | --- |
| `FolderAddParams` | `path` (absolute), `read_only?` (default false), `name?` (default: the folder's name, made unique) |
| `FolderRemoveParams` | `name`: one of the session's folders; not the first of a session without a saved project |
| `FoldersChanged` | `project?, folders: [FolderInfo], conversation?, restart, unchanged?, notices?: [NoticeLine]` |

A folder that lies inside one of the session's folders, or is one, can be reached already (as [projects.md](projects.md#folders-inside-each-other) explains): the answer has `unchanged: true` and a note in `notices`, the folders stay as they are, and the client shows the note instead of restarting (`restart` is still valid: a client that restarts anyway gets the same folders). Asked writable where that folder is read-only, the same folder becomes writable, and a folder inside it is refused with how to make the whole folder writable. A folder that holds folders of the session takes their place; one around the folder a session without a saved project was started in is refused.

Otherwise the client starts `chook serve` again, with its other arguments as before and the environment variable `CHOOK_RESTART` set to `restart` (an opaque value; `--continue` and `--resume` are overridden by it), and sends `shutdown` to the old one. The new engine checks the folders itself, as at any start (they must exist, may not be `/` or the home folder, may not hold chook's config, may not overlap); if one cannot be used now (it went meanwhile), it starts with the folders of its command line and says why. It opens `conversation` (none when the conversation was still empty) with the new folders, and what became of them (a folder that took others' place) is among the notes of its `session_started`.

Both are refused (`-32000`) while a turn runs or helpers work (their workspaces stay and are listed by `workspaces/list` after the restart), without file tools, and in a helper. Session rules (answers `s`) do not carry over. The desktop app also saves a change to a saved project with `chook project add` or `rm`; the protocol methods change the session only.

The JSON Schemas are `folder-add-params.json`, `folder-remove-params.json` and `folders-changed.json` in [protocol/](protocol/).

```text
> {"jsonrpc":"2.0","id":8,"method":"folders/add","params":{"path":"/home/me/notes","read_only":true}}
< {"jsonrpc":"2.0","id":8,"result":{"project":null,"folders":[{"name":"api","path":"/home/me/api","writable":true},{"name":"notes","path":"/home/me/notes","writable":false}],"conversation":"2026-11-29-1412-3f9a","restart":"{...}"}}
```

## The sandbox

`status.sandbox` (`SandboxStatus`) says in words for the user what holds the session in now, and what `sandbox/set` can change:

| Type | Fields |
| --- | --- |
| `SandboxStatus` | `locked` (the kernel confines chook itself), `lock` (`Landlock fully enforced (ABI 7)`, or why it is off), `network?` (chook's own network, absent when it is not restricted), `folders: [SandboxFolder]`, `commands?: CommandSandbox`, `commands_off?` (why the session has no commands) |
| `SandboxFolder` | `path`, `writable`, `kind`: `project` (a folder of the session), `extra` (`[sandbox] extra_read`/`extra_write`) or `commands` (`[run] read`/`write`) |
| `CommandSandbox` | `confined` (false: commands run as the user and each one asks), `mechanism`, `layers` (`["Landlock ABI 7", "seccomp filter", "user namespace"]`; on Windows `["AppContainer …", "job object"]`), `network`, `network_text` (`network: TCP only to ports 443, 53`), `network_commands`, `network_live` (a change of the network holds from the next command on; false: it needs a restart), `network_max?` and `network_max_why?` (the most a project's file allows, and the file), `protect_git`, `git_protected` (in force now), `protect_git_fixed?` (why it cannot be switched here), `timeout_secs`, `max_timeout_secs`, `gaps` (what does not hold on this system, for warnings: `.git is not protected: …`, `commands cannot open NUL`, `no user namespaces here: …`) |

`network` (`CommandNetwork`) is one of `none` (no network for any command), `listed` (none, except HTTPS for the commands of `network_commands`), `provider` (HTTPS and DNS) and `any`: `[run] network` and `network_commands` of [commands.md](commands.md#settings) as one choice.

`sandbox/set` changes them for the rest of the session (`SandboxSetParams`: any of `network`, `network_commands`, `protect_git`); the config file stays as it is (a client writes it with `chook config set run.network …`, see [Settings outside a session](#settings-outside-a-session)). What it takes:

- **The network** is decided for each command. Where the runner gives each command its own (Linux with the seccomp filter: `network_live`), a change holds from the next command on, also while a turn runs, and the model's system prompt says so from its next request. Elsewhere (Windows: one AppContainer has the network or not) it needs a restart. `listed` with an empty list takes git's defaults.
- **`protect_git`** is a mount namespace of the runner's, set up when it starts: a change always needs a restart. On Windows, where `.git` cannot be protected, it is refused.
- **A project's `.chook/config.toml` can only tighten**: more network than its `[run] network` allows (`network_max`), or `protect_git = false` when it sets `true`, is refused with error `-32000` and the file in the message. Less is always fine. Commands that are not confined (no Landlock, `--no-lockdown`) have no network to change; that is refused too.

The answer is `SandboxChanged`: `{notices, sandbox, restart?}`. Without `restart` the change holds now and `sandbox` shows it (a `status_changed` event follows). With `restart` nothing has changed yet: as after `folders/add` (see [Folders](#folders)) the client starts `chook serve` again with `CHOOK_RESTART` set to it, and the new engine has the change, its folders, its mode and the conversation. A restart is refused while a turn runs or helpers work. Changes made with `sandbox/set` also carry over a restart for other reasons (a folder added), within what the project's file allows; helpers keep the settings of the config file.

The JSON Schemas are `sandbox-set-params.json` and `sandbox-changed.json` in [protocol/](protocol/), and `status.json` for `SandboxStatus`.

```text
> {"jsonrpc":"2.0","id":9,"method":"sandbox/set","params":{"network":"none"}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"status_changed",...,"sandbox":{...,"commands":{...,"network":"none","network_text":"no network",...}}}}
< {"jsonrpc":"2.0","id":9,"result":{"notices":[{"kind":"note","text":"commands have no network from the next command on"}],"sandbox":{...}}}
> {"jsonrpc":"2.0","id":10,"method":"sandbox/set","params":{"protect_git":false}}
< {"jsonrpc":"2.0","id":10,"result":{"notices":[...],"sandbox":{...},"restart":"{...}"}}
```

## Events

Server to client: `{"jsonrpc": "2.0", "method": "event", "params": {"type": "...", ...}}`. Clients ignore types and fields they do not know.

| `type` | Fields | When |
| --- | --- | --- |
| `session_started` | `id?, title?, resumed, messages, notes` | at the start, after `session/new` and `session/resume`; `notes` are lines for under the banner (agent status, recap) |
| `user_message` | `text, attachments?` | the question went into the conversation, with its files (also messages added during a turn, after their `message_injected`) |
| `message_queued` | `id, position, text, attachments?` | a message sent during a turn waits for its next step (see [Sending during a turn](#sending-during-a-turn)) |
| `message_injected` | `ids, text, step, new_turn` | queued messages went in: into the running turn after `step` rounds of tool calls, or (`new_turn`) as the question of the next turn |
| `queued_message_withdrawn` | `id, text, reason?` | a queued message was taken back: by `turn/withdraw`, or (`reason`) by a cancel or a hook; `text` is for the input box |
| `request_waiting` | `id, method` | the request `id` changes the session and waits for the running turn; its answer comes after it (see [During a turn](#during-a-turn)) |
| `models_changed` | `models, error?` | the provider's model list (`[ModelInfo]`, as `model/list` answers) after an `initialize` that said `models_pending`; when it could not be read within 90 s, `models` is empty and `error` says why. `model/list` asks again |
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
| `continue_requested` | `id, reason, rounds, cost?, text, more` | the question reached a limit and waits for `turn/continue` (only with `continue_prompts`, see [Limits of a question](#limits-of-a-question)) |
| `continue_resolved` | `id, keep_going` | answered (by the client; `false` also after a cancel) |
| `tool_attachments` | `id, attachments` | the files a tool call gave the model (an image `read_file` read), for showing under its line |
| `turn_finished` | `outcome, model, usage, budget, interrupted, added, nothing, returned?, retry, max_rounds, error?, limit?, summarized?` | the turn is over; outcome `answer`, `stopped`, `quit`, `rounds` or `error` |
| `usage_updated` | `source, request, turn?, session_cost?, helpers_cost?, context, budget` | a request to the model ended and its tokens and cost are counted: after each round of a turn and each summary of a compaction (see [Usage during a turn](#usage-during-a-turn)) |
| `status_changed` | `Status` | model, effort, mode, budget, cost or helpers changed |
| `tasks_updated` | `tasks` | the model's task list changed: `update_tasks`, a new or resumed conversation, a retry that took a change back; the whole list, empty when there is none |
| `helper_update` | `name, workspace, state, model?, text?, outcome?, task?` | a helper was queued, started, finished or renamed (`text`: `myproject-login finished · 2 files changed`, only when it finished; `task`: what it was asked to do as a short title, the first line of its task, at most 100 characters, from chook 0.2.10 on) |
| `helper` | `name, workspace, event` | an event of a helper agent, as its own engine sent it |
| `compaction_started` | `reason` | the model is asked for a summary of the older part (`manual`, `auto` or `overflow`), which may take a moment; cutting outputs down needs none and sends no `compaction_started`. It ends with `context_compacted`, or (when the summary failed) with the next `request_started` or `turn_finished`, or the error of `session/compact` |
| `context_compacted` | `Compacted` | the conversation was made smaller for the model; the prompt cache starts over once |
| `context_recalled` | `passages, messages, conversations?` | automatic recall sent passages of the summarized part with the question: how many, and the messages (numbered from 1) they come from; `conversations` (`[{id, title, messages}]`) are the earlier conversations some came from, with `[context] history_recall` |
| `helper_question` | `name, workspace, question` | a helper waits for an answer; again with `escalated` when passed on to the user (see [Helpers' questions, reports and the board](#helpers-questions-reports-and-the-board)) |
| `helper_question_resolved` | `name, workspace, id, by, answer?` | a helper's question was settled: by the `orchestrator`, the `user`, `timeout` or `gone` |
| `helper_report` | `name, workspace, report` | a helper's progress, warning, blocker or part done early; also overlapping claims |
| `board_posted` | `entry` | an entry went up on the team board |
| `memory_changed` | `change`, `names`, `by` | the memory changed (the model saved or forgot notes, or a client changed them) |
| `team_call` | `id, tool, arguments` | only from a helper engine: a team tool its orchestrator runs (answered with `team/reply`) |
| `command_started` | `id, command, cwd, background, tool_id?` | the model's command `id` started; `tool_id` is the `tool_started` line of its `run_command` call, which a client may draw as the command's card instead |
| `command_output` | `id, text` | more output of command `id` (stdout and stderr together, colour codes taken out), a few times a second at most |
| `command_finished` | `id, exit_code?, signal?, timed_out, stopped, error?, duration_ms, output_bytes, output_lines` | command `id` and everything it started have ended; `error` when it could not start |
| `hook_finished` | `name, event, origin, outcome, reason?, context, message?, exit_code?, duration_ms, tool?` | a hook ran (after its `tool_started` and `tool_finished` lines with tool `hook`); see [Hooks](#hooks) |
| `notice` | `kind, text` | something to tell the user: `note`, `warning`, `error` or `approval` |
| `update_available` | `version, current, url, note?` | a newer chook release is published (`0.2.0`; `current` is the running version, `url` its release page, `note` a sentence on what happens next, e.g. that it is downloaded and installed at the next start); only after `update_check: true` in `initialize`, at most once per new version and session |
| `document_indexing` | `name, stage, done, total` | a large file is being indexed: `stage` `reading`, `chunking`, `vectors` or `indexing`, `done` of `total` |
| `document_indexed` | `document` | a file is indexed and searchable (`DocumentInfo`), before its `user_message` |
| `checkpoint_recorded` | `turn, files` | the turn that just ended changed these files, and chook kept what they were (see [Checkpoints](#checkpoints)) |
| `rewound` | `Rewound` | files were put back or the conversation taken back (`session/rewind`) |
| `document_indexed` | `document` | a file is indexed and searchable (`DocumentInfo`), before its `user_message`; also a long web page, with `url` |
| `web_fetched` | `tool_id?, page` | `web_fetch` got a page (`WebPage`, see [Web](#web)), before its `tool_finished` |
| `web_searched` | `tool_id?, query, via, results, error?` | a web search ran: `web_search`, or the provider's own inside its answer (`via: "provider"`) |
| `mcp_server` | `McpServerInfo` | an MCP server's state, tools or prompts changed (see [MCP servers](#mcp-servers)) |
| `error` | `message` | something failed outside a turn |

`turn_finished` has `limit` when a limit stopped the turn: `max_cost` (with outcome `stopped`), `max_rounds` (`--max-turns`; outcome `rounds`; see [scripting.md](scripting.md#limits)), `loop` (outcome `rounds`) or `max_turn_cost` (outcome `stopped`); outcome `rounds` without `limit` is `[agent] max_rounds`. `max_rounds` is the number of rounds after which the question stops or asks (0: no limit). `summarized` is true when the turn stopped at a limit and its answer is the model's summary of the work so far. `usage` is `{prompt_tokens?, completion_tokens?, cache_read?, cache_write?, cost?, elapsed_ms}` for all requests of the turn together; `budget` is the key's spend and limit including this turn, when the provider reports them. With `nothing`, the turn stopped or failed before anything came back, and the question was taken out of the conversation again (`returned` holds it, for the input box).

## Usage during a turn

A turn with many rounds of tool calls can run for a long time; its tokens and cost are reported as they come, not only in `turn_finished`. After every request to the model, once its answer is complete, the engine sends `usage_updated` (`UsageUpdate`, schema [protocol/usage-update.json](protocol/usage-update.json)), then a `status_changed` that says the same:

- `source` is `answer` (a request of the turn) or `compaction` (a summary of the older part of the conversation).
- `request` is that request's `Usage`; `turn` the running turn so far, all its answer requests together (what `turn_finished` reports as `usage` at the end; absent outside a turn, e.g. for `/compact`).
- `session_cost` and `helpers_cost` are as in `Status`; `context` is the meter now (`ContextStatus`); `budget` the key's spend and limit with this turn so far.

The numbers are the provider's: nothing is estimated while an answer streams, so a request counts once it has ended. The key's budget comes with each answer (LiteLLM's `x-litellm-key-spend` and `x-litellm-key-max-budget` headers): `budget.spend` is the spend the first answer of the turn reported plus what the turn cost since, and no request is made for it. A helper's own `usage_updated` events come inside its `helper` events; its orchestrator's `helpers_cost` follows each of them with a `status_changed`, also while the orchestrator waits for the helper. In `--output stream-json` the event is a line like any other ([scripting.md](scripting.md)).

## The task list

The model keeps a list of the steps of its work with its tool `update_tasks` ([agent.md](agent.md#the-task-list)). Each call replaces the whole list; the engine checks it, saves it with the conversation and reports it at once as `tasks_updated {tasks}`, before the other calls of the same round have finished (say a `wait_agents`). The tool's line is a `tool_started`/`tool_finished` pair with the title `update tasks` and the detail `1/3 done · now: Fix the off-by-one`.

`TaskItem` is `{id, title, state, helper?, note?}`: `state` is `open`, `in_progress`, `done` or `blocked`; `helper` the short name of the helper working on it; `note` a word on it. At most 20 items, titles of at most 80 characters, notes of at most 160. Show the item `in_progress` without a `helper` as the current one (several may be in progress when helpers work on them).

The list is in `status` (`tasks`) and in `session/history` (`tasks`), so a client that comes later, or one that shows a resumed conversation, has it without waiting for an event. A new conversation sends `tasks_updated` with an empty list, a resumed one with its list. Helpers keep lists of their own, which come inside their `helper` events.

## Commands

The model's commands ([commands.md](commands.md)) are reported as they run: `command_started`, then `command_output` events as it prints, then `command_finished`. A foreground command belongs to its `run_command` call (`tool_id`), whose `tool_finished` follows; a background one goes on after its call, until it ends or `commands/stop`. Approving a command is an `approval_requested` with `class: "run"` and `verb: "run?"`; its `diff` is the command line.

`CommandInfo` is `{id, command, cwd, background, running, seconds, exit_code?, state, output_bytes, output_lines}`; `state` is `running`, `exit 0`, `exit 1`, `timed out`, `stopped`, `killed by signal 9` or `not started: …`. `CommandList` is `{commands: [CommandInfo], unavailable?, sandbox?}`: `unavailable` says why the session has no commands, `sandbox` how they are confined (`commands: Landlock ABI 7, no network`). `CommandOutput` is `{command: CommandInfo, text, end}`: chook keeps the first 64 KB and the last 192 KB of every command's output, and a line `[… 3.4 MB left out …]` stands for what is no longer kept; `end` is the offset for the next `since`. Commands of helpers come inside their `helper` events; `commands/*` are about the session's own.

## Hooks

[Hooks](hooks.md) are the user's commands that run on events. Each that runs comes as a line of work like a tool call (`tool_started` and `tool_finished` with tool `hook`, title ``hook `NAME` (EVENT)``, detail `ok · 0.2 s`, `refused: …` or `failed: …`), then a `hook_finished` event with the details: `origin` `user` or `project`; `outcome` `ok`, `denied` (it refused the call or the question, `reason` says why) or `failed` (`reason` says why); `context` whether it added text for the model; `message` what it has to say to the user; `tool` the call of a `PreToolUse` or `PostToolUse` hook. A question a `UserPromptSubmit` hook refused ends with `turn_finished` with `nothing`, `returned` and the hook's reason in `error`.

| Type | Fields |
| --- | --- |
| `HookList` | `hooks: [HookInfo], problems: [string], unavailable?` |
| `HookInfo` | `name, event, matcher?, run, timeout_secs, fail_closed, origin, source, approved, state, approval?` |

`state` is `ready`, `needs_approval` (a project's hook not approved for this definition: it does not run) or `off` (it cannot run in this session: no command runner, `--no-hooks`, a project's hook without a command sandbox). `approval` is, for a project's hook, what approving it lets it do, for a dialog. The JSON Schemas are `hook-list.json` and `hook-params.json` (`hooks/approve`).

## Custom commands and skills

[Custom commands](custom-commands.md) are Markdown files whose text becomes a message; skills are instructions the model loads with `use_skill` (a tool line like any other).

| Type | Fields |
| --- | --- |
| `CustomCommandList` | `commands: [CustomCommandInfo], skills: [SkillInfo], problems: [string]` |
| `CustomCommandInfo` | `name, description?, argument_hint?, origin, path, allowed_tools: [string], model?, effort?` |
| `SkillInfo` | `name, description, origin, path` |
| `CustomCommandCall` | `name, arguments` (everything after the name, as typed; default empty) |
| `CustomCommandText` | `text, allowed_tools, model?, effort?` |

`origin` is `user`, `claude-user`, `project` or `claude-project`; `problems` names files that could not be used and names taken by another file. `turn/send` with `command` sends the expanded text (the `user_message` event carries it) with the command's tools, model and effort for that turn only; a `notice` says what it set. The JSON Schemas are `custom-command-list.json`, `custom-command-call.json` and `custom-command-text.json`.

```text
> {"jsonrpc":"2.0","id":5,"method":"custom_commands/list"}
< {"jsonrpc":"2.0","id":5,"result":{"commands":[{"name":"review","description":"Review a file","argument_hint":"FILE","origin":"user","path":"/home/me/.config/chook/commands/review.md","allowed_tools":[],"model":null,"effort":null}],"skills":[],"problems":[]}}
> {"jsonrpc":"2.0","id":6,"method":"turn/send","params":{"text":"","command":{"name":"review","arguments":"src/parse.rs"}}}
< {"jsonrpc":"2.0","id":6,"result":{"queued":false}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"user_message","text":"Review src/parse.rs carefully. …"}}
```

## Scripting

`chook --output stream-json` ([scripting.md](scripting.md)) prints these same events, one per line, without the JSON-RPC envelope, and a `RunResult` ([run-result.json](protocol/run-result.json)) as the last line; `--input stream-json` reads `SendParams` lines.

## The version outside a session

`chook version --json` prints chook's version, its build (`commit?`, `date?`, `target`, as in `initialize`), the protocol version, how it was installed (`install: {kind, label, automatic}`, `kind` one of `appimage`, `deb`, `msi-user`, `msi-machine`, `zip`, `other`; `automatic` when chook puts new versions in place itself), what it knows about newer releases (`update: {check, off_because?, checked_at?, latest?, url?, note?, error?}`: whether the daily look is on and why not, when it last asked, a newer release with its page and what happens next, and why asking failed) and its `config_file` and `data_dir`. Schema: [version-report.json](protocol/version-report.json) (`VersionReport`). With `--check` it asks GitHub first, whatever the daily look said, and keeps the answer as the daily look does ([updates.md](updates.md)). The desktop app's Settings › About reads it, and its "Check for updates" runs it with `--check`.

## Settings outside a session

A client's settings screen needs no session (and a model picker none for other providers: `chook config models PROVIDER --json`, see [Providers](#providers)): `chook config show --json` prints the user's config file, the providers (built-in and configured) with where each key comes from (`env`, `keyring`, `stored-file`, `file`, `command`, `config` or `none`; never a key) and which one is the default, and the settings that `chook config set KEY VALUE ...` and `chook config unset KEY ...` change, each with the value the file sets and its default. Schema: [config-report.json](protocol/config-report.json) (`ConfigReport`). `chook config login PROVIDER [--url URL] [--model M] [--default] [--json]` keeps a key read from stdin after trying it, as `chook --login` does; with `--json` it prints a [login-report.json](protocol/login-report.json) (`LoginReport`: `ok`, the address used, whether the key was tried, the provider's models with the one chook recommends (`recommended`), where the key is kept, or the `problem`: `rejected`, `unreachable`, `unexpected` or `refused` with its details) and exits 0 whether or not the key was kept. `chook config check PROVIDER --json` tries the key a provider has now and prints the same report; `chook config remove PROVIDER` removes a provider's section and its stored key. All of them write through chook's own config editing (comments kept, the result checked, the file replaced in one step) and exit non-zero with the reason on stderr when a value is refused. The desktop app's Settings use them; changes to effort, mode and orchestration of a running session still go through `effort/set`, `mode/set` and `helpers/orchestrate`. See [usage.md](usage.md#settings-from-the-shell-chook-config).

## Example

`>` is what the client sends, `<` what it reads (events shortened).

```text
> {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1,"client_name":"demo"}}
< {"jsonrpc":"2.0","id":1,"result":{"protocol_version":1,"server_version":"0.2.11","capabilities":{"approvals":true,"helpers":true,"reasoning":false},"models":[{"id":"gemini","tier":"standard","levels":["low","high"],"start_level":"low","current":true}],"status":{"model":"gemini","provider":"work","mode":"ask","tools":true,"busy":false,"helpers":[]},"sandbox":{"root":"/home/me/app","locked":true,"lock":"Landlock fully enforced (ABI 7)","helpers":true}}}
< {"jsonrpc":"2.0","method":"event","params":{"type":"session_started","resumed":false,"messages":0,"notes":["agent mode · root ~/app · ask · Landlock fully enforced (ABI 7)"]}}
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
< {"jsonrpc":"2.0","method":"event","params":{"type":"turn_finished","outcome":"answer","model":"gemini","usage":{"prompt_tokens":1630,"completion_tokens":52,"cache_read":0,"cost":0.0004,"elapsed_ms":2310},"budget":{"spend":1.2504,"max":50.0},"interrupted":false,"added":true,"nothing":false,"retry":false,"max_rounds":200}}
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
