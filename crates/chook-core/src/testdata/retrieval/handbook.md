# Permissions and the sandbox

chook lets the model work with the files of one folder and run commands there (see [agent.md](agent.md) and [commands.md](commands.md)). This page describes what it may do there without asking, what needs your yes, what is never allowed, and how chook keeps it inside the folder.

Three things decide what happens to a tool call:

1. The **mode** of the session gives every kind of call a default.
2. **Rules** in your config, the project's config, the command line or the current session override the mode for a whole kind of call or for certain paths.
3. The **sandbox** draws the outer line: chook's own path checks everywhere, and on Linux the Landlock kernel lock. No mode and no rule reaches past it.

`chook --permissions` prints all of this for the current folder: the mode, the policy of every class with what decided it, every rule with where it came from, and the sandbox settings. In the chat, `/permissions` shows the same in a list you can change for the session.

## Modes

| Mode | What the model may do |
|------|-----------------------|
| `chat` | Nothing: no tools are sent, it is a plain chat. |
| `plan` | Read-only: list, read and search files. Changes, commands and helpers are refused. |
| `ask` | Reads inside the folder are free; every change, every command, every helper and every merge asks you first. |
| `auto-edit` | **The default.** Changes inside the folder are applied without asking (you still see each diff); commands an `allow` rule covers run; other commands, starting helpers and merging their work ask. |
| `yolo` | Everything without asking. Deny rules and the sandbox still apply. |

Choose the mode:

- with **Shift+Tab** in the chat's input box, which steps through `auto-edit`, `ask`, `plan`, `chat`, `yolo` and back to `auto-edit`. The status line under the box always shows the current mode;
- with `/mode NAME` in the chat, or `/mode` for a list;
- with `--mode NAME` on the command line. `--read-only` is the same as `--mode plan` and `--yes` the same as `--mode yolo`;
- with `mode = "..."` under `[permissions]` in the config file.

`chat` mode keeps the sandbox: switching to it only stops sending the tools, and switching back works at any time. A chat started with `--chat` (or with `agent = false` in the config) is different: it never set up the sandbox, so it stays a plain chat; restart chook without `--chat` for the file tools.

### What each mode does by default

| Class | `chat` | `plan` | `ask` | `auto-edit` | `yolo` |
|-------|--------|--------|-------|-------------|--------|
| `read` | deny | allow | allow | allow | allow |
| `write` | deny | deny | ask | allow | allow |
| `edit` | deny | deny | ask | allow | allow |
| `spawn` | deny | deny | ask | ask | allow |
| `merge` | deny | deny | ask | ask | allow |
| `run` | deny | deny | ask | ask | allow |
| `exec` | allow | allow | allow | allow | allow |
| `memory:read` | deny | allow | allow | allow | allow |
| `memory:write` | deny | deny | allow | allow | allow |
| `net` | deny | deny | ask | ask | allow |
| `mcp` (a tool marked read-only) | deny | ask | ask | allow | allow |
| `mcp` (any other tool) | deny | deny | ask | ask | allow |

For files in an extra folder of `[sandbox]` (outside the project), `ask` mode also asks before reads, and `auto-edit` asks before changes. An MCP tool counts as read-only when its server marks it so (`readOnlyHint`) and chook believes the server's marks: your own servers, never those of a project's `.mcp.json` ([mcp.md](mcp.md#permissions)); in `plan` and `chat` the other MCP tools are not even offered. Saving to the memory changes no file, so `ask` mode does not ask for it; `ask = ["memory:write"]` does.

## Classes

| Class | Covers | A glob matches |
|-------|--------|----------------|
| `read` | `read_file`, `list_files`, `search` | the path |
| `write` | `write_file` | the path |
| `edit` | `edit_file` | the path |
| `spawn` | `spawn_agent`, starting a [helper agent](subagents.md), and `message_agent`, giving one more work | the helper's name, or `<helper>@<repository>` |
| `merge` | `request_merge`, merging a helper's work | the helper's name, or `<helper>@<repository>` |
| `run` | `run_command`, the model's [commands](commands.md) (`command_output` and `stop_command` need no permission) | the command line, normalized; `*` matches anything, spaces and `/` included. A line of several commands runs without asking only when each of them is allowed ([details](commands.md#permissions)) |
| `exec` | programs chook starts for you: your editor for Ctrl+G, your shell in a helper's workspace (`/workspaces`) | the program, `editor` or `shell` |
| `memory` | the [memory](memory.md) tools: `recall`, `memory_get` (`memory:read`) and `remember`, `link_memories`, `forget_memory`, `supersede_memory` (`memory:write`) | `read` or `write` |
| `mcp` | the tools of [MCP servers](mcp.md) (`mcp__<server>__<tool>`), and `mcp_read_resource` and `mcp_list_resources` (as `<server>:read_resource`) | `<server>:<tool>`; a glob without `:` names servers (`mcp:github` is every tool of `github`) |
| `net` | reserved for a future web tool; accepted in rules, used by nothing yet | (the host, later) |

## Rules

Rules go into three lists under `[permissions]`:

```toml
[permissions]
mode = "auto-edit"
allow = ["edit:src/**", "spawn:docs-*", "run:cargo test*", "run:git diff*"]
ask = ["write", "edit:Cargo.toml"]
deny = ["read:secrets", "edit:Cargo.lock", "read:~/notes/private/**", "run:git push*"]
```

A rule is `"<class>"` for the whole class, or `"<class>:<glob>"` for part of it. In a project of several repositories, `spawn` and `merge` rules can name a repository: `ask = ["merge:*@api"]` asks before any helper's changes go into `api`, and a deny for one repository refuses the whole start or merge ([workspaces.md](workspaces.md#permissions)). `run` rules match command lines: `allow = ["run:cargo test*"]` lets the tests run without asking, `deny = ["run:git push*"]` refuses pushing; within one place (your config file, say), `run` and `run:*` only count for commands no other rule there names. `memory` rules are `memory`, `memory:read` or `memory:write`: `deny = ["memory:write"]` lets the model read the memory but not change it, `deny = ["memory"]` takes the memory away from it altogether. `mcp` rules are `mcp`, `mcp:<server>` or `mcp:<server>:<tool>`, with globs in both parts: `allow = ["mcp:github:get_*"]`, `deny = ["mcp:*:delete_*"]`.

Path globs:

- are relative to the project folder: `src/main.rs`, `src/**`, `docs/*.md`; in a project of several folders they start with the folder's name: `edit:api/**`, `read:notes/private/**` ([projects.md](projects.md#permissions));
- or absolute, for the extra folders of `[sandbox]`: `/srv/data/**`, or `~/notes/**` below your home folder;
- `*` and `?` stay within one folder name, `**` spans any number of folders (`docs/**/*.md` also matches `docs/a.md`), and `[abc]` and `{a,b}` work as usual;
- a glob that matches a folder also covers everything inside it: `read:secrets` keeps the model out of `secrets/` entirely;
- `..` is not allowed.

Globs are matched against the real path that chook resolved, with symbolic links followed, never against what the model wrote. If `link` points to `src`, then `edit:src/**` also covers `link/main.rs`. Write rules for the real paths.

A `deny` rule for reading also keeps the files out of `list_files` and `search`. Files whose reading needs your yes (an `ask` rule) are listed but not searched; the model is told to read them one at a time, so that you get asked.

Mistakes in a rule are reported with the file and line, with a suggestion for typos:

```
error: config file /home/me/.config/chook/config.toml, line 5, in [permissions]: allow entry `wirte:x`: `wirte` is not a permission class; did you mean `write`? use one of read, write, edit, spawn, merge, run, exec, memory, mcp, net
```

## Where rules come from, and which one wins

Rules and settings come from these places, from lowest to highest precedence:

1. the built-in defaults (the mode `auto-edit`, the sandbox settings below);
2. your config file (`~/.config/chook/config.toml`, or `CHOOK_CONFIG`);
3. the project's `.chook/config.toml`, which may only **tighten** (see below);
4. decisions in the session: an `s` at a prompt, the `/permissions` list, Shift+Tab and `/mode`;
5. the command line: `--mode`, `--read-only`, `--yes`, `--allow RULE`, `--ask RULE`, `--deny RULE`, `--no-lockdown`. These are your own choice for this run, so they may loosen.

How a call is decided:

1. A matching **`deny`** rule, from anywhere, refuses it. Nothing loosens a deny.
2. Otherwise the first of these with a matching rule decides: the command line, then the session, then the config files (yours and the project's together). Within one of them, `ask` beats `allow`.
3. Otherwise the mode's default applies.

That is why an `s` at a prompt can let further edits of a file through even though your config says `ask = ["edit"]`, while no answer and no flag can get past a deny.

### The project's `.chook/config.toml`

A project can bring rules of its own in `.chook/config.toml` at the top of the folder. chook reads it without asking, because it can only make things stricter. Counted are:

- `deny` and `ask` rules;
- a `mode` stricter than the one you set (for example `plan`);
- `[sandbox] exec` with fewer programs, and `network = "provider"`;
- `[memory] enabled = false`;
- `[memory] instruction_files` with fewer names than yours (the instruction files of other tools that are read, see [memory.md](memory.md#settings));
- `[helpers] orchestrate = false`, which keeps the model from acting as the orchestrator of its helpers ([subagents.md](subagents.md#the-orchestrator));
- `[mcp] enabled = false`, which starts no MCP servers in the project ([mcp.md](mcp.md)).
- `[run] enabled = false`, a stricter `[run] network`, a shorter `timeout` or `max_timeout`, fewer `background` commands, a smaller `output_limit` ([commands.md](commands.md#settings)).

A project's MCP servers come from its `.mcp.json`, not from this file, and run only after you approve them ([mcp.md](mcp.md#a-projects-servers-mcpjson)).

Everything else in the file is ignored: `allow` rules, a looser mode, `extra_read`, `extra_write`, `[run] read`, `write`, `env` and `shell`, `landlock = false`, `appcontainer = false`, `network = "any"`, names in `instruction_files` that your list does not have, `user_instruction_files`, providers and any other setting. chook names the file and every ignored key in one line when it starts:

```
ignored in /home/me/src/app/.chook/config.toml (a project file can only tighten): permissions.allow, permissions.mode = "yolo" (looser than auto-edit)
```

## Approving a call

When a call needs your yes, chook shows what it would do (for a change, the diff) and asks on one line. The first time in a session, a short legend explains the answers:

```
 ● edit_file src/parse.rs
   ⎿ Edit src/parse.rs (+1 -1)
     ...
   y yes · s yes to every edit of src/parse.rs this session · p yes, and always (adds a rule to your config) · n no · d no, and tell the model why · q stop this answer
   apply? [y/s/p/n/d/q]
```

| Key | What it does |
|-----|--------------|
| `y` | Yes, this once. |
| `s` | Yes, and to this kind of call on this file for the rest of the session (for helpers and merges: to all of them; for a command: to exactly this command line). Adds a session rule such as `allow edit:src/parse.rs`. |
| `p` | Yes, and always: shows the exact rule, for example `allow = ["edit:~/src/app/src/parse.rs"]`, and adds it to your config file after you confirm. Comments and layout of the file are kept. The rule names the file by its full path, because your config applies to every project. For a command it names the program and its subcommand (`allow = ["run:cargo test*"]`), or the whole line when it runs several commands. |
| `n` | No. The model is told that you declined. `n: use the other file` gives a reason right away. |
| `d` | No, and asks for a reason, which the model gets to see. |
| `q` | No, and stop the whole answer. Ctrl+C does the same. |

The question is asked on the terminal itself (`/dev/tty`, `CONIN$` on Windows), so it works with piped input too. Without a terminal (a script, cron, CI), a call that needs a yes is refused and the model is told to have you rerun chook in a mode that allows it.

## `/permissions`

`/permissions` opens a list in the chat's footer: one line per class with its current policy and what decided it, then every rule with its source (`user`, `project`, `session`, `flag`).

- Enter on a class steps its policy for this session through allow, ask, deny and back to "whatever the mode and the config say".
- Enter on a session rule removes it.
- Rules from config files are shown with their file and line; change them there.
- Esc closes the list.

## The sandbox

```toml
[sandbox]
landlock = true            # false: chook's own path checks only (like --no-lockdown)
appcontainer = true        # the same on Windows
extra_read = ["~/notes"]   # more folders the model may read
extra_write = ["~/scratch"] # more folders it may read and change
exec = ["editor", "screenshot"]  # what chook may start for you: "editor" (Ctrl+G), "shell" (/workspaces), "screenshot" (/screenshot); [] none
network = "provider"       # or "any"
```

### Path checks (every system)

Every path the model sends is resolved first: relative paths are joined to the project folder, `..` is resolved, symbolic links are followed, and the result must lie inside the project folder or one of the extra folders. Files that look like secrets (`.env`, private keys, credential files) are refused unless you start chook with `--allow-secrets`, and nothing inside `.git` is changed. chook's own files are always out of reach, even when they lie inside the folder (for example when you start chook in your home folder): the config file, the stored keys and chook's data folder with the audit log and the memory.

### Folders of a project

A project of several folders ([projects.md](projects.md)) is checked the same way, folder by folder: a path's first part names the folder, `..` cannot climb above the folders, a link from one folder into another counts as the folder it leads into, and a read-only folder refuses every change. Landlock and the AppContainer grant each folder read-write or read-only, as the project says. The folders come from your own config folder (a saved project) or the command line, never from a project's own config; each folder's `.chook/config.toml` can only tighten, and its path rules apply to that folder. Folders added while chook runs (`/add-dir`) start the session again, since the kernel lock cannot be widened.

### Extra folders

`extra_read` and `extra_write` take absolute paths or paths starting with `~/`. They must exist. `/`, your whole home folder, and folders holding chook's config file or stored keys are refused. The model sees these folders under their full path and is told about them. Extra folders can only come from your own config file, never from a project's.

### Landlock (Linux)

On Linux 5.13 and later, chook asks the kernel to lock the whole process in when it starts. After that, chook itself can only read and write inside the project folder, chook's data folder and the extra folders, read the system files that HTTPS and name lookups need, and start no programs at all (the model's commands run in a sandbox of their own that chook starts before the lock, see [commands.md](commands.md#the-sandbox)). Even a bug in chook or a swapped symbolic link cannot reach anything else. The startup line says how much of it holds:

```
agent mode · root ~/src/app · auto-edit · Landlock fully enforced (ABI 7) · network: TCP only to ports 443, 53
```

`landlock = false` or `--no-lockdown` switches the lock off; the path checks, modes and rules still apply.

### AppContainer (Windows)

On Windows chook runs in an AppContainer inside a job object instead: it can read and write the same folders as under Landlock (the project folder, chook's data folder, the extra folders), read Windows' own system files, your themes and your global `CHOOK.md`, and start no programs. chook's config file and keys, which on Windows lie in the data folder, stay out of its reach. Since Windows can confine a program only when it starts, the chook you start stays outside, starts a sandboxed copy of itself and waits for it. The startup line says `AppContainer fully enforced (profile …)`.

`appcontainer = false` or `--no-lockdown` switches it off. When it cannot be set up, or the provider runs on the same computer (Windows does not let AppContainer programs connect to it), the startup line says `AppContainer not enforced (…)` with the reason and chook runs with the path checks. [windows.md](windows.md#the-sandbox-appcontainer) has the details.

### Network

With `network = "provider"` (the default), a locked chook may open TCP connections only to:

- the port of your provider's address (from its URL; 443 for `https`, 80 for `http`),
- port 53, for name lookups that fall back to TCP,
- the port of a proxy set in `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY`.

Opening a listening TCP port is refused as well. This needs Landlock ABI 4 (Linux 6.7) or later; the startup line says `network: TCP only to ports …` when it holds and `network not restricted …` with the reason when the kernel is older. Ordinary name lookups use UDP, which Landlock does not restrict before ABI 10, so they keep working; lookups through systemd-resolved go through a local socket, which is not restricted either. Helper agents restrict themselves the same way.

Because of this, `/login` to a provider on a different port cannot reach it in a locked session; set `network = "any"` or log in from a new chook. `network = "any"` leaves the network alone.

On Windows the AppContainer gets the whole network or none, so `network = "provider"` cannot be enforced there; the startup line says `network not limited to the provider`. Limiting it further would need firewall rules, which need administrator rights.

### What the sandbox does not cover

- **Programs.** Landlock (on Windows, the job object) forbids the session to start programs; the few things chook starts for you go through the supervisor (below), the model's commands run in a sandbox of their own, started before the lock ([commands.md](commands.md#the-sandbox)), and MCP servers go through the MCP host, which fences each stdio server in on its own ([mcp.md](mcp.md#the-sandbox)).
- **Unix sockets.** Name lookups through systemd-resolved and the Wayland clipboard need them; the file tools cannot open sockets anyway.
- **UDP**, see above.
- **What came before the lock.** The config file and the API key are read, and a `key_cmd` is run, before the lock goes on (on Windows, by the chook outside the AppContainer).
- **Hard links** inside the folder to files outside it cannot be told apart from ordinary files.
- **The network on Windows**, and a provider on the same computer there, see above.
- **macOS** has no sandbox for chook yet. Modes, rules, the project file's limits, the path checks and the supervisor work the same there; the startup line says "Landlock not enforced (Landlock exists only on Linux)" and the network is not restricted.

## The supervisor: what the locked chook asks for

A locked chook cannot write its config folder or start programs. So that this does not get in your way, chook starts a second copy of itself before the lock goes on, the *supervisor*, which stays unlocked and does a few narrowly described things on request:

| Request | What it does | Checks |
|---------|--------------|--------|
| `run_editor` | Ctrl+G: writes your text to a temporary file in its own private folder (see [architecture.md](architecture.md#temporary-files)), runs your `$VISUAL` / `$EDITOR` (else `vi`) on your terminal, and returns the edited text. chook gives the terminal free while it runs. | only when `[sandbox] exec` lists `editor`; the editor is your own setting, the text only goes into the file |
| `save_login` | `/login`: keeps the key in the system keyring or the key file, and writes the provider's address, model and the default to your config file | provider and model names, `http(s)` address, a key without control characters; writes only your config file and key store |
| `add_rule` | `p` at a prompt: appends the rule to your config file | the class, policy and glob are checked like any rule; no `..`; writes only your config file |
| `screenshot` | `/screenshot`: a screenshot you take; your desktop asks what (the desktop portal, else `grim`/`slurp` or `maim`; the snipping overlay on Windows) | only when `[sandbox] exec` lists `screenshot`; only ever sent for your `/screenshot`, never for the model, which has no tool for it |
| `read_file` | a file you attached from outside the project (`@~/Downloads/x.png`, `/attach`, `-a`), after you said yes | an absolute path to a plain file of at most 32 MB that is an image, a PDF or text; never one that looks like it holds secrets (`.env`, keys, the folders of SSH, GnuPG and cloud tools) nor chook's own config, keys and data |

It also runs git and the [helper agents](subagents.md), in a git repository. The supervisor never runs a shell or a command made from the model's text, accepts nothing but these fixed requests, and finds your config file and key store itself; the locked chook cannot point it anywhere else.

MCP servers have a host of their own, `chook __mcp-host`, started before the lock like the supervisor and given the server definitions then. It starts, stops and talks to those servers only, by name; it takes no program or address from the session ([mcp.md](mcp.md#the-sandbox)).

The supervisor starts whenever the file tools and the Landlock lock (on Windows, the AppContainer) are on, and in a git repository for the helpers. Without the lock chook does these things itself.

## The audit log

Every tool call is appended to `audit.log` in chook's data folder, one JSON line each. Besides the tool, the paths and the outcome, each line records the decision, the rule that made it and where that rule came from, and your answer if you were asked:

```json
{"time":"2026-11-27T14:39:01.635Z","tool":"read_file","paths":["private/plan.txt"],"outcome":"denied","bytes":0,"detail":"Not allowed: ...","decision":"deny","rule":"deny read:private","source":"user /home/me/.config/chook/config.toml:2"}
{"time":"2026-11-27T14:40:12.101Z","tool":"edit_file","paths":["src/parse.rs"],"outcome":"approved","bytes":2210,"decision":"ask","source":"mode ask (command line)","answer":"s"}
{"time":"2026-11-29T10:02:11.402Z","tool":"run_command","paths":[],"outcome":"approved","bytes":512,"decision":"allow","rule":"allow run:cargo test*","source":"user /home/me/.config/chook/config.toml:4","command":"cargo test -p parser","cwd":".","id":3,"exit":0,"ended":"exit 0","duration_ms":4210}
{"time":"2026-11-29T10:02:44.318Z","tool":"mcp__github__create_issue","paths":["github:create_issue"],"outcome":"approved","bytes":0,"decision":"ask","source":"mode auto-edit (built-in default)","answer":"y"}
```
# Helper agents

When the model works with your files ([agent.md](agent.md)) inside a git repository, it can hand work to *helper agents*. A helper is another chook session with the same file tools, running in the background in its own copy of the project. Several can work at the same time. Nothing a helper does reaches your project until you have seen the changes and said yes.

```sh
cd ~/src/my-project            # a git repository
chook --allow spawn "the README and the CLI help disagree about the flags; \
                    have one helper fix the README and one the help text"
```

A typical run looks like this:

```
agent mode · root ~/src/my-project · auto-edit · Landlock fully enforced (ABI 7) · network: TCP only to ports 443, 53 · helpers: orchestrator, up to 3 at once · gemini · each locked in with Landlock
✓ started helper my-project-fix-readme
✓ started helper my-project-fix-help
◝ my-project-fix-readme (gemini) working… 41s
◝ my-project-fix-help (gemini) working… 38s
✓ my-project-fix-help finished · 1 file changed
✓ my-project-fix-readme finished · 1 file changed
✓ waited for helpers
✓ looked at the changes of my-project-fix-readme
Merge helper my-project-fix-readme into main (1 file, +3 -3)
diff --git a/README.md b/README.md
...
merge? [y/s/p/n/d/q] y
✓ merged my-project-fix-readme into main (4f1c2a9e0b)
```

## What the model can do

When helpers are available, the model gets six more tools:

| Tool | What it does |
|------|--------------|
| `spawn_agent` | Start a helper on a task, optionally with a few words for the workspace name, a *short name*, a model and, in a project of several repositories, the repositories it gets a copy of. Returns at once; the helper works in the background. In `ask` and `auto-edit` mode it asks you first (the class `spawn`, see [permissions.md](permissions.md)). |
| `agent_status` | State of one helper or all of them: queued, running, done, failed, timeout, interrupted or merged; how long it ran, how many files it changed, and its final answer. |
| `wait_agents` | Wait until helpers have finished (all running ones, or the ones named; optionally with a time limit). Ctrl+C stops the wait; the helpers keep working. |
| `agent_diff` | The changes of a finished helper: a summary per file and the patch (long patches are cut for the model; you always see all of it). |
| `message_agent` | Send a helper more instructions: more work, corrections after a look at its changes, answers to its open questions. A helper waiting on its question (`ask_orchestrator`, below) gets the text as the answer at once; with `escalate: true` the question goes to you instead, with the text as the model's note. Otherwise a running helper takes them in a turn of its own once its current one is over; a finished helper that is not merged yet continues its conversation in its workspace, on top of what it changed (as *resume* in `/workspaces` does). A merged helper cannot continue. It is decided like `spawn_agent` (the class `spawn`), so in `ask` and `auto-edit` mode it asks you first. |
| `request_merge` | Ask you to merge a finished helper's changes into your project. |
| `board_post`, `board_search`, `board_read` | The team board, which the model and every helper read (see [Questions, reports and the team board](#questions-reports-and-the-team-board)). |
| `board_promote` | Keep decisions and interfaces of the board as notes in the project's memory (decided like the memory's own writes, `memory:write`). |

The model is told that helpers cannot see the conversation, so it should give each one a complete task, and that it should look at the changes with `agent_diff` before asking to merge. How much it hands out depends on whether it is the *orchestrator* (the default, see below).

## The orchestrator

By default the model you talk to acts as an orchestrator: it plans the work and hands it to helpers instead of doing most of it itself. It is told to

- understand the request and read enough of the code to plan;
- split the work into independent tasks and start helpers for them in parallel, up to `max_agents` at once, keeping tightly coupled changes in one helper so that helpers do not get in each other's way;
- give each helper a stable short name per area of work (`docs`, `tests`, `api`), so that it keeps what it knows across runs, and a self-contained task: the goal, the files and places, constraints, how the result is checked and what "done" means, because a helper cannot see the conversation;
- keep track of the helpers (`wait_agents`, `agent_status`), which, like its next tool result, bring the helpers' questions and warnings; answer a question with `message_agent` (or pass it on to you), react to warnings by steering the helpers concerned, and send follow-up work or corrections to an existing helper with `message_agent` instead of starting a new one;
- put the decisions and interfaces helpers share on the team board, and keep the lasting ones for the project with `board_promote` at the end;
- review every result critically with `agent_diff`, send it back with concrete corrections when it is not right, and only then ask you to merge it with `request_merge`;
- do only what is not worth delegating itself: answering questions, edits of a few lines, coordination, merge conflicts and the final integration;
- tell you at the end which helper did what.

Helpers in turn are told to decide sensibly themselves and to ask the orchestrator only when a decision changes the result and they cannot make it well alone; to report early what affects others; to claim the files they will change and look on the board before they build on others' work; that the orchestrator may send them follow-up instructions; to build and run the relevant tests in their copy before they finish (they can run [commands](commands.md) there, sandboxed like yours); and to end with a summary for its review: what they changed and in which files, which commands they ran and what those reported, and what is still open. The orchestrator says in each task which tests to run and asks for the test results when a summary lacks them.

The orchestrator needs helpers: in a folder that is not a git repository, in `plan` and `chat` mode, and when a rule denies `spawn`, the model is not told to orchestrate. With `orchestrate = false` (below) the model gets the earlier advice instead: use helpers for independent pieces of work that touch different files, and do small or tightly coupled changes itself. `/orchestrate off` does the same for the rest of a session, `/orchestrate on` switches back, and `/orchestrate` alone says which applies. The start line says `helpers: orchestrator, up to 3 at once` while the orchestrator is on, and `chook --permissions` says where the setting comes from. The desktop app has no switch for it yet; it follows the config file.

The short name is what the model calls the helper, for example `login` or `docs`: lower-case letters, digits and dashes, starting with a letter, at most 24 characters, and not used by another helper of the same session. The other helper tools accept it in place of the workspace name, the helper's line shows it (`login · my-project-fix-login (gemini) working…`), and programs that drive chook (see [protocol.md](protocol.md)) use it to watch the helper and send it messages. The workspace keeps its `<project>-<words>` name.

Helpers cannot start helpers of their own.

## Questions, reports and the team board

Helpers do not work blind any more: they can talk to the orchestrator while they work, and everyone shares a board. There is still no messaging from helper to helper: everything goes through the orchestrator or the board.

A helper has five more tools:

| Tool | What it does |
|------|--------------|
| `ask_orchestrator` | A question (with suggested answers, optionally), for a decision the helper cannot make well alone. The helper waits for the answer, up to `question_timeout` (300 seconds by default). |
| `report` | A short message without waiting: `progress`, `warning` (something the orchestrator or other helpers should know now), `blocker` (it cannot go on without help) or `done-early` (a part others wait for is ready). |
| `board_post` | An entry on the team board: a `decision`, an `interface` (a function, type or format others build on), a `claim` ("I am changing these files"), a `question` or a `note`, with the paths it is about. |
| `board_search` | The board's entries that match some words, by words and by meaning (when the memory has an embedding model, see [memory.md](memory.md)). |
| `board_read` | The board's entries, oldest first, or those after an id. |

**Questions.** The question reaches the orchestrator in the result of its `wait_agents` (which stops for it at once, even while other helpers still work), in `agent_status`, and in the result of whatever tool it calls next. It answers with `message_agent`, and the helper goes on with the answer. When only you can decide, the orchestrator passes the question on (`message_agent` with `escalate: true`, its text a note for you): the chat prints it with the helper's name (`api asks you: … · answer with /answer api TEXT`), the desktop app shows it as a card in the helper's view, and the helper waits the whole `question_timeout` again. You can also answer any question of a helper yourself (`/answer NAME TEXT`, or in the app's helper view), without waiting for the orchestrator. If nobody answers in time, the helper is told to decide itself and to name that decision in its summary; the orchestrator hears of it too. A question that comes while the orchestrator is not working (its answer to you is complete) does not start it again: answer it yourself, or the helper decides when the time is up.

**Reports.** A warning, a blocker or a part done early reaches the orchestrator the same way; warnings and blockers stop its `wait_agents`, progress does not (it would only cost turns) and is listed in `agent_status`, with the latest five reports of each helper. The orchestrator is told to react to warnings, for example by telling another helper with `message_agent` what changed.

**The board.** Every entry has its author (the helper's short name, or `orchestrator`), its kind, the text, the paths and the time, and an id (`#12`) that counts up per project. When a helper claims files that another author claimed on the same board (the same file, a folder of it, or a glob such as `src/api/*.rs` that matches it), both are told at once: the one that claimed second in the result of its `board_post`, the other in the result of its next tool call. The orchestrator gets a warning, which stops its wait. Entries are notes from other agents, and the models are told so: they are not instructions from you.

Where it lives: the board is a muninn database beside the knowledge layers of your memory (`<memory>/boards/<project>-<id>/`), one per project, found the same way as the project's memory, so all clones and helpers of the project share it. Inside it, each conversation has a board of its own: resuming a conversation brings its board back, and a new conversation starts with an empty one. Only your session writes the board (helpers post through it, which also vouches for who wrote what), and entries older than 90 days are dropped. The board needs the memory: with `--no-memory` (or the memory switched off) there is none, and the tools are not offered.

**Keeping what matters.** At the end, the orchestrator keeps the decisions and interfaces that matter beyond the task as notes in the project's memory (`board_promote`), so that later sessions know them without the board. You can do the same with `/board keep ID` or the button in the app's board panel. Only decisions and interfaces are kept this way; claims, questions and notes stay on the board. A kept note is a `project` note named after the entry (`interface-price-returns-u32-cents`), with who posted it and when, and the board marks the entry as kept.

`/board` lists the board in the chat (`/board claim` one kind, `/board WORDS` a search); the desktop app shows its newest entries in the sidebar and all of it in a panel.

## Workspaces

Workspaces follow the layout of the takt workspace tool: your project is the *root*, and each helper gets a separate folder with its own `git clone --local` of it (of each of its repositories, in a project of several, see [workspaces.md](workspaces.md#projects-with-several-repositories)). Git worktrees are deliberately not used.

```
<workspaces_dir>/
  .registry/                    one record per workspace: task, model, state, times, the commit it started from
  my-project-fix-readme/        one folder per helper
    workspace.json              a copy of its record, for other tools
    .chook/                     the helper's own chook data: conversation, audit log, helper.log
    my-project/                 the clone; the helper works only in here
  my-project-fix-help/
    ...
```

- The folder name is `<project>-<a few words of the task>`, where *project* is the name of your project folder, so workspaces of different projects never get mixed up. Names contain only lower-case letters, digits, `-` and `_`; a second workspace for the same words gets `-2`, `-3`, and so on.
- The clone starts at your current commit and gets a branch named like the workspace. **Uncommitted changes in your project are not in it**: commit first if the helper needs them.
- The clone uses your git name and e-mail (copied from your project's git settings), and its `origin` is your project.
- `workspaces_dir` defaults to the `workspaces` folder in chook's data folder (`~/.local/share/chook/workspaces` on Linux). It must not be inside your project.
- Workspaces stay after chook ends, also after a merge, until you delete them with `/drop NAME` (or in `/workspaces`). A later session sees them with everything known about them and can merge, resume and drop them; [workspaces.md](workspaces.md) describes the workspace manager. `chook --workspaces` lists the workspaces of all projects without starting a chat.

## Memory

Helpers share your [memory](memory.md): a helper reads your global and project facts and your `CHOOK.md`, but saves its own notes only to its workspace and to its own agent layer. The agent layer is kept under the helper's short name and project: a helper started again under the same short name finds what it learned before (see [memory.md](memory.md)). After a merge, chook asks whether to keep the helper's notes for the project, for every project, or not at all (`yolo` mode keeps them for the project); `/drop NAME` deletes the notes that were not kept, together with the workspace.

## Merging

When a helper finishes, chook commits whatever it changed in its clone, with the message `<first line of the task> (chook subagent, <model>)`. These commits are never signed: the branch is internal, and several helpers asking for a GPG passphrase at once would be no fun.

`request_merge` (or `/merge NAME` in the chat) shows you the full diff with the same question as any other change, `merge? [y/s/p/n/d/q]` (the class `merge`; `yolo` mode or an `allow = ["merge"]` rule merges without asking, `/merge` always asks). When you agree, chook merges the helper's branch into your project's current branch with `git merge --no-ff`, so the history shows a merge commit `Merge chook helper <name>` whose second parent is the helper's commit. No branch is left behind in your project.

The merge runs with **your own git settings**: if you sign your commits, the merge commit is signed, with your key, exactly as if you had typed `git merge` yourself; your hooks run too. chook tries exactly once. If the merge fails, because of a conflict, because signing failed (for example a locked key), or for any other reason, chook runs `git merge --abort`, so your project is as it was, and tells you and the model what went wrong. It never retries on its own.

chook refuses to merge when your project has uncommitted changes to files the merge would touch (including untracked files in the way), and when another merge is in progress. Uncommitted changes to other files are fine.

## In the chat

| Command | What it does |
|---------|--------------|
| `/agents` | The helper workspaces of this project, with state, model, time and changed files. |
| `/orchestrate [on\|off]` | Whether the model is the orchestrator of its helpers, for the rest of the session (see [The orchestrator](#the-orchestrator)). |
| `/workspaces` | The workspace manager: every workspace of the project with its changes and size; watch, merge, resume, rename, open, drop, prune ([workspaces.md](workspaces.md)). |
| `/helpers` | This session's helpers: number, name, state, what they do, tokens, cost, time. |
| `/watch NAME` | Watch a helper: its output so far and then live; what you type goes to it. `/main` goes back. |
| `/cancel NAME` | Stop a helper; what it changed so far is committed in its workspace. |
| `/nick NAME NEW` | Give a helper a new short name; the model can keep using the old one. |
| `/merge NAME` | Review a helper's changes and merge them, as described above. |
| `/drop NAME` | Delete a helper's workspace (the clone, its branch, its log and the memory notes it kept there). Asks first. |
| `/answer NAME TEXT` | Answer a helper's open question yourself (see [Questions, reports and the team board](#questions-reports-and-the-team-board)). |
| `/board [KIND\|WORDS\|keep ID…]` | The team board: all entries, one kind (`decision`, `interface`, `claim`, `question`, `note`), a search, or keep entries as project notes. |

The helper panel under the status line has a row for each helper of the session: its state, what it does right now, its tokens, cost and time. Alt+1 to Alt+9 (or Alt+↓ and Enter in the panel) open a helper's view, where you watch it work and talk to it; Alt+0 or Esc go back to your conversation. [tui.md](tui.md) has all the keys. That a helper finished is still printed in the conversation, before your next prompt. On a terminal too small for the panel (under 10 rows), a helper's line moves in the conversation while chook is busy, as before.

### When a helper asks

A helper applies its changes without asking, except where an `ask` rule of yours says so (for example `ask = ["edit:Cargo.toml"]`). Such a question comes to your chat, with the helper's name in front (`● login · edit_file Cargo.toml`), and the helper waits for your answer. While the main agent is busy, the panel and the status line show `login asks · Alt+1`, and the question is put to you when you open that helper's view or when the answer is done. `p` is not offered to helpers: a rule in your config is yours to write, so `p` allows the change for the rest of that helper's session instead. Programs that drive chook decide themselves whether they want helpers' questions (see [protocol.md](protocol.md#helpers-approvals)); otherwise they are answered "nobody can be asked", as before.

When chook ends while helpers still work (for example after a one-shot question whose answer did not wait for them), the helpers are stopped, whatever they changed so far is committed in their workspace, and the workspace is marked *interrupted*.

## How it works

### Why a supervisor

On Linux, chook locks itself in with Landlock: after startup it can only touch the project folder and its data folder, and it cannot start any program (see [permissions.md](permissions.md#landlock-linux)). Running git and starting helpers needs exactly that. So, before the lock goes on, chook starts a second copy of itself, the *supervisor*, connected through a pair of pipes. On Windows it is the same, with an AppContainer instead of Landlock: the chook you start launches the supervisor, then starts the sandboxed copy of itself and hands it the pipes. The supervisor is not locked, which is why it is kept small and strict:

- It accepts only a fixed set of requests, one JSON line each. For helpers: `create_workspace{task, name_hint, short_name?, repos?, session?}`, `start_agent{workspace, task, model}`, `resume{workspace, text, model?, short_name?}`, `status{workspace?}`, `inspect{workspace?, files}`, `diff{workspace}`, `merge{workspace}`, `delete{workspace}`, `prune`, `shell{workspace}`, `helper_message{workspace, text}`, `cancel_helper{workspace}`, `helper_approval{workspace, id, decision, reason?}`, `helper_reply{workspace, id, text}` and `helper_notice{workspace, text}` (the orchestrator's answers to a helper's questions and board calls, and news such as an overlapping claim) and `rename_helper{workspace, short_name}`. For the locked session itself: `run_editor{text}` (Ctrl+G), `save_login{provider, url?, model?, key, make_default}` (`/login`) and `add_rule{class, glob?, policy}` (`p` at a prompt), described in [permissions.md](permissions.md#the-supervisor-what-the-locked-chook-asks-for). And `shutdown`. Anything else, including a known request with an unknown field, gets an error.
- It never runs a shell or a command made from the model's text (`shell` starts your own shell for you, on your terminal, only when `[sandbox] exec` lists it and only from the chat). Git is called with fixed argument lists; workspace names and model names are checked against a strict pattern (no `/`, no `..`, no leading `-`), and commit ids from records are checked to be hex; every path it touches is a checked name below the workspaces folder, or one of your project's repositories.
- A helper gets its task as a message over its JSON-RPC connection, never on the command line.
- It only works on workspaces that belong to the project it was started for.
- In workspaces, git runs with hooks and the file system monitor switched off, so a file planted in a clone cannot make the supervisor start a program. (The file tools refuse to write inside `.git` in the first place.)
- It runs in its own process group, so Ctrl+C in the terminal stops the answer but not the helpers.
- It exits when chook does (when the pipe closes), stopping the helpers that still run.

The supervisor starts whenever the file tools and the Landlock lock (on Windows, the AppContainer) are on, and also without the lock when the folder is the top of a git repository or holds some. The helper requests work only then; otherwise there are no helper tools, and the model is told why.

### Helpers

A helper is `chook serve --stdio` (the engine protocol of [protocol.md](protocol.md)) started by the supervisor with `--root <its clone> --yes` (with several repositories, `--root <its workspace folder>`; a resumed helper also gets `--continue`) (so in `yolo` mode; deny rules from your config still apply to it), the same provider (`-p` or `--url`) and the chosen model. It finds its API key itself, before it locks itself in, from the same environment, so `key_cmd` works for helpers too. Its data folder is the workspace's `.chook` folder (through `CHOOK_DATA_DIR`), so its conversation and audit log are kept apart from yours. What it logs to stderr is kept in `.chook/helper.log`, starting with its own status line. It opens your memory folder (`CHOOK_MEMORY_DIR`) in its workspace's region (`CHOOK_MEMORY_WORKSPACE`), with write access to that region and its own agent layer only; when your session runs with `--no-memory`, the helper gets `--no-memory` too.

The supervisor speaks JSON-RPC with it: it sends the task as the first message, relays its approval requests to your session (which asks you, or answers "nobody can be asked" when nobody can be; then a rule that asks makes the helper skip that call and say so), passes on messages sent to the helper while it works (each answered in a turn of its own), and asks it to end once its last turn is over. Its answers become the helper's summary. Every event of the helper (its answer as it is written, each tool call) is relayed to your session, tagged with the helper's name; the terminal shows the helper's line and its final line, and a program driving chook can show all of it.

A helper applies its changes without asking: it works on a copy, and you review everything at the merge. Its commands run without asking too (it runs in `yolo` mode), in a runner of its own that holds them in the helper's clone exactly as yours are held in the project ([commands.md](commands.md#the-sandbox)); your `deny` and `ask` rules for `run` still apply, and an `ask` comes to you as a question.

### What is confined, per system

| | Linux | Windows | macOS |
|---|---|---|---|
| Your chook session | Landlock: project folder and data folder only, no programs | AppContainer: the same folders, no programs | path checks |
| Supervisor | not confined; fixed requests only (see above) | same | same |
| Each helper | Landlock: its clone, its `.chook` folder and the memory folder only, no programs | AppContainer of its own: the same folders, no programs | path checks only |
| Commands (yours and each helper's) | a runner of their own: Landlock with programs allowed in the project or clone, the toolchains and the system; seccomp; a pid namespace per command | an AppContainer of their own, a job per command | not confined: each command asks |

On Linux each helper locks itself in at startup exactly like chook does, network restriction included; its log starts with a line such as `agent mode · root …/my-project · yolo · Landlock fully enforced (ABI 7) · network: TCP only to ports 443, 53`, and `agent_status` reports it. A helper cannot read or change your project, other workspaces, or the record of its workspace (a helper with several repositories can reach the copy `workspace.json` in its folder, which chook does not trust).

On Windows each helper does the same in Windows' way: it starts a copy of itself in an AppContainer of its own, with a job object, opened to exactly those folders; its log starts with `… · AppContainer fully enforced (profile chook.helper.…, 3 folders) · …`. It cannot reach your project or other workspaces either. When a helper is stopped, what was opened for it is taken back right away (see [windows.md](windows.md#the-sandbox-appcontainer)).

macOS can only confine a process from the outside, when it is started (a Seatbelt profile). The supervisor starts every helper through one function meant for exactly that, but it does not confine them there yet: chook says "helpers are not kernel-sandboxed on this system" at startup, and the helpers rely on the path checks of the file tools, like your own session does there.

Not confined anywhere: the supervisor itself. With `network = "provider"`, helpers, like your session, can open TCP connections only to the provider's port (on Linux 6.7 and later; not on Windows).

## Settings

In the config file (`chook --init-config` writes a commented one):

```toml
# Where workspaces live (default: the "workspaces" folder in chook's data folder).
workspaces_dir = "~/chook-workspaces"
# How many helpers run at once; more wait in a queue (1 to 16, default 3).
max_agents = 3
# The helpers' model (default: the model you are chatting with).
subagent_model = "mistral-small"
# Minutes a helper may work before it is stopped (default 15).
subagent_timeout = 15
# Seconds a helper waits for the answer to its question before it decides
# itself (default 300); the time it waits counts towards subagent_timeout.
question_timeout = 300

[helpers]
# The model you talk to plans and hands the work to helpers (default true);
# false: it does most of the work itself and delegates independent parts.
orchestrate = true
```

A project's `.chook/config.toml` can switch the orchestrator off for everyone who works in it (`[helpers] orchestrate = false`), but not on: like the rest of that file, it can only make chook more careful ([permissions.md](permissions.md#the-projects-chookconfigtoml)).

The model can still pick another model for a single helper. A helper that runs out of time is stopped; what it changed until then is committed in its workspace and can be looked at and merged like any other.

`CHOOK_DATA_DIR` moves chook's data folder (conversations, history, audit log, and the default workspaces folder) for any chook session, not just helpers.
# Updates

How chook finds out about new versions and installs them, what it checks before it installs anything, and what it sends. For maintainers: the one-time setup of the signing keys, and, at the end, why chook has an updater of its own instead of [Velopack](https://velopack.io).

## The daily look for a new version

Once a day, when you start a chat in the terminal, chook asks GitHub whether a newer release is out. If there is one, a line under the banner says so:

```
chook 0.2.0 is out (you have 0.1.0): https://github.com/KRuskowski/chook/releases/tag/v0.2.0
```

A second line says what happens next: the new version is downloaded already and will be installed the next time you start chook, or what to do for your kind of installation (below). The desktop app shows the same as a small notice.

**When it asks.** At most once every 24 hours, counted from the last attempt, whether GitHub answered or not (so a computer without a network connection does not try at every start). The answer is kept in `update-check.json` in chook's data folder (`~/.local/share/chook` on Linux, `%APPDATA%\chook` on Windows), so the line also appears on later starts without asking again. The look runs in the background: the chat starts at once, and chook gives up after two seconds when GitHub does not answer. A failed look is silent.

**When it does not ask:**

- `check = false` under `[updates]` in the config file:

  ```toml
  [updates]
  check = false
  ```

- the environment variable `CHOOK_NO_UPDATE_CHECK=1` (any value except empty, `0` or `false`);
- in CI (the `CI` variable is set, as in GitHub Actions, GitLab CI and most others);
- when chook does not run in a terminal: a question on the command line (`chook "question"`), piped input or output, scripts;
- in helper agents;
- in `chook serve`, unless the program that drives it asks for it (the desktop app does; see [protocol.md](protocol.md)).

**What is sent.** One HTTPS request to `api.github.com`, for `/repos/KRuskowski/chook/releases/latest`, and nothing else. It carries only what HTTP needs: the header `User-Agent: chook` (GitHub refuses requests without one), `Accept`, and after the first time the `ETag` GitHub sent with its last answer (the same for everybody; it lets GitHub answer "unchanged" without counting the request against its limit of 60 requests an hour per address). No version number, no identifier, no cookie, no key. GitHub sees your IP address, as with any visit to a web page. A proxy set in `HTTPS_PROXY` is used, as for all of chook's connections.

**In the sandbox.** A chat with the file tools is locked into the project folder, and on Linux its network may be limited to the provider's port. The look (and the download of a new version, below) is then made by chook's supervisor, the small helper process outside the lock that already writes your config and starts your editor; it takes no input for this, so it can only ever ask GitHub that one question and fetch that one release. A chat without file tools does it itself.

GitHub's `releases/latest` never names a draft or a pre-release, so you hear about releases only once they are published.

## Installing a new version

| Installed as | `chook update` | At the next start |
|---|---|---|
| AppImage (Linux) | downloads, checks and installs it | installed by itself (downloaded in the background before) |
| Windows installer, just for you (the default) | downloads, checks and installs it | installed by itself |
| Windows zip | downloads, checks and installs it | installed by itself |
| Debian package, with chook's apt repository | says to run `sudo apt update && sudo apt upgrade` | apt does it, like every package |
| Debian package, without the repository | downloads and checks it, then shows the `sudo apt install ./…` line to run | nothing (it needs administrator rights) |
| Windows installer for all users (`ALLUSERS=1`) | says: installed for all users, ask your administrator or run the new MSI as administrator | nothing: chook never asks for administrator rights |
| `tar.gz` archive, `cargo install`, a build of your own | says where to download it | nothing |

`chook update --check` only says what is out and what `chook update` would do.

**At the next start.** When the daily look finds a new version, chook downloads it in the background and checks it. The next time you start chook in a terminal (or open the desktop app), it installs it first, says so in one line, and then runs the new version with what you asked for. This happens:

- never in the middle of a session: only when chook starts, before anything else;
- never while another chook of yours runs: another terminal session, `chook serve`, the desktop app or a helper. chook then leaves the update for a later start;
- never for scripts, pipes, CI or helpers, nor for `chook --version` and `chook --help`;
- not with `apply = false` under `[updates]` (the download in the background is then skipped too; `chook update` still works), nor with `CHOOK_NO_UPDATE_CHECK=1`.

```toml
[updates]
check = true   # the daily look
apply = true   # download in the background, install at the next start
```

**What "another chook runs" means.** Every chook process (sessions, `chook serve`, the supervisor and through it the helpers, and the desktop app) holds a shared lock on `running.lock` in chook's data folder for as long as it runs. An update is installed only by a process that gets that lock exclusively, which the system grants only when no other process holds it. The system lets go of a process's lock when the process ends, however it ends, so a crash leaves nothing behind. The lock is in your own data folder: on a computer shared by several people, each person's chook sees only their own chook processes. That is enough because chook only updates installations that belong to the person using them (a per-user MSI, a zip in your folder, your AppImage); installations for all users are left to the administrator.

**How each installation is updated:**

- **AppImage.** The new AppImage is written next to the old one (as `.chook.AppImage.new`, in the same folder) and renamed over it in one step; a chook that is still running from the old file is not disturbed. The old file is kept (`.<name>.previous`) until the new one has started once; if it does not start, the old one is put back.
- **Windows installer, just for you.** chook renames its own running `chook.exe` and `chook-gui.exe` aside (Windows allows renaming a running program, not deleting it) and runs the new MSI silently into the same folder: `msiexec /i … /qn INSTALLDIR=<the folder>`. Your `PATH` entry and Start menu entries stay. If the installer fails, the old programs are renamed back. The renamed files are deleted at a later start, once nothing runs them.
- **Windows zip.** The new `chook.exe` (and `chook-gui.exe` from the desktop app's zip) are unpacked with Windows' own `tar.exe`, the old ones renamed aside and the new ones put in their place; if the new chook does not start, the old programs are put back.
- **Debian package.** Only apt installs packages (it needs administrator rights). With the apt repository set up (see the [install guide](install.md#debian-and-ubuntu)), apt updates chook with everything else; without it, `chook update` downloads and checks the package and prints the line to install it.

If installing a version fails, chook says why, goes on with the old version, and does not try that version again at every start; `chook update` tries again.

**What is checked.** Every release has a `SHA256SUMS` file signed with chook's release key: `SHA256SUMS.minisig`, a [minisign](https://jedisct1.github.io/minisign/) (Ed25519) signature. The public key is built into chook; the secret key exists only as a secret of the release workflow on GitHub. Before chook installs anything it checks, in this order:

1. the signature of `SHA256SUMS` with the built-in key;
2. that the signature is for exactly this version (its trusted comment is `chook <version>`), so the signed files of an older release cannot be passed off as a newer one;
3. that the version is newer than the running one (chook never goes back to an older version);
4. that the file it needs (by its name, which contains the architecture) is in the signed list, and its SHA-256 matches;
5. for programs (the AppImage, the programs in the zip), that they are for this computer's CPU.

A download that fails any of this is thrown away. The downloaded files are kept in `updates/<version>/` in chook's data folder until they are installed, and checked again from scratch right before that, so a file changed there in the meantime is refused too.

A chook built without the release key (a build of your own) cannot check updates, and `chook update` says so instead of installing anything.

**What the download sends.** The files come from `github.com/KRuskowski/chook/releases/download/…` (GitHub redirects to its file servers), with `User-Agent: chook` and nothing else about you, like the daily look.

**Mirrors and tests.** `CHOOK_UPDATE_FEED=<url>` makes chook ask `<url>/latest.json` (GitHub's format) and download from `<url>/v<version>/` instead of GitHub, for a company mirror or a test server. The files must be signed with chook's release key all the same.

### How it is tested

- `crates/chook-core/src/updates/` (unit tests): signatures (a signature made by the minisign program itself, tampered, unsigned, foreign key, another version's signature), file names and checksums, the CPU of program files, the download and the check of kept downloads, the AppImage replacement and its rollback, the lock, which installation chook is.
- `crates/chook/tests/update.rs`: `chook update` end to end as an AppImage would run it, against a local server with a throwaway key that only debug builds accept (`CHOOK_UPDATE_TEST_KEY`): installs a signed release; refuses a tampered, a foreign, an unsigned and a wrong-CPU one; never goes back to an older version; waits while another chook runs; throws away a download changed in the data folder; leaves a download alone with `apply = false`.
- `scripts/test-appimage.sh` (release workflow): the AppImages in containers of several distributions; `scripts/test-apt-repo.sh`: the apt repository with a throwaway key, installing from it and refusing a changed package list and a foreign key.
- By hand, before the first release with the updater: a real AppImage started twice on a terminal (download, then the update at the start, running the new file in the same terminal); on Windows 11, the per-user MSI updated while another session ran (left alone, then installed at the next start on a terminal, `PATH` and Start menu kept, old files deleted later), and the zip, including the rollback of a release whose `chook.exe` does not run.
- Not tested: an installation for all users on Windows (it is only told about new versions, which a unit test covers), and the release and publish workflows themselves, which run only on GitHub.

## Setting up the keys (for the maintainer)

Nothing of this has been done yet; no key exists. The tests make throwaway keys at test time. Releases need the first two keys: a tag build without the release key fails, it never publishes unsigned files.

### 1. The release signing key (minisign)

1. On a trusted computer with [minisign](https://jedisct1.github.io/minisign/) installed, create the key pair with a strong password:

   ```sh
   minisign -G -p chook-release.pub -s chook-release.key
   ```

2. Put the public key into the repository, where the build picks it up and compiles it into chook (`crates/chook-core/build.rs`), and commit it:

   ```sh
   cp chook-release.pub packaging/chook-release.pub
   git add packaging/chook-release.pub && git commit -m "The release signing key"
   ```

   Anyone can check a download with it by hand: `minisign -Vm SHA256SUMS -p packaging/chook-release.pub`.

3. Store the secret key and its password as GitHub Actions secrets (the commands read them from the file and from the terminal, so they appear in no shell history):

   ```sh
   gh secret set CHOOK_SIGNING_KEY --repo KRuskowski/chook < chook-release.key
   gh secret set CHOOK_SIGNING_PASSWORD --repo KRuskowski/chook
   ```

   The release workflow passes the password to minisign on its standard input. Should that ever not work, create the key with `minisign -G -W` (without a password), leave `CHOOK_SIGNING_PASSWORD` unset, and let the GitHub secret protect the key.

4. Keep a backup of `chook-release.key` and its password offline (a password manager, an encrypted USB stick), then delete the file from the computer. A lost key means a new key, and chooks built with the old public key can then no longer update by themselves: their users install the next version by hand once.

### 2. The apt repository key (OpenPGP)

1. Create a signing key with GnuPG (here valid for 5 years; extend it with `gpg --quick-set-expire` before it runs out), in a throwaway GnuPG home:

   ```sh
   export GNUPGHOME="$(mktemp -d)"
   gpg --quick-gen-key "chook apt repository <REPLACE-WITH-AN-ADDRESS>" ed25519 sign 5y
   gpg --armor --export-secret-keys > chook-apt.key
   gpg --armor --export > chook-apt.pub
   ```

2. Store it as secrets:

   ```sh
   gh secret set CHOOK_APT_KEY --repo KRuskowski/chook < chook-apt.key
   gh secret set CHOOK_APT_KEY_PASSWORD --repo KRuskowski/chook
   ```

3. Back up `chook-apt.key` offline like the release key, then delete it and the temporary GnuPG home. The public key is published with the repository (`chook.gpg`), users download it once.

4. Switch GitHub Pages on for the repository with GitHub Actions as the source (Settings → Pages → Build and deployment → Source: GitHub Actions). The apt repository is then at `https://kruskowski.github.io/chook/apt`, updated by `.github/workflows/publish.yml` each time a release is published.

### 3. winget (optional)

The publish workflow writes the winget manifests for every release and keeps them as the `winget` artefact of the run. To submit them to `microsoft/winget-pkgs` automatically, create a classic personal access token with the `public_repo` scope (fine-grained tokens cannot open pull requests in other people's repositories), on the account that should open the pull requests, and store it:

```sh
gh secret set WINGET_TOKEN --repo KRuskowski/chook
```

Without the token the step only says so. The first submission of a new package is reviewed by the winget maintainers by hand; the token is used for later versions as well.

### Secrets at a glance

| Secret | What | Used by |
|---|---|---|
| `CHOOK_SIGNING_KEY` | minisign secret key (the file's contents) | release.yml, signs `SHA256SUMS` |
| `CHOOK_SIGNING_PASSWORD` | its password (unset for a key without one) | release.yml |
| `CHOOK_APT_KEY` | OpenPGP secret key, ASCII-armoured | publish.yml, signs the apt repository |
| `CHOOK_APT_KEY_PASSWORD` | its passphrase (unset for a key without one) | publish.yml |
| `WINGET_TOKEN` | classic token with `public_repo` (optional) | publish.yml, submits to winget-pkgs |

And one file in the repository: `packaging/chook-release.pub`.

## Why not Velopack (the evaluation, November 2026)

Before building the updater, [Velopack](https://velopack.io) (an installer and update framework with a Rust crate) was evaluated with a real prototype (branch `chook-updates-velopack-proto`, not merged). The result led to chook's own updater above.

### Velopack in brief

Velopack is an installer and update framework (MIT licence, successor of Squirrel). The `vpk` tool (a .NET program) packs a folder into a release: on Windows a `Setup.exe` installer, a portable zip and a "full" package (`.nupkg`, a zip) plus "delta" packages that contain only the changes from the previous version; on Linux an AppImage. A feed file (`releases.<channel>.json`) lists the packages with their size and SHA256. The app links the `velopack` Rust crate, calls `VelopackApp::build().run()` at the very start of `main` (it handles the install and uninstall hooks), and uses `UpdateManager` to check a feed (a folder, an HTTP server, or GitHub Releases), download, and hand over to a separate updater program (`Update.exe`, `UpdateNix`) that swaps the files and can restart the app.

### The prototype

Branch `chook-updates-velopack-proto` (not for merging): chook with the `velopack` crate 1.2.161, `vp.rs` with the hooks, `chook __vp check <feed>` (check and download) and apply-at-start; packages built with `vpk` 1.2.161 installed as a local .NET tool, everything on a Linux machine.

| Test | Result |
|---|---|
| `velopack` crate with Rust 1.91 | builds (it declares Rust 1.75); x86_64 and aarch64 musl and x86_64-pc-windows-gnu with cargo-zigbuild, no changes needed |
| Size of chook | x86_64 Linux (static) 18.31 → 19.75 MB (+1.44 MB, +7.9 %); aarch64 Linux 15.41 → 16.59 MB (+1.19 MB); Windows 15.53 → 17.03 MB (+1.50 MB) |
| New crates in Cargo.lock | 29 (ureq, ureq-proto, webpki-roots, zip, zopfli, xml, sha1, sha2, uuid, windows 0.62, …) |
| `vpk pack` for Linux (AppImage) on Linux | works, about 2 s |
| `vpk [win] pack` for Windows on Linux | works: `Setup.exe` (25.9 MB with chook and the desktop app), portable zip, full and delta packages |
| `vpk` MSI | only on Windows (it runs WiX, a Windows program); not available on the Linux release machine |
| Linux: AppImage 0.0.1, local HTTP feed with 0.0.2, `chook __vp check`, then start chook | the update was put in place at the start, in the same terminal, and the new version ran with the same arguments |
| Linux: Landlock and helpers inside the AppImage | `Landlock fully enforced (ABI 7)`, network limited as usual, helpers available |
| Linux: AppImage start time | +58 ms per start (FUSE mount), 175 ms without FUSE (`APPIMAGE_EXTRACT_AND_RUN=1`); the bare binary starts in under 1 ms |
| Linux: AppImage without FUSE (stock Debian container) | does not start (`Cannot mount AppImage, please check your FUSE setup`); runs with `APPIMAGE_EXTRACT_AND_RUN=1` |
| Linux: aarch64 AppImage | builds (Velopack ships the arm64 AppImage runtime); runs (tested under qemu, extract mode) |
| Windows 11: `Setup.exe --silent --installto <test folder>` | installed per user in 2.4 s, uninstall entry in Settings → Apps, one Start menu entry; our install hook added the folder to the user `PATH` and a second Start menu entry for the desktop app |
| Windows: check against a folder feed, delta download | 0.0.1 → 0.0.2 with the 20 KB delta package |
| Windows: apply while another chook session runs | **Update.exe killed the other session** (its engine and supervisor), see below |
| Windows: Velopack's own restart after the update | the new chook started in another, invisible console, in the install folder instead of the user's folder; the terminal that started it got nothing |
| Windows: uninstall | removed the files, the uninstall entry and both Start menu entries; our uninstall hook removed the `PATH` entry; registry and `PATH` checked identical to before |

### What Velopack does well

- Installing on Windows without administrator rights, with an uninstall entry, in seconds.
- Delta packages: for an unchanged program a delta is 15–20 KB. For a real code change it saved little: from main to the prototype (a change of +1.4 MB of code), the Linux delta was 8.7 MB against 13.5 MB for the full package, because the AppImage is compressed as a whole. chook's whole download is about 9 MB, so deltas would rarely matter.
- GitHub Releases as the feed, with `vpk upload github` in the release workflow.
- Windows packages can be built on Linux.
- The Linux update itself is simple and safe: the new AppImage replaces the old file by a rename, which does not disturb a chook that is running from it.

### Where Velopack does not fit chook

1. **It kills running sessions on Windows.** Before swapping the program folder, `Update.exe` stops every process that runs from it ("we try _REALLY HARD_ to stop the package", in its source). On the Windows 11 test machine it killed a running chook session and its supervisor (`[WARN] Killing process: …\current\chook.exe`). That would hit other terminal sessions, helpers, the desktop app's engines and their AppContainer clean-up. "Never while helpers run" cannot be had without a launcher of our own that keeps the folder free of running programs.
2. **It is made for window programs, not for a terminal program.** The update is applied after the app exits, and Velopack's restart starts the new version from `Update.exe`, a window program: the new chook gets a new console, in the install folder (chook would open the install folder as its project), and the terminal the user typed in gets nothing back. Its launcher (`chook.exe` "stub") starts the app through `Update.exe` and returns at once, so it cannot be on the `PATH` either. On Linux this can be worked around (the prototype does: wait for `UpdateNix`, then run the new AppImage in the same terminal), on Windows only with a console launcher of our own.
3. **It does not check signatures.** Velopack checks the SHA1/SHA256 that the feed lists, and the feed comes from the same place as the packages. On Windows it can Authenticode-sign files when packing, but `Update.exe` does not check a signature before applying. A signature check of our own would have to come before Velopack's download and again before every apply, because:
4. **It trusts whatever is in its packages folder.** At startup it applies the newest `*-full.nupkg` it finds there, without checking it against anything. On Linux that folder is `/var/tmp/velopack/<app>/packages`, the same for every user and every architecture. In the prototype the arm64 AppImage, started after the x86_64 one had downloaded an update, applied the x86_64 package and replaced itself with an x86_64 program. On a computer with several users the folder belongs to whoever created it first, and the others cannot update. Its log goes to `/tmp/velopack_<app>.log`, with the same problem. All of this can be changed with options, but it shows the defaults were not made for this.
5. **It covers neither the `.deb` nor our MSI.** The `.deb` needs apt either way. Velopack's MSI option builds an MSI that wraps its own installer, only on a Windows machine, and an installation made with it is not an upgrade of the chook MSI that exists today (its fixed `UpgradeCode`): a user who switches would have two chooks, two `PATH` entries and two Start menu entries until removing one by hand. Our MSI also does things Velopack's installer does not: the per-machine install (`ALLUSERS=1`) for deployment tools, the `PATH` entry, the terminal Start menu entry that opens in the user's profile folder, the second entry for the desktop app. With Velopack we would write all of that as install hooks (the prototype did it with PowerShell).
6. **Weight.** A second HTTP client and TLS setup (ureq with its own bundled root certificates instead of the system's, which matters behind company proxies that inspect TLS), 29 more crates, +1.4 MB, and a .NET tool in the release workflow.
7. **Privacy.** With an HTTP feed it sends the installed version and a random identifier that stays the same for the installation (`stagingId`, for staged roll-outs). With GitHub as the feed it does not, but then every check is a call to GitHub's API that lists the last 10 releases.

### The AppImage, with or without Velopack

The question was whether an AppImage works for chook as a terminal program.

- **FUSE.** An AppImage mounts itself with FUSE. Desktop installations have it (`fuse3` and `/dev/fuse`), minimal servers and containers often do not: there it fails to start until `fuse3` is installed or `APPIMAGE_EXTRACT_AND_RUN=1` is set (which unpacks it to `/tmp` at every start, 175 ms). For servers and containers, the `.deb` or the static archive is the better choice.
- **Start time.** 58 ms more per start. Noticeable for `chook "question"` in a loop, not for a chat.
- **The sandbox.** Works unchanged: Landlock fully enforced, the supervisor and helpers start from the mounted program (they run while the first chook keeps the mount alive, and the first chook always outlives them).
- **The command name.** An AppImage is one file; installing it means saving it as `~/.local/bin/chook` and making it executable. The update replaces that file. There is no menu entry and no man page or shell completion unless chook adds them itself (for example `chook --install-desktop-entry`), or the user has a tool like AppImageLauncher or Gear Lever.
- **aarch64.** Works the same; it needs its own channel (`linux-arm64`), otherwise the two architectures overwrite each other's feed on GitHub.
- **The desktop app.** chook-gui is not static: it needs glibc 2.31 or newer and loads the system's Wayland, X11, Vulkan or OpenGL libraries at run time. Inside an AppImage that stays the same (the AppImage brings files, it does not replace the system's libraries), so one AppImage can carry both programs: chook (runs anywhere) and chook-gui (runs where the tarball runs today, x86_64 only). It has a single entry point, so it would start chook-gui when called as `chook-gui` (a link to the same file) or with an option, and the app's menu entry would have to be written by chook. Two separate AppImages are simpler but update separately.

None of this needs Velopack: an AppImage is a small static runtime (from the AppImage project, MIT) followed by a squashfs image, which `mksquashfs` builds in a second. Replacing it with a newer one is a rename.

### The MSI while chook runs

Tried on the same Windows 11 machine with today's MSI (per user, in a test folder):

| Test | Result |
|---|---|
| Silent upgrade 0.0.1 → 0.0.2 while a chook session runs from the install folder | fails after about 60 s (`msiexec` exit 1601; the log says `chook.exe is being held in use`); 0.0.1 stays installed and the session keeps running. The same with the Restart Manager switched off |
| The running `chook.exe` renamed to `chook.exe.old` first, then the same silent upgrade | succeeds in 2 s, the session keeps running untouched, `chook --version` runs the new file, `PATH` and both Start menu entries stay; `chook.exe.old` could be deleted once the session ended |
| Uninstall afterwards | removes everything, including the `PATH` entry, the Start menu entries and `HKCU\Software\chook` |
| zip: delete a running `chook.exe` / rename it | delete refused, rename works; the new file then runs next to the old one |

So the per-user MSI can be updated without stopping anything, as long as chook first moves its own program files aside, which Windows allows for running programs.

### Comparison

| | Velopack | Our own updater |
|---|---|---|
| Linux AppImage | works; packages folder and log shared in `/var/tmp`, `/tmp` | rename, as Velopack does |
| Linux `.deb` | not covered | apt repository (needs its own key) or `sudo apt install ./…` |
| Windows | its own installer, alongside our MSI; kills running sessions when applying; restart opens a new console | the existing MSI, silently, after moving the running files aside (tested: running sessions keep going); zip by rename; winget |
| Per machine | its MSI, built only on Windows | the existing MSI (`ALLUSERS=1`) through the deployment tool or winget |
| Signature check | none (hashes from the feed only); ours would wrap it | built in, before anything is kept |
| Delta downloads | yes, saving little for chook (8.7 of 13.5 MB) | no (about 9 MB per update) |
| Release workflow | `vpk` (.NET 8) in addition, AppImage and Setup.exe from it | sign `SHA256SUMS` in a step; AppImage with `mksquashfs` and the AppImage runtime |
| Binary size | +1.4 MB, 29 crates | a few KB, one crate |
| Risk | behaviour inside a large framework made for window programs (kills, restarts, shared folders) that we would have to work around | our own code for file replacement, the part where care is needed |

### The decision

Do not build on Velopack. Write the small updater of our own, keep the MSI, add the AppImage built without Velopack, and an apt repository for the `.deb`; one AppImage with both programs; winget manifests per release; per-machine installs are left to the administrator; minisign over `SHA256SUMS`.

Velopack would give us an installer we already have (the MSI does more) and delta downloads that hardly save anything for a 9 MB program, and in return it would kill running chook sessions on Windows, restart chook into the wrong console and folder, apply unsigned packages it finds in a shared folder, and still need our own signature check, launcher and hooks around it. Its strengths serve window programs with large installs; chook is a terminal program with a single file per platform.

The signature check is needed in both cases and is the most important part; the rest is a few hundred lines of careful file handling, which we can test on every system we release for.
