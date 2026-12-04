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
| `yolo` | Everything without asking: also merging helpers' work, running a command again with more network, and going on past the round limit (up to five times it). Deny rules, your own `ask` rules, the cost limit per question and the sandbox still apply. What still asks is in [What asks in which mode](#what-asks-in-which-mode). |

Choose the mode:

- with **Shift+Tab** in the chat's input box, which steps through `auto-edit`, `ask`, `plan`, `chat`, `yolo` and back to `auto-edit`. The status line under the box always shows the current mode;
- with `/mode NAME` in the chat, or `/mode` for a list; `/mode NAME --default` also makes it the mode new sessions start in (it writes `mode` under `[permissions]` in your config file; in the desktop app, "Use … for new sessions too" in the mode list does the same);
- with `--mode NAME` on the command line. `--read-only` is the same as `--mode plan` and `--yes` the same as `--mode yolo`;
- with `mode = "..."` under `[permissions]` in the config file.

A mode chosen in a session holds for that session, also when chook starts it again (after a folder was added or removed, say); new sessions start in the mode of the config file. The status line shows `· this session` when the two differ. A project's `.chook/config.toml` still only makes the starting mode stricter; what you choose in a session is yours.

`chat` mode keeps the sandbox: switching to it only stops sending the tools, and switching back works at any time. A chat started with `--chat` (or with `agent = false` in the config) is different: it never set up the sandbox, so it stays a plain chat; restart chook without `--chat` for the file tools.

### What each mode does by default

| Class | `chat` | `plan` | `ask` | `auto-edit` | `yolo` |
|-------|--------|--------|-------|-------------|--------|
| `read` | deny | allow | allow | allow | allow |
| `write` | deny | deny | ask | allow | allow |
| `edit` | deny | deny | ask | allow | allow |
| `delete` | deny | deny | ask | ask | allow |
| `spawn` | deny | deny | ask | ask | allow |
| `merge` | deny | deny | ask | ask | allow |
| `helpers:drop` | deny | deny | allow | allow | allow |
| `helpers:discard` | deny | deny | ask | ask | allow (a copy is kept) |
| `run` | deny | deny | ask | ask | allow |
| `exec` | allow | allow | allow | allow | allow |
| `memory:read` | deny | allow | allow | allow | allow |
| `memory:write` | deny | deny | allow | allow | allow |
| `mcp` (a tool marked read-only) | deny | ask | ask | allow | allow |
| `mcp` (any other tool) | deny | deny | ask | ask | allow |
| `web` (a site no rule names) | deny | ask | ask | ask | allow |
| `web:search` | deny | allow | allow | allow | allow |

For files in an extra folder of `[sandbox]` (outside the project), `ask` mode also asks before reads, and `auto-edit` asks before changes. An MCP tool counts as read-only when its server marks it so (`readOnlyHint`) and chook believes the server's marks: your own servers, never those of a project's `.mcp.json` ([mcp.md](mcp.md#permissions)); in `plan` and `chat` the other MCP tools are not even offered. Deleting a helper's workspace that holds nothing unmerged (`helpers:drop`: its work was merged, or it changed nothing) loses nothing, so it goes without asking; deleting one whose changes were never merged (`helpers:discard`) asks in `ask` and `auto-edit`. In `yolo` it goes ahead, and so does it wherever `allow = ["helpers:discard"]` (or `s` at the question) lets it: whenever chook deletes unmerged work without asking you, it first keeps a copy of it for 14 days in the `discarded` folder of chook's data folder (a git bundle of the helper's commits, its uncommitted changes included, its memory notes, and a `README.txt` that says how to get them back), and says so in a notice. `ask = ["helpers:discard"]` asks also in `yolo`; `deny = ["helpers"]` keeps the model from deleting any workspace, and also switches off chook's own deletion of workspaces that hold nothing unmerged (after a merge, at the end of each answer and at the start; an `ask` rule for `helpers:drop` switches that off too, rather than asking each time) ([subagents.md](subagents.md#cleaning-up)). Saving to the memory changes no file, so `ask` mode does not ask for it; `ask = ["memory:write"]` does. Deleting asks in `auto-edit` mode inside the project too, since it is the one change that removes something; `allow = ["delete"]` (or `delete:build/**`) lets it go ahead without asking, and `/undo` brings a deleted file back either way ([agent.md](agent.md#undoing-changes-checkpoints)).

A call that touches several paths is decided for each of them, and the strictest answer counts: `move_file` from `src/a.rs` to `lib/a.rs` needs `edit` on `src/a.rs` and `write` on `lib/a.rs`, plus `delete` on `lib/a.rs` when it replaces a file there; moving a folder is decided for every file in it too, so `deny = ["edit:src/secret/**"]` also keeps `src` from being moved. One question covers the whole call, and `s` or `p` at it adds a rule for each path that asked (`allow edit:src/a.rs, allow write:lib/a.rs`). A rule written for `write` or `edit` before this version does not cover `delete`: a deny for changes to a folder (`deny = ["edit:vendor/**", "write:vendor/**"]`) wants `"delete:vendor/**"` next to it.

## Classes

| Class | Covers | A glob matches |
|-------|--------|----------------|
| `read` | `read_file`, `list_files`, `search` | the path |
| `write` | `write_file`, `create_dir`, and the new path of `move_file` | the path |
| `edit` | `edit_file`, `multi_edit`, and the old path of `move_file` | the path |
| `delete` | `delete_file`, and a file that `move_file` replaces (`overwrite: true`) | the path |
| `spawn` | `spawn_agent`, starting a [helper agent](subagents.md), and `message_agent`, giving one more work | the helper's name, or `<helper>@<repository>` |
| `merge` | `request_merge`, merging a helper's work | the helper's name, or `<helper>@<repository>` |
| `helpers` | `drop_agent` and `cleanup_agents`, deleting [helpers' workspaces](subagents.md#cleaning-up), and the deletion of a merged helper's workspace after the merge | `drop` (nothing unmerged is lost) or `discard` (changes that were never merged would be lost) |
| `run` | `run_command`, the model's [commands](commands.md) (`command_output` and `stop_command` need no permission) | the command line, normalized; `*` matches anything, spaces and `/` included. A line of several commands runs without asking only when each of them is allowed ([details](commands.md#permissions)) |
| `exec` | programs chook starts for you: your editor for Ctrl+G, your shell in a helper's workspace (`/workspaces`) | the program, `editor` or `shell` |
| `memory` | the [memory](memory.md) tools: `recall`, `memory_get` (`memory:read`) and `remember`, `link_memories`, `forget_memory`, `supersede_memory` (`memory:write`) | `read` or `write` |
| `mcp` | the tools of [MCP servers](mcp.md) (`mcp__<server>__<tool>`), and `mcp_read_resource` and `mcp_list_resources` (as `<server>:read_resource`) | `<server>:<tool>`; a glob without `:` names servers (`mcp:github` is every tool of `github`) |
| `web` | `web_fetch` (by the host it fetches from, also after a redirect) and `web_search` ([web.md](web.md)) | the host (`docs.rs`; `*.github.com` also covers `github.com`), or `search` for searching |

## Rules

Rules go into three lists under `[permissions]`:

```toml
[permissions]
mode = "auto-edit"
allow = ["edit:src/**", "spawn:docs-*", "run:cargo test*", "run:git diff*"]
ask = ["write", "edit:Cargo.toml"]
deny = ["read:secrets", "edit:Cargo.lock", "read:~/notes/private/**", "run:git push*"]
```

A rule is `"<class>"` for the whole class, or `"<class>:<glob>"` for part of it. In a project of several repositories, `spawn` and `merge` rules can name a repository: `ask = ["merge:*@api"]` asks before any helper's changes go into `api`, and a deny for one repository refuses the whole start or merge ([workspaces.md](workspaces.md#permissions)). `run` rules match command lines: `allow = ["run:cargo test*"]` lets the tests run without asking, `deny = ["run:git push*"]` refuses pushing; within one place (your config file, say), `run` and `run:*` only count for commands no other rule there names. `helpers` rules are `helpers`, `helpers:drop` or `helpers:discard`: `ask = ["helpers:drop"]` asks before any workspace is deleted, `deny = ["helpers:discard"]` keeps unmerged work out of the model's reach. `memory` rules are `memory`, `memory:read` or `memory:write`: `deny = ["memory:write"]` lets the model read the memory but not change it, `deny = ["memory"]` takes the memory away from it altogether. `mcp` rules are `mcp`, `mcp:<server>` or `mcp:<server>:<tool>`, with globs in both parts: `allow = ["mcp:github:get_*"]`, `deny = ["mcp:*:delete_*"]`. `web` rules name sites: `allow = ["web:docs.rs", "web:*.github.com"]`, `deny = ["web:*.internal"]`; `web:*` is every site but not searching, `web:search` is searching, `web` both. `net`, reserved for this before, is the same class.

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
error: config file /home/me/.config/chook/config.toml, line 5, in [permissions]: allow entry `wirte:x`: `wirte` is not a permission class; did you mean `write`? use one of read, write, edit, delete, spawn, merge, helpers, run, exec, memory, mcp, web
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
- `[mcp] enabled = false`, which starts no MCP servers in the project ([mcp.md](mcp.md));
- `[run] enabled = false`, a stricter `[run] network`, a shorter `timeout` or `max_timeout`, fewer `background` commands, a smaller `output_limit` ([commands.md](commands.md#settings)); its `network` and `protect_git = true` also hold against changes for the running session (the desktop app's sandbox popover, `sandbox/set`), see [commands.md](commands.md#for-the-running-session);
- `[web] enabled = false`, `search = "off"` and `allow_private = false` ([web.md](web.md#permissions));
- `[custom_commands] enabled = false`, `claude = false` or `skills = false`: no custom commands and skills at all, none of Claude Code's, or no skills ([custom-commands.md](custom-commands.md#settings)).

A project's MCP servers come from its `.mcp.json`, not from this file, and run only after you approve them ([mcp.md](mcp.md#a-projects-servers-mcpjson)). The file's `[[hooks]]` are read too, and likewise run only after you approved each one's exact definition ([hooks.md](hooks.md#a-projects-hooks)). A project's own command files can only put words in a message ([custom-commands.md](custom-commands.md#where-they-come-from-and-which-one-wins)).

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
| `s` | Yes, and to this kind of call on this file for the rest of the session (for helpers and merges: to all of them; for a command: to exactly this command line). Adds a session rule such as `allow edit:src/parse.rs`. Not offered for a command that runs without the sandbox (see below). |
| `p` | Yes, and always: shows the exact rule, for example `allow = ["edit:~/src/app/src/parse.rs"]`, and adds it to your config file after you confirm. Comments and layout of the file are kept. The rule names the file by its full path, because your config applies to every project. For a command it names the program and its subcommand (`allow = ["run:cargo test*"]`), or the whole line when it runs several commands. Not offered for a command that runs without the sandbox. |
| `n` | No. The model is told that you declined. `n: use the other file` gives a reason right away. |
| `d` | No, and asks for a reason, which the model gets to see. |
| `q` | No, and stop the whole answer. Ctrl+C does the same. |

**Commands without the sandbox.** Where commands run without the sandbox (see [commands.md](commands.md#macos-and-without-the-sandbox)), chook asks before every command, in every mode and whatever your rules say, because nothing would hold such a command in. A rule could never let one through there, so the question does not offer `s` or `p`: it says `runs without the sandbox: chook asks for every such command` and takes `y` (run it this once), `n`, `d` and `q`:

```
 ● run `cargo test`
   ⎿ Run in . · runs without the sandbox: chook asks for every such command
     cargo test
   y yes, run it this once · n no · d no, and tell the model why · q stop this answer
   run? [y/n/d/q]
```

There is deliberately no "yes for the rest of the session" either: an allowed command line such as `cargo test` or `./build.sh` runs whatever the project's files say, and the model can change those files, so allowing it once more would be allowing anything, with your rights. The desktop app shows only the Yes, No and Deny buttons then.

The question is asked on the terminal itself (`/dev/tty`, `CONIN$` on Windows), so it works with piped input too. Without a terminal (a script, cron, CI), a call that needs a yes is refused and the model is told to have you rerun chook in a mode that allows it.

## What asks in which mode

Besides the classes above, chook asks a few questions of its own. This is every question there is, and when it comes. "asks" means you get the question; "–" means it never comes up there (the mode does not let it happen).

| Question | `chat` | `plan` | `ask` | `auto-edit` | `yolo` |
|----------|--------|--------|-------|-------------|--------|
| A change, a deletion, a command, a helper, a web site, an MCP tool (the classes above) | – | – | asks (reads are free) | as the [table above](#what-each-mode-does-by-default) says | no |
| Merging a helper's work, the model's `request_merge` | – | – | asks | asks | no: the summary shows as a notice |
| Merging a helper's work you started (`/merge`, the desktop app's Merge button, `/workspaces`) | asks | asks | asks | asks | no: the summary shows as a notice |
| Keeping a merged helper's memory notes | asks | asks | asks | asks | no: kept for the project, named in a notice |
| Deleting a helper's work that was never merged (`drop_agent`) | – | – | asks | asks | no: a copy is kept for 14 days |
| Running a command again with more network after it failed for want of it | – | – | asks | asks | no: once more with HTTPS, then once more with every port if that was not enough, never beyond what the project's `.chook/config.toml` allows; a notice says so |
| A helper's question whether to run a command again with more network | – | – | asks | asks | no, as above |
| "Keep going?" at `[agent] max_rounds` rounds of tool calls | – | asks | asks | asks | no until five times `max_rounds` (1000 rounds by default), then asks |
| "Keep going?" when the model goes in circles after chook told it | – | asks | asks | asks | no: chook stops it and it sums up; send a message to go on |
| "Keep going?" at `[agent] max_turn_cost` | – | asks | asks | asks | asks |
| A question of the model or a helper (`ask_orchestrator` with `escalate`, the [team's](subagents.md) questions) | – | asks | asks | asks | asks: they are real questions, not approvals |
| A command, where commands run without the sandbox (macOS, `--no-lockdown`, Linux without Landlock, Windows with the provider on this computer) | – | – | asks | asks | asks: every command, whatever the rules say; the only yes is `y`, for this one run |

`yolo` never decides past your own rules: an `ask` rule (`ask = ["merge"]`, `ask = ["helpers:discard"]`, `ask = ["memory:write"]` for the notes) asks there too, and a `deny` rule refuses. A merge you started yourself is never refused by a deny rule, which is about the model: it asks instead. `p` at the network question is the only answer that writes to your config file; `yolo` never changes it.

Scripts and clients that cannot ask (`--output json`, `chook -q` without a terminal) get no question in any mode: what would ask is refused, and at a limit the model sums up.

Some confirmations are about what **you** do, not the model, and come in every mode: deleting a conversation, a document or a workspace yourself (`/drop`, `/prune`), putting files back with `/rewind` when they changed since, overwriting an instruction file that was changed elsewhere, attaching a file from outside the project, sending images to a model that cannot see them, and approving a project's own hooks and MCP servers, which run programs from the project ([hooks.md](hooks.md#a-projects-hooks), [mcp.md](mcp.md#a-projects-servers-mcpjson)). `/init` always shows the file it would write first.

The status line at the start says this in short for `yolo`, for example `yolo (no questions for changes, commands, helpers, merges and network retries; asks after 1000 rounds and for your ask rules)`. Where commands run without the sandbox it says so: `yolo (no questions for changes, helpers, merges and network retries; asks for every command, since commands run without the sandbox here, after 1000 rounds and for your ask rules)`, and switching to `yolo` or `auto-edit` says that commands still ask there (`mode yolo: everything without asking but commands, which run without the sandbox here, so each one asks`).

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

In the desktop app, a click on `sandboxed` in the status line shows all of this for the running session in plain words (the lock and how strong it is, the folders, chook's own network and the commands' sandbox, with what does not hold on this system) and changes the commands' network and the protection of `.git` ([commands.md](commands.md#for-the-running-session)).

### Path checks (every system)

Every path the model sends is resolved first: relative paths are joined to the project folder, `..` is resolved, symbolic links are followed, and the result must lie inside the project folder or one of the extra folders. Files that look like secrets (`.env`, private keys, credential files) are refused unless you start chook with `--allow-secrets`, and nothing inside `.git` is changed. chook's own files are always out of reach, even when they lie inside the folder (for example when you start chook in your home folder): the config file, the stored keys and chook's data folder with the audit log and the memory.

### Folders of a project

A project of several folders ([projects.md](projects.md)) is checked the same way, folder by folder: a path's first part names the folder, `..` cannot climb above the folders, a link from one folder into another counts as the folder it leads into, and a read-only folder refuses every change. Landlock and the AppContainer grant each folder read-write or read-only, as the project says. The folders come from your own config folder (a saved project) or the command line, never from a project's own config; each folder's `.chook/config.toml` can only tighten, and its path rules apply to that folder. Folders added while chook runs (`/add-dir`) start the session again, since the kernel lock cannot be widened.

### Extra folders

`extra_read` and `extra_write` take absolute paths or paths starting with `~/`. They must exist. `/`, your whole home folder, and folders holding chook's config file or stored keys are refused. The model sees these folders under their full path and is told about them. Extra folders can only come from your own config file, never from a project's.

### Landlock (Linux)

On Linux 5.13 and later, chook asks the kernel to lock the whole process in when it starts. After that, chook itself can only read and write inside the project folder, chook's data folder and the extra folders, read the system files that HTTPS and name lookups need, and start no programs at all (the model's commands run in a sandbox of their own that chook starts before the lock, see [commands.md](commands.md#the-sandbox)). Even a bug in chook or a swapped symbolic link cannot reach anything else. The header at the start of the chat says how much of it holds (`/status` explains each row):

```
     sandbox   Landlock fully enforced (ABI 7)
     network   TCP only to ports 443, 53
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

Because of this, `/login` to a provider on a different port cannot reach it in a locked session; set `network = "any"` or log in from a new chook. `network = "any"` leaves the network alone. Web pages and searches ([web.md](web.md)) go through the supervisor in a locked session, so they work with `network = "provider"`.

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
| `web_fetch` | one web address the model may fetch, after the session decided about the site ([web.md](web.md)) | `http` or `https`, no user name; refused when the host resolves to this computer or a private network (unless your `[web] allow_private`, read before the lock), fetched from exactly the checked address, no redirect followed, at most 8 MB and 30 seconds |
| `web_search` | a query for the search service of your `[web]` settings | only that service, its address and key from your config, read before the lock |
| `read_file` | a file you attached from outside the project (`@~/Downloads/x.png`, `/attach`, `-a`), after you said yes | an absolute path to a plain file of at most 32 MB that is an image, a PDF or text; never one that looks like it holds secrets (`.env`, keys, the folders of SSH, GnuPG and cloud tools) nor chook's own config, keys and data |

It also runs git and the [helper agents](subagents.md), in a git repository. The supervisor never runs a shell or a command made from the model's text, accepts nothing but these fixed requests, and finds your config file and key store itself; the locked chook cannot point it anywhere else.

MCP servers have a host of their own, `chook __mcp-host`, started before the lock like the supervisor and given the server definitions then. It starts, stops and talks to those servers only, by name; it takes no program or address from the session ([mcp.md](mcp.md#the-sandbox)).

The supervisor starts whenever the file tools and the Landlock lock (on Windows, the AppContainer) are on, and in a git repository for the helpers. Without the lock chook does these things itself.

## Hooks, custom commands and scripts

- **Hooks** ([hooks.md](hooks.md)) can refuse a call (`PreToolUse`) or a question, never allow one: a hook's `allow` leaves the call to the mode and the rules above, deny rules hold, and a hook runs in the commands' sandbox. They need no permission of their own, since they are yours; a project's run only once approved.
- **Custom commands** ([custom-commands.md](custom-commands.md)) can limit an answer's tools with `allowed-tools`; that only narrows what the mode and rules allow. `use_skill`, which loads a skill's text, needs no permission.
- **Scripts** (`--output json`, [scripting.md](scripting.md)): nobody can be asked, so a call that needs a yes is refused and chook exits with code 3; `--yes`, `--mode` and `--allow` decide beforehand what may run.

## The audit log

Every tool call is appended to `audit.log` in chook's data folder, one JSON line each. Besides the tool, the paths and the outcome, each line records the decision, the rule that made it and where that rule came from, and your answer if you were asked:

```json
{"time":"2026-11-27T14:39:01.635Z","tool":"read_file","paths":["private/plan.txt"],"outcome":"denied","bytes":0,"detail":"Not allowed: ...","decision":"deny","rule":"deny read:private","source":"user /home/me/.config/chook/config.toml:2"}
{"time":"2026-11-27T14:40:12.101Z","tool":"edit_file","paths":["src/parse.rs"],"outcome":"approved","bytes":2210,"decision":"ask","source":"mode ask (command line)","answer":"s"}
{"time":"2026-11-29T10:02:11.402Z","tool":"run_command","paths":[],"outcome":"approved","bytes":512,"decision":"allow","rule":"allow run:cargo test*","source":"user /home/me/.config/chook/config.toml:4","command":"cargo test -p parser","cwd":".","id":3,"exit":0,"ended":"exit 0","duration_ms":4210}
{"time":"2026-11-29T10:02:44.318Z","tool":"mcp__github__create_issue","paths":["github:create_issue"],"outcome":"approved","bytes":0,"decision":"ask","source":"mode auto-edit (built-in default)","answer":"y"}
{"time":"2026-11-29T21:05:44.210Z","tool":"web_fetch","paths":["https://docs.rs/serde"],"outcome":"approved","bytes":9480,"decision":"ask","source":"mode auto-edit (built-in default)","answer":"s","url":"https://docs.rs/serde","final_url":"https://docs.rs/serde/latest/serde/","status":200,"received":120344}
{"time":"2026-11-30T10:12:44.020Z","tool":"hook:PreToolUse","paths":["deps.lock"],"outcome":"denied","bytes":0,"detail":"lock files are generated","decision":"denied","rule":"hook no-lock-files","source":"user /home/me/.config/chook/config.toml:8","command":"echo 'lock files are generated' >&2; exit 2","cwd":".","id":4,"exit":2,"ended":"exit 2","duration_ms":21}
```

Hooks are logged with the tool `hook:<event>`: what they were about, their command line, how they ended and what they decided ([hooks.md](hooks.md#the-audit-log)). A call a hook refused has a line of its own too, `denied` with the hook's reason.
