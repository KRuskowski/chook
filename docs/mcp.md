# MCP servers

chook is a client of the [Model Context Protocol](https://modelcontextprotocol.io) (MCP): you can plug in tool servers (a GitHub server, an issue tracker, a database, a documentation search, your own) and the model gets their tools next to the file tools. This page says how to set servers up, what chook lets them do, how calls are decided, and what the sandbox does and does not cover for them.

## Setting up a server

Servers go into your config file (`~/.config/chook/config.toml`, see `chook --init-config`), one section each:

```toml
# A program chook starts and talks to on its stdin and stdout.
[mcp.servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_TOOLSETS = "repos,issues" }

# A server on the network (Streamable HTTP).
[mcp.servers.docs]
url = "https://mcp.example.com/mcp"
bearer_env = "DOCS_TOKEN"          # Authorization: Bearer $DOCS_TOKEN
# key_cmd = "pass show docs-token" # or a command that prints the token
# headers = { "X-Team" = "platform" }
```

| Key | For | Meaning |
|-----|-----|---------|
| `command`, `args` | stdio | The program and its arguments. The program is looked up on the `PATH`. |
| `env` | stdio | Environment variables for it. |
| `cwd` | stdio | Its working folder (default: the project folder). |
| `project` | stdio | `"none"` (default), `"read"` or `"write"`: what it may do with the project folder, or with every folder of a [project of several](projects.md) (`"write"` only where chook may change it; see [The sandbox](#the-sandbox)). |
| `read`, `write` | stdio | More folders it may read, or read and change (absolute or `~/...`). |
| `sandbox` | stdio | `false` runs it without its fence (default `true`). |
| `url` | http | The server's MCP endpoint. |
| `headers` | http | HTTP headers sent with every request. |
| `bearer_env`, `key_cmd` | http | Where the token for `Authorization: Bearer` comes from; `key_cmd` runs again when the server answers 401. |
| `timeout` | both | Seconds a call may take (default 120, at most 3600). |
| `enabled` | both | `false` keeps it in the file but does not start it. |
| `trust_annotations` | both | Believe the server's read-only marks (default `true`; see [Permissions](#permissions)). |

`${VAR}` and `${VAR:-default}` in `command`, `args`, `env`, `cwd`, `url` and `headers` are replaced by your environment variables when the server starts. Keys belong there, not in the file: the GitHub server above reads its token from `GITHUB_PERSONAL_ACCESS_TOKEN`, so add that name to its `env` with `${GITHUB_TOKEN}` (or wherever you keep it) as the value. A server gets no other variable of yours (see [The sandbox](#the-sandbox)).

The `[mcp]` table itself takes a few settings for all servers:

```toml
[mcp]
enabled = true          # false: no MCP servers at all
project_servers = true  # false: ignore the projects' .mcp.json
timeout = 120           # the default of every server's timeout
startup_timeout = 30    # seconds the first question waits for servers still starting
max_output = 102400     # bytes of a result's text the model gets (1 KiB to 4 MiB)
```

Changes take effect at the next start of chook.

## A project's servers: `.mcp.json`

chook also reads `.mcp.json` at the top of the project folder, in the format Claude Code uses, so a project that already has one works as it is:

```json
{
  "mcpServers": {
    "db": {"command": "uvx", "args": ["mcp-server-sqlite", "--db-path", "data/app.db"]},
    "tracker": {"type": "http", "url": "https://tracker.example.com/mcp",
                "headers": {"Authorization": "Bearer ${TRACKER_TOKEN}"}}
  }
}
```

`type` is `"stdio"` (the default with a `command`) or `"http"`; the old HTTP+SSE transport (`"sse"`) is not supported and is reported as such. A server of your own config with the same name wins over the project's.

**A project's server runs only after you approve it.** It is a program from the repository (or a service the repository names), and a project must not be able to start programs on your computer just by being opened. So at the start chook says which servers wait:

```
the project's .mcp.json has 1 MCP server that does not run until you approve it: db (/mcp)
```

`/mcp` in the chat (or the app menu of the desktop app) shows exactly what approving one means: the command line, the folder, the environment variables it would get from yours (`${TRACKER_TOKEN}` above means the project's server gets your `TRACKER_TOKEN`). The approval is kept in chook's data folder, for this project and for exactly this definition: when `.mcp.json` changes the server's command, arguments, environment or address, chook asks again. Nothing in the project can approve anything; the model has no tool for it.

Further limits for a project's servers:

- they may read the project folder (`project = "read"`) but not change it, and get no `read` or `write` folders;
- their read-only marks are not believed: every call of their tools asks in `auto-edit` (add an `allow` rule for the ones you trust);
- a project's `.chook/config.toml` can switch MCP off for the project (`[mcp] enabled = false`) but cannot add servers or turn MCP on.

## In the chat

- **`/mcp`** lists the servers: their state (ready with how many tools, starting, waiting for approval, off, failed with why), whether they come from your config or the project. Enter on one shows what you can do: approve it, switch it off or on for this project (kept for later sessions), start it again, look at its tools and prompts.
- **Prompts**: servers can offer prompts, ready-made messages with arguments. `/mcp:SERVER:PROMPT ARGUMENTS` asks the server for the prompt and sends it as your message, e.g. `/mcp:github:review_pr 1234` or with names, `/mcp:github:review_pr number=1234 focus=tests`. `/mcp` lists them with their arguments.
- **Tool lines** show the server, the tool and the arguments, then the result's first line:

```
 ● github · get_issue {owner: "octo", repo: "hello", issue_number: 42}
   ⎿ #42: Login fails after the update (+18 lines)
```

- When a call needs your yes, the question shows the arguments in full; `s` allows that tool for the session, `p` adds `allow = ["mcp:github:get_issue"]` to your config.
- **Ctrl+C** during a call (in the desktop app Esc or the Stop button) stops it: chook tells the server to cancel (`notifications/cancelled`, or closes the HTTP request) and ends the answer.

The first question of a session waits for servers that are still starting (at most `startup_timeout`), with a line saying so, so that the model sees their tools.

## What the model gets

- **Tools** named `mcp__<server>__<tool>` (as in Claude Code), with the server's description and its input schema. Names are cut to 64 characters and made of letters, digits, `_` and `-`, which both kinds of provider accept.
- **Input schemas** are rewritten into the part of JSON Schema that both the OpenAI chat completions API (and the gateways and Gemini endpoints behind it) and the Claude API accept: references are inlined, alternatives at the top merged into one object, `oneOf` becomes `anyOf`, `const` a one-value `enum`, a list of types its main type, arrays get `items`, and keywords outside that subset go (a format, a default or an example is kept in the description for the model). The server still checks the arguments itself.
- **Results**: text as text; images as images, the same way `read_file` hands over a picture (scaled down, without metadata); resource links and embedded resources as lines (text resources with their text); audio is left out with a note. At most `max_output` bytes of text; a longer result is cut at a line, with a note asking the model for less.
- **Resources**: when a server offers resources, the model gets `mcp_list_resources` and `mcp_read_resource` (by server and URI). They are decided as `mcp:<server>:read_resource`.
- **The servers' own instructions** (from their `server/discover` or `initialize` answer) go into the system prompt, at most 2000 characters each.

Subscriptions, sampling, elicitation and roots are not offered: chook declares no client capabilities, and a server that asks for input during a call gets an error and the model is told so.

## Permissions

MCP calls have their own permission class, `mcp` ([permissions.md](permissions.md)). Its rules name the server and the tool:

```toml
[permissions]
allow = ["mcp:github:get_*", "mcp:docs"]   # mcp:docs is every tool of docs
ask   = ["mcp:github:create_*"]
deny  = ["mcp:github:delete_*", "mcp:db:write_query"]
```

Without a rule, the mode decides:

| Mode | A tool the server marks read-only | Any other tool |
|------|-----------------------------------|----------------|
| `chat` | not offered | not offered |
| `plan` | asks | not offered |
| `ask` | asks | asks |
| `auto-edit` | runs without asking | asks |
| `yolo` | runs without asking | runs without asking |

"Marks read-only" means `annotations.readOnlyHint: true` from a server whose marks chook believes: your own servers unless you set `trust_annotations = false`, never a project's. Reading resources counts as read-only. A denied tool is not offered to the model at all, and refused if it calls it anyway. A project's `.chook/config.toml` can add `ask` and `deny` rules for `mcp`, never `allow`.

Every call is written to the audit log (`audit.log` in chook's data folder) like every file call: the tool, `<server>:<tool>` as the path, the outcome, the decision with the rule and where it came from, and your answer if you were asked.

## The sandbox

The locked chook can neither start programs nor connect to ports other than its provider's. So when the lock goes on, chook first starts a host process for the MCP servers, `chook __mcp-host`, as it starts the supervisor. The host is not locked; it accepts only "start", "send a message to", "cancel" and "stop" for the servers that were defined when chook started, never a program or an address from the session. It runs the stdio servers and makes the HTTP requests, so HTTP servers work on any port without loosening the session's own network rule. The approval of a project's server is kept and checked by chook itself; the host takes its word for it, as it can only start servers that were in the configuration at the start anyway. Without the lock (`--no-lockdown`, macOS) the same host runs inside chook.

Every stdio server gets:

- **a small environment**: `PATH`, `HOME`, the locale, the temporary folder, proxies and certificate settings, the toolchains' own variables, plus its `env`. Not chook's whole environment: your provider keys and other secrets are not passed on unless its `env` names them.
- **a process group of its own**, so Ctrl+C in the terminal is for chook; it is stopped (stdin closed, then killed after two seconds) when chook ends, and on Linux when the host ends.
- **on Linux, a Landlock fence of its own** (Linux 5.13 and later), applied between starting and running the program. Inside it the server can:
  - read and run the system (`/usr`, `/bin`, `/lib`, `/etc`, `/opt`, `/nix`, ...);
  - read and run its own program: the install folder of its command (the folder above `bin`, else the command's folder), a script's interpreter (`#!/usr/bin/env node`), the folders on its `PATH`, and the files and folders its arguments name;
  - read and run the usual toolchains in your home folder (`~/.cargo`, `~/.rustup`, `~/.nvm`, `~/.volta`, `~/.pyenv`, `~/.deno`, `~/.local/bin`, `~/.local/lib`, `~/go`, ...);
  - read and change the package managers' caches (`~/.npm`, `~/.bun`, `~/.cache/uv`, `~/.cache/pip`, `~/.local/share/uv`, ...), since `npx` and `uvx` fetch the server there, and a temporary folder of its own (its `TMPDIR`, in chook's own temporary folder, removed when it ends), but not the shared `/tmp`, where other programs keep their files;
  - read its own `/proc/self` and the few `/proc` and `/sys` files that tell the CPU count and memory; use `/dev/null`, `/dev/urandom` and the like;
  - reach the project folder only with `project = "read"` or `"write"`, and the folders of `read` and `write`.

  Nothing else: not the rest of your home folder (`~/.ssh`, `~/.gnupg`, cloud credentials, browser profiles), not chook's config, keys and data, not other processes' `/proc` entries (their environment can hold keys). A folder is never granted when it is or holds the home folder, chook's own files, or a folder of keys (`.ssh`, `.gnupg`, `.aws`, `.kube`, `.docker`, ...), whatever names it. `/mcp` shows the fence of each server; `mcp.log` lists what was refused.

What the fence does **not** cover:

- **The network.** Servers are allowed the network, since most need it. What a server sends where is up to the server.
- **Unix sockets.** Landlock can restrict them only from ABI 9 (Linux 7.1). A server is not told where your SSH or GPG agent listens, but it could find the socket.
- **What you hand it.** A token in its `env` is the server's to use.
- **A server with `sandbox = false`**, and HTTP servers, which run elsewhere.
- **Windows and macOS.** There the servers run unconfined (with the small environment and their own process group), and `/mcp` says `not confined (MCP servers are sandboxed on Linux only)`. An AppContainer for every server would need access entries on the folders of every runtime (Node, Python, their caches), which chook does not change. On Windows the host is started by the chook outside the AppContainer and handed to the sandboxed one, so servers work there; HTTP servers on this computer (`localhost`) can be reached, because the host is outside the AppContainer.

If a server needs more, give it exactly that: `read = ["~/.config/gh"]`, `project = "read"`, or as a last resort `sandbox = false`.

## Protocol versions

chook speaks the current MCP revision, 2026-07-28 (every request carries its version, client info and capabilities in `_meta`; `server/discover` tells what a server speaks), and the earlier revisions with an `initialize` handshake (2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05). It finds out which as the specification describes: over stdio a `server/discover` probe, and `initialize` when the answer is not a modern one (or after ten seconds without one, which some older servers need); over HTTP a modern request first, and `initialize` with a session when the server answers 400 without a modern error. The era found is kept for that definition, so a server is probed once. The old HTTP+SSE transport of 2024-11-05 is not supported.

Over Streamable HTTP chook sends the headers the current revision asks for (`MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name`, and `Mcp-Param-*` for parameters a tool marks with `x-mcp-header`; a tool whose marks break the rules is left out, as the specification requires), keeps a legacy server's `Mcp-Session-Id` and ends the session when chook ends. Change notifications (`notifications/tools/list_changed`) of a legacy server make chook list the tools again; modern change subscriptions (`subscriptions/listen`) are not used: the lists are read when a server starts, and `/mcp` restarts one.

## When things go wrong

- **A server that does not start** (a program not found, a crash at once, an error in its handshake) is marked failed, with the reason and the last line it wrote to stderr; chook says so once.
- **A server that crashes later** is started again by itself, up to three times in ten minutes, with a growing pause; calls that were running get an error saying so. After that it stays failed until `/mcp` starts it again.
- **A call that takes longer than `timeout`** is cancelled and the model is told.
- **The log**: `mcp/mcp.log` in chook's data folder has every start with its command, the fence, every line the servers write to stderr, their log messages, exits, refused folders and failed HTTP requests (it is rotated at 2 MB).
- Helper agents get no MCP servers of their own.

## For clients of `chook serve`

`mcp/list`, `mcp/approve`, `mcp/enable`, `mcp/restart` and `mcp/prompt`, and the `mcp_server` event, are described in [protocol.md](protocol.md#mcp-servers). A client must only call `mcp/approve` on the user's word, after showing the server's `approval` text.
