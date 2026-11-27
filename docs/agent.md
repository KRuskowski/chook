# Agent mode

In agent mode the model can look at the files in one folder and change them. You stay in control: every change is shown to you as a diff and only happens after you approve it.

```sh
cd ~/src/my-project
chook -a "the test in tests/parse.rs fails, find out why and fix it"
chook -a                      # interactive chat with the file tools
chook --root ~/notes "summarise what I wrote about the move"
chook --read-only "explain how the config is loaded"
```

## What the model can do

The model gets five tools, all working inside the folder (the *root*):

| Tool | What it does |
|------|--------------|
| `list_files` | List files and folders, optionally recursive or filtered by a glob. Honors `.gitignore`; skips `.git`, `target`, `node_modules`. |
| `read_file` | Read a text file (up to 256 KiB per call, or a range of lines). Binary files are refused. |
| `search` | Search file contents with a regular expression. |
| `write_file` | Create a file or replace its whole content. Needs your approval. |
| `edit_file` | Replace one exact piece of text in a file. Needs your approval. |

In a git repository the model can also start [helper agents](subagents.md) that work in parallel, each in its own copy of the project; their changes reach your project only through a merge you approve.

There is **no tool that runs commands**, by design. The model cannot start programs, run tests or use the network through chook. It reads, proposes changes and explains; you run what needs running.

Reads go through right away. Each call shows up as a line that is animated while it runs and then says how it ended: the bullet turns green when the call worked, red when it was refused or failed, and grey when it was not carried out, with a short result underneath:

```
 ● read src/main.rs (lines 1-120)
   ⎿ lines 1-120 of 300
 ● search /fn parse/ in src
   ⎿ 3 matching lines in 2 files
 ● read /etc/passwd
   ⎿ Access denied: `/etc/passwd` is outside the project folder.
```

When chook's error output is not a terminal (redirected to a file, say), the same calls are logged as plain one-liners instead: `✓ read src/main.rs (lines 1-120)`, `✗ read /etc/passwd: Access denied: …`, `– src/lib.rs: not applied, declined`.

## Approving changes

Every change is shown under its call as a summary and a coloured diff, followed by a question:

```
 ● edit_file src/parse.rs
   ⎿ Edit src/parse.rs (+1 -1)
     --- a/src/parse.rs
     +++ b/src/parse.rs
     @@ -40,7 +40,7 @@
     -    let end = start + len - 1;
     +    let end = start + len;
   apply? [y]es / [n]o / [a]ll for this session / [q]uit: y
   ⎿ Edited `src/parse.rs` (+1 -1 lines).
```

In the chat, the question appears above the input box, which stays at the bottom of the window (inactive) while the change waits for your answer; the status line under it says `agent · asks before edits`, or `agent · auto-approve` after `--yes` or an `a`.

- `y` applies the change.
- `n` declines it. chook then asks for an optional reason, which the model gets to see ("use the existing helper instead"). You can also give it right away: `n: wrong file`.
- `a` applies this change and every further change in this session without asking.
- `q` declines and stops the whole answer. The model is not asked again; the conversation so far is kept.
- Ctrl+C at the prompt works like `q`.

The question is asked on the terminal itself (`/dev/tty`, `CONIN$` on Windows), not on standard input, so it also works when you pipe text into chook (`git diff | chook -a "apply this review"`).

`--yes` (`-y`) applies all changes without asking; they are still printed. Without `--yes` and without a terminal to ask on (a script, a cron job, CI), changes are declined and the model is told: "user approval unavailable; rerun with --yes".

A conversation is limited to 30 rounds of tool calls per question. After that chook stops and says so; reply "continue" to let the model go on. Ctrl+C stops the loop at any point; everything up to then stays in the conversation and is saved, so `chook -c` continues it.

## The four layers of protection

### 1. Path confinement

Every path the model sends is resolved before anything is opened: relative paths are joined to the root, `..` is resolved, symbolic links are followed, and the result must lie inside the root. A link inside the folder that points outside is refused. Paths outside the folder, absolute or relative, are refused with a message the model can understand.

Files that look like secrets are not shown to the model: `.env` files (but not `.env.example` and similar templates), private keys (`.pem`, `.key`, `id_rsa`, ...), credential files (`.netrc`, `.npmrc`, `.git-credentials`, ...) and folders like `.ssh`, `.aws` or `.kube`. `--allow-secrets` lifts this, for when you really want the model to read them.

These checks run on every platform.

### 2. Approval with a diff

Nothing is written before you have seen the exact change and said yes (see above). Changes are written atomically: a file is either fully old or fully new, never half-written. An `edit_file` must match exactly one place in the file; if the file changed in the meantime, a later edit is re-applied to the new content only when it still matches exactly, and a `write_file` is refused rather than overwriting someone else's change.

`--read-only` does not even offer the write tools to the model.

### 3. Landlock on Linux

On Linux 5.13 and later, chook asks the kernel to lock the whole process in when agent mode starts. After that, chook itself, not just the tools, can only:

- read and write inside the root and chook's own data folder (conversations, history, audit log);
- read the system files needed to make HTTPS connections and resolve names (certificates, `/etc/resolv.conf`, `/etc/hosts`, shared libraries, time zones);
- use `/dev/null`, `/dev/tty` and the random devices.

Anything else (your home folder, other projects, `/etc/passwd`) is refused by the kernel, even if there were a bug in the path checks or another program swapped a folder for a link at the wrong moment. Nothing can be executed after the lock is on.

The startup line says how much of it is in force:

```
agent mode · root /home/me/src/app · read-write · Landlock fully enforced (ABI 7)
```

"partially enforced" means an older kernel supports only some of the restrictions; "not enforced" says why (Landlock not built in or not enabled at boot).

What Landlock does **not** cover:

- **Network.** chook needs to reach the model provider, so network access is not restricted.
- **Unix sockets.** Name resolution through systemd-resolved and the Wayland clipboard need them; the file tools cannot open sockets anyway.
- **What was set up before.** The config file and the API key are read, and a `key_cmd` is run, before the lock goes on. Afterwards `key_cmd` could not run.

Because of the lock, a few things behave differently in agent mode:

- `/save` can only write inside the root (or chook's data folder). Saving elsewhere gives a clear error instead.
- The external editor (Ctrl+G) cannot start, since starting programs is not allowed. chook says so and keeps your input.
- Agent mode can only be switched on when chook starts (`chook -a`). `/agent off` and `/agent on` in a running chat only stop and resume offering the tools to the model; the lock stays.

`--no-lockdown` skips the lock, for debugging. The path checks and approvals still apply.

### 4. Audit log

Every tool call is appended to `audit.log` in chook's data folder (`~/.local/share/chook/audit.log` on Linux, `~/Library/Application Support/chook/audit.log` on macOS, `%APPDATA%\chook\audit.log` on Windows), one JSON line each: time, tool, paths, outcome (`approved`, `denied`, `error`), bytes, and the error or your reason for declining.

```json
{"time":"2026-11-27T14:39:01.635Z","tool":"read_file","paths":["/etc/passwd"],"outcome":"error","bytes":0,"detail":"Access denied: `/etc/passwd` is outside the project folder. Use paths relative to the project folder."}
```

## Windows and macOS

Landlock exists only on Linux. On Windows and macOS, agent mode relies on the path checks, the approval prompt and the audit log; the startup line says "Landlock not enforced (Landlock exists only on Linux)".

## In the interactive chat

- `/agent` shows the status line again.
- `/agent off` stops offering the tools to the model (for a plain question in between); `/agent on` resumes. Earlier tool calls are then sent to the model as plain text, so the conversation stays readable for it.
- `/retry` drops the last answer *and the tool calls that led to it* and asks again. Files that were already changed stay changed.
- A conversation from agent mode can be continued without agent mode (`chook -c`); the tool calls are passed along as text.
- `/agents`, `/merge NAME` and `/drop NAME` list, merge and delete [helper agents](subagents.md).
- Ctrl+G opens what you are typing in your text editor (`$VISUAL`, else `$EDITOR`, else `vi`; `notepad` on Windows). Save and close it, check the text, then press Enter to send. This needs `--no-lockdown` in agent mode on Linux, see above.

## Options

| Option | Meaning |
|--------|---------|
| `-a`, `--agent` | Agent mode in the current folder. |
| `--root DIR` | Agent mode in `DIR` (implies `-a`). |
| `--read-only` | Only the read tools (implies `-a`). |
| `-y`, `--yes` | Apply changes without asking. |
| `--allow-secrets` | Let the model read files that look like secrets. |
| `--no-lockdown` | Skip the Landlock lock (path checks still apply). |
| `--workspaces` | List the workspaces of helper agents and exit (see [subagents.md](subagents.md)). |

`--yes`, `--allow-secrets` and `--no-lockdown` only make sense in agent mode and are refused without it.

## Models

Agent mode needs a model that supports tool calls ("function calling") through the OpenAI API. Larger models follow the instructions most reliably. Small models sometimes describe a change instead of making it, or send an `edit_file` whose text does not match; they get an explanation back and usually correct themselves.

Some gateways drop a streamed tool call now and then, so an answer arrives completely empty. When that happens in agent mode, chook asks the same question once more without streaming.
