# Using chook

The command line, the chat, working with files, helpers, memory, settings and troubleshooting. The [README](../README.md) has the short version.

## Quick start

Run `chook --login`, pick your provider and paste its API key (it is checked, then kept in your system's keyring or a private file). Or set the API key of a provider you have, then ask:

```sh
export OPENAI_API_KEY=sk-...        # or MISTRAL_API_KEY, GEMINI_API_KEY, ...
chook "explain the difference between TCP and UDP in three sentences"
```

On Windows, store the key permanently for your user and open a new terminal:

```bat
setx MISTRAL_API_KEY "sk-..."
```

or set it for the current PowerShell session only: `$env:MISTRAL_API_KEY = "sk-..."`.

chook picks the first provider whose key it finds. To choose explicitly, or to see what is configured:

```sh
chook --providers                 # providers, default models, which keys exist
chook -p mistral "bonjour"        # use a specific provider
chook -m gpt-4.1 "hi"             # use a specific model
chook -l                          # list the provider's models
```

A provider without a default model still works in a chat, `chook serve` and the desktop app: chook chooses a chat model from the provider's list and says which. To steer that choice, list the models you want first in the config file (`*` is a wildcard); the full order is in [providers.md](providers.md#the-model-chook-chooses):

```toml
[models]
prefer = ["gemini", "claude-sonnet*"]
```

More examples:

```sh
git diff | chook "write a commit message for this"
chook -s "Answer in one sentence." "why is the sky blue?"
chook --raw "a bash one-liner to count lines in all .rs files" > answer.md
```

Run `chook --help` (or `man chook`) for every option.

## Other servers and gateways

Anything that speaks the OpenAI chat completions API works. For a quick test, point chook at the base URL (the part before `/chat/completions`) and put the key in `CHOOK_API_KEY`:

```sh
export CHOOK_API_KEY=...
chook --url https://llm.example.com/v1 -m some-model "hello"
```

For regular use, add the server to the config file. Run `chook --init-config` to write a commented starting point, then edit it:

```toml
default = "work"

[providers.work]
url = "https://llm.example.com/v1"
key_env = "WORK_LLM_KEY"          # or key_file = "~/.config/chook/work-key"
model = "some-model"              # or key_cmd = "pass show work-llm"

[providers.local]
url = "http://localhost:8080/v1"
auth = "none"
```

A section named after a built-in preset (for example `[providers.openai]`) changes only the fields you write. See [docs/providers.md](providers.md) for each provider's details and more examples.

## Interactive chat

Run `chook` without a question to start a chat, or add `-i` to keep chatting after a one-shot answer.

```
 › what is a chook?

 ● Australian slang for a chicken.

 ╭──────────────────────────────────────────────────────────╮
 │ > Ask anything · /help for commands                      │
 ╰──────────────────────────────────────────────────────────╯
  (•> gemini-pro · ▂▄▆ high · work · chat · session $0.00002
```

The box and the status line stay on the bottom rows of the window; the conversation scrolls above them and into your terminal's scrollback as usual. You type into the box; Enter sends, and Alt+Enter (or Shift+Enter, where the terminal tells them apart) starts a new line. Your message is repeated above the answer after a blank line, with a `›` in the accent colour and a light tint behind its rows so it stands out from the answers, and answers start with a `●`; everything keeps a column of space on both sides. The chat starts with a short header: chook's version, the provider, the model and the folder, and a few rows with the mode, the sandbox, the network and the helpers (`/status` explains each of them). The line under the box shows the model, its effort level as a small meter (`▂ low` to `▂▄▆█ max`, for models that have one), the provider, the mode (`chat`, `plan`, `ask`, `auto-edit` or `yolo`; Shift+Tab switches it), helper agents at work, what the key and this session have spent (the session's helpers included), how full the model's context window is (`ctx 62%`; chook compacts the conversation by itself at 80 %, see [docs/context.md](context.md)), and the tokens and time of the last answer when there is room. While the model works, the spending, the meter and the tokens of the turn so far (`this turn 36M in (34M cached) → 15k out`: every round of tool calls sends the conversation again, so the tokens in add up, mostly from the provider's cache) move on after each of its requests, so a long piece of work with many steps shows what it costs as it goes; the provider reports the numbers when a request is done, so they move in steps, not while text streams in. Each part has its own colour: the mode from calm blue for `chat` and `plan` over khaki and lime to coral for `yolo`, and the budget from green over khaki to coral as it gets used up. With `NO_COLOR` set it is plain text. (Want the old line after every answer back? Set `footer = "always"` in the settings file.) Inside the chat:

| Command | What it does |
|---|---|
| `/model` | pick another model from a list: type to filter, ↑↓ choose the model, ←→ its effort level, Enter applies both |
| `/model <name> [effort]` | switch to that model directly, e.g. `/model gemini-pro high` |
| `/theme` | pick another colour theme; it applies from the next answer on |
| `/clear` | start a fresh conversation |
| `/resume` | switch to an earlier conversation from a list (the current one stays saved) |
| `/rename <name>` | give this conversation a name for the `/resume` list |
| `/retry` | ask for a new answer to the last question |
| `/compact [focus]` | make a long conversation smaller now: old tool outputs become a line, the model summarizes the older part (see [docs/context.md](context.md)) |
| `/context` | what fills the model's context window, part by part |
| `/save` | save the conversation |
| `/copy` | copy the last answer to the clipboard |
| `/mode` | how much the model may do without asking (Shift+Tab steps through the modes) |
| `/permissions` | what the model may do: classes, rules and their sources; change a class for this session |
| `/helpers` | this session's helper agents: state, what they do, tokens, cost, time |
| `/watch <name>` | watch a helper live and talk to it; `/main` goes back |
| `/help [name]` | the commands by group; `/help model` explains one command, `/help keys` (or `modes`, `helpers`, `memory`, `commands`, `limits`, `steering`) a topic, `/help all` lists every command; any other words look it up in chook's documentation (see [Help about chook](#help-about-chook)) |
| `/usage` (also `/cost`) | what the key has spent and its limit |
| `/version` (also `/about`) | chook's version and commit, the protocol, how chook was installed, whether a newer release is known, and the config file and data folder (see [Which version you have](#which-version-you-have)) |

The model you pick with `/model` (and its effort level) is remembered: the next chat, `chook "question"` and the desktop app start with it, until you pick another one, pass `-m` or `-p`, or change the default provider or that provider's model in the settings. The details are in [providers.md](providers.md#the-provider-and-model-you-chose-last).

Type `/` and a list of the commands opens under the box: typing filters it, Up and Down (or Ctrl+P and Ctrl+N) choose, Tab completes, Enter runs, Esc closes; after a command's name it lists the values of its argument (models, modes, themes, conversations, helpers). See [tui.md](tui.md#the-list-of-commands). A mistyped command is never sent to the model; to send a message that starts with `/`, write `//` or a space first.

Press **Ctrl+G** to write the message in your own editor (`$VISUAL` or `$EDITOR`); the text comes back into the box for you to send. Up and Down bring back earlier messages, Ctrl+R searches them, Tab completes commands and model names, Ctrl+C empties the box, Ctrl+L clears the screen, and Ctrl+D leaves.

When the model starts [helper agents](subagents.md), a panel under the status line lists them, one row each: a coloured dot for its state, its short name, what it does right now, its tokens and cost, and how long it has run. Pick one and you see its work live, in a view of its own, and what you type goes to it:

| Key | What it does |
|---|---|
| Alt+↓, Alt+↑ (or Ctrl+↓, Ctrl+↑) | select a helper in the panel; Enter watches it, `c` cancels it, `m` merges, `d` drops, `r` renames |
| Alt+1 … Alt+9 | watch helper 1 to 9 |
| Alt+0, or Esc on an empty box | back to the main agent; its conversation is just as you left it |

This also works while the main agent is busy waiting for its helpers. A helper that needs your yes (because of an `ask` rule) asks you in the chat, with its name in front. [docs/tui.md](tui.md) describes the screen, all keys and the helper views.

There is some poultry, kept calm: the chick's face is the logo in front of chook's name at the start, a small chicken in the status line blinks now and then, closes its eyes when you leave it alone, looks pleased when an answer arrives and concentrates (`(ò>`) at effort `xhigh` and `max` (it never changes while you type, and every face is the same width, so nothing next to it moves), helper agents are counted as chicks, the mascot tells a chicken fact in the status line when the chat sits idle for a while, and `/cluck` has a chicken fact. Set `fun = false` in the settings file (or `CHOOK_ANIMATIONS=off`) to keep it all quiet. `CHOOK_SEED=1` makes the silly words and facts repeat the same way every run, for demos and recordings.

When the output is not a terminal (piped into a file or another program), answers are printed exactly as before: plain text, no margins, no markers.

## Working with files

```sh
chook "the tests in tests/parse.rs fail, find out why and fix it"
chook --mode plan "explain how the config file is loaded"
chook --mode ask "tidy up the README"
chook --chat "just a question"
```

The model gets tools to list, read and search files and to write and edit them, all inside the current folder (or `--root DIR`, or the folders of a project: `-P NAME`, `--add-dir DIR`, see [projects.md](projects.md)). Paths outside it, `.git/`, files that look like secrets and chook's own settings are refused. How much it may do without asking is the *mode*, shown in the status line and switched with Shift+Tab, `/mode` or `--mode`:

| Mode | What the model may do |
|------|-----------------------|
| `chat` | nothing: a plain chat |
| `plan` | read only |
| `ask` | read; every change and every command asks you first |
| `auto-edit` | the default: changes inside the folder apply without asking (each diff is shown); commands your rules allow run; other commands and helper agents ask |
| `yolo` | everything without asking |

Rules win over the mode, for example `deny = ["edit:Cargo.lock"]` or `ask = ["write"]` under `[permissions]` in the config file. When a change needs your yes, answer `y` (yes), `s` (yes to this file for the session), `p` (yes, and add a permanent rule), `n` (no), `d` (no, with a reason for the model) or `q` (stop). A project can bring a `.chook/config.toml` with stricter rules of its own; it can never loosen yours. `chook --permissions` prints what applies in the current folder.

On Linux chook additionally asks the kernel to block all file access outside the folder (Landlock) and, on Linux 6.7 and later, every network connection except to your provider, so even a bug in chook could not escape; on Windows and macOS chook's own checks apply. Every tool call is recorded, with the rule that decided it, in `audit.log` next to the saved conversations. The model can run commands (builds, tests, git) in a sandbox of their own, with no network by default; `allow = ["run:cargo test*"]` lets the tests run without asking ([docs/commands.md](commands.md)).

Details: [docs/agent.md](agent.md) and [docs/permissions.md](permissions.md).

### Pictures, PDFs and other files

```sh
chook -a screenshot.png "why does this dialog look broken?"
chook -a report.pdf -a notes.md "summarize both"
grim - | chook "what is on my screen?"
```

In the chat, `@path` in a message, `/attach PATH` and `/screenshot` do the same. Images are scaled down and sent without their metadata; PDFs go to Claude as documents and to other models as text. What it costs and which models see images: [docs/agent.md](agent.md#images-pdfs-and-files).

## Helper agents and workspaces

```sh
chook --allow spawn "have one helper fix the README and one the help text"
```

In a git repository the model can start *helper agents*: other chook sessions that work in the background, each in a git clone of the project on a branch of its own, locked into it. When a helper is done, its changes are shown to you as one diff and merged with a real merge commit only after your yes (`merge? [y/s/p/n/d/q]`). The panel under the status line shows every helper at work; Alt+1 opens its view, where you watch it and talk to it.

A project can consist of several repositories: start chook in a folder that holds them, or name sibling repositories in a project's `.chook/config.toml`:

```toml
[workspace]
repos = ["../web"]
order = ["api"]      # merged first
```

A helper then gets a clone of each repository on the same branch; its changes are reviewed in one diff, grouped by repository, and merged into each repository in that order, after checking that none of them conflicts.

Workspaces are kept until you delete them, also after chook ends. `/workspaces` is the workspace manager: every helper workspace of the project with its state, repositories, branch, commits ahead and behind, changed lines, size and age; Enter on one shows it in full and offers watch, merge, resume (another task for the same helper, in the same workspace), rename, open (a shell in its folder, when `[sandbox] exec` lists `"shell"`), path and drop, and `prune` cleans up merged and dropped ones in one go.

Details: [docs/subagents.md](subagents.md) and [docs/workspaces.md](workspaces.md).

## Memory

```sh
echo "Answer briefly. Use metric units." > ~/.config/chook/CHOOK.md
chook "remember that this project only builds with a nightly toolchain"
chook "why does the build fail on stable?"     # a later session knows
```

chook keeps two kinds of memory. **Instruction files** are yours to write: `CHOOK.md` next to the config file applies to every session, `CHOOK.md` at the top of a project to that project (marked as coming from the repository, so it cannot override you). `/instructions` lists them and `/instructions global` or `/instructions project` edits one in your editor; the desktop app has an Instructions panel. **Remembered facts** are saved by the model with a `remember` tool when you state a preference, correct it, or a decision is made, and found again with `recall`; every session starts with a short index of them. Facts are kept per project, globally (only what applies everywhere), per helper workspace and for the current session.

`/memory` in the chat lists the facts by layer, searches them, shows one with its links, and forgets it, moves it to another layer, or changes its importance. `chook memory search|list|show|forget|promote|demote|edit|reminders|done|stats|export|import` does the same from the shell, and the desktop app has a memory view with the layers side by side, drag and drop and a graph of the links; an export is a folder of Markdown files. `plan` mode and a `deny = ["memory:write"]` rule keep the model from changing the memory, `--no-memory` starts without any of it, and anything that looks like a password, key or token is refused. Everything stays in `memory/` in chook's data folder, on your computer; facts reach your provider only as part of a conversation.

Details: [docs/memory.md](memory.md).

## Resuming conversations

Every conversation is saved after each answer. `chook -c` continues the most recent one, and `chook -c "and in German?"` asks a follow-up in it without opening the chat. A continued conversation goes on with the provider and model it was saved with (unless `-p` or `-m` says otherwise), also when that is not the provider you started with; resuming one inside a session switches to its provider too, where the session's sandbox can reach it. Conversations that chook 0.2.9 and earlier saved with the wrong provider after a switch go on with the provider that offers their model, with a note.

`chook --resume` (or `-r`) lists all saved conversations, newest first: the first question (or the name given with `/rename`), when, the model and provider, how many messages, and the folder it was in. Type to filter by title or folder, Enter resumes, Esc leaves. The conversation continues exactly like with `-c`, in the same file. `chook --resume ID` resumes one directly; the ID is the file name, as `chook --resume | cat` prints it. Inside the chat, `/resume` opens the same list.

A continued conversation shows what was said before, as it looked when it happened: your questions with the `›` mark, the answers, each tool call as its line with its result (a command with the last lines of its output; Ctrl+O shows the whole output of the last one), and where it was compacted, the summary the model got from there on. Of a long conversation the most recent part comes at once (whole questions with their answers, a few screens of them), with a line above it: `↑ 1,612 earlier messages · scroll up to see them`. In the full-screen chat, scrolling up brings the earlier parts as you get near them, Home in scroll mode brings all of it and goes to the start, and `/` searches all of it. Inline (`--inline`) and without a terminal, the line says that the earlier messages are not shown there; `/save` writes the whole conversation to a file. `chook -c "question"` prints only the new answer, as before. This works the same after `/resume`, `chook -c`, `chook --resume` and when chook starts again by itself (after adding a folder, for example).

```
 ╭─ Resume a conversation ────────────────────────────────────────────────────╮
 │ > type to filter by title or folder                                        │
 │ ❯   tidy up the landing page     2 h ago · gemini-pro · work · 2 messages… │
 │     why does the parser drop co… yesterday · gpt-oss · work · 6 messages…  │
 ╰─ ↑↓ choose · Enter resume · Esc leave ─────────────────────────────────────╯
```

## The desktop app

chook-gui shows chook in a window: the conversation as cards with formatted answers and coloured code, a card right in the conversation with the exact change before anything is written (yes, yes for the session, always, no, or no with a reason), the model, effort and mode chosen right on the status line, helper agents in tabs, saved conversations, and the memory and the helper workspaces in a panel beside the conversation. It starts chook in the project folder you choose and talks to it like any other program would (see below), so chook keeps its protection: on Linux the kernel locks it into the folder, and the app itself never touches your files.

How to get it:

- **Windows:** the installer (`.msi`) includes it; open **chook desktop** from the Start menu. Without installing, unzip `chook-gui-<version>-x86_64-windows.zip` and run `chook-gui.exe`; the zip has `chook.exe` next to it.
- **Debian and Ubuntu:** install `chook-gui_<version>-1_amd64.deb` together with chook's package (see [Debian and Ubuntu](install.md#debian-and-ubuntu)) and open **chook** from the app menu, or run `chook-gui` in a project folder.
- **Other Linux distributions:** unpack `chook-gui-<version>-x86_64-linux.tar.gz`; it has `chook` next to `chook-gui`. The app needs a Vulkan or OpenGL driver (Mesa's drivers do) and opens on Wayland and X11.

`chook-gui ~/projects/app` opens a folder directly. Without one, the app starts with its start screen: **Open folder…** (<kbd>Ctrl+O</kbd>) shows your system's folder dialog, **New project…** puts a project of several folders together, and below are your saved projects and the recent folders; a path can also be typed (<kbd>Tab</kbd> completes it). If your desktop has no folder dialog (no desktop portal on Linux, and no `zenity`), the start screen says so and the path field does the job. In a session, the app's menu (≡) has **Open folder…** (<kbd>Ctrl+Shift+O</kbd>), which opens the folder in a new tab.

**Settings** (the gear on the start screen, the app's menu, <kbd>Ctrl+,</kbd>, also before a folder is open) is where you set up a provider and change the defaults, without editing the config file:

- **Providers & keys**: your providers only (those of your config file and those that have a key), each with its address, model, where its key comes from (an environment variable, your keyring, a file, a command; never the key itself), whether it works in words ("works · 19 models", "no key", "key rejected", "unreachable", "not checked yet"), a circle to click to make it the default, and **Edit**, **Check** and **Remove**. **Add a provider** opens a chooser: your own server or gateway (any OpenAI-compatible address; a local one needs no key) or one of the services chook knows (OpenAI, Anthropic, Gemini, Mistral, DeepSeek, Groq, xAI, OpenRouter, Together, Ollama), which then asks only for its key. Where a model is to be chosen (a provider without one, and the start screen when chook could not start for want of one), the model chook recommends comes first, marked *recommended*. A key is pasted, shown only as dots, tried and kept in your system's keyring or a file only you can read, as `chook --login` does. Claude can use your sign-in with Anthropic's `ant` tool instead of a key. When no provider can answer yet, the start screen says so and leads here.
- **Model defaults**: the default model, the effort and the mode.
- **Appearance**: the app's theme, reduced motion, when the tab bar shows, the sidebar.
- **Behaviour**: helpers (orchestration, how many at once), how many rounds of tool calls a question may take before chook asks (see [agent.md](agent.md#limits-and-loops)), memory and finding notes by meaning, web lookup and where searches go, compacting long conversations, updates, searching earlier conversations.
- **Instructions & tools**: the way to the Instructions panel and the app's menu with the MCP servers and hooks.

Changes are saved at once and apply to new sessions; effort, mode and orchestration also to the session on show. The app's own settings (theme, motion, tabs, sidebar) are kept in the app's settings file; chook's settings go into chook's config file through `chook config` (below), which keeps your comments and checks every value first.

While chook starts, the app shows how long it has been starting; when that takes more than a few seconds (a busy computer), it says so and offers to keep waiting or to cancel. It never gives up by itself. If chook stops or does not start, the window stays open and shows why, with chook's last messages, **Try again** and **Open log** (each start writes chook's messages to a log file in the app's data folder; the 20 newest are kept). A tab in the background whose chook stops says so in the tab and in a notification.

The keys, screenshots and how it is built are in [gui/README.md](../gui/README.md).

### Settings from the shell: `chook config`

`chook config` changes the config file one setting at a time, keeping its comments and layout; a value that is not allowed is refused and nothing is written. The desktop app's Settings use it.

```sh
chook config show                    # the file, the providers and their keys, the settings
chook config show --json             # the same for programs (docs/protocol/config-report.json)
chook config set effort high memory.enabled false
chook config unset effort            # back to the default
chook config set default work        # the default provider
chook config set providers.work.model big-model
echo "$KEY" | chook config login work --url https://llm.example.com/v1 --default
chook config logout work
chook config use-ant                 # Claude through your `ant auth login`
```

`config login` reads the key from stdin (never from the command line), tries it like `chook --login` and keeps it only when the provider accepts it. A new server's address without a path (`http://localhost:8080`) gets `/v1` when the server lists its models only there. With `--json` it prints what happened ([login-report.json](protocol/login-report.json): the models, where the key is kept, or why it was not: `rejected`, `unreachable`, `unexpected`, `refused`) and exits 0 either way; `ok` says whether the key was kept. A provider's address loses a trailing `/` and a pasted request path (`/v1/chat/completions` → `/v1`), and a new server's `http://` address becomes `https://` when the server redirects there. `config check PROVIDER [--json]` tries the key a provider has now (from the file, a variable, a key file or command, or stored) with its list of models, the same report; `config models PROVIDER [--json]` lists the models the provider offers now (with its key, which it never prints), with what chook knows about each ([provider-models.json](protocol/provider-models.json); the desktop app's model picker shows them for every provider of your settings); `config remove PROVIDER` removes its `[providers.PROVIDER]` section, `default` when it names it (the comments above stay) and the key chook keeps for it. `config use-ant` adds only what is missing for the `ant` sign-in: a `key_cmd` that already runs `ant auth print-credentials` (from any folder, say `~/opt/anthropic-cli/ant`) stays as you wrote it, and other headers are kept. `config set` and the desktop app's Settings change only the line of the setting itself; the rest of the file stays as it is, byte for byte. The settings it changes: `default`, `effort`, `permissions.mode`, `helpers.orchestrate`, `helpers.stop_with_main`, `max_agents`, `memory.enabled`, `memory.embeddings`, `web.enabled`, `web.search`, `web.searxng_url`, `context.auto_compact`, `context.threshold`, `context.history`, `updates.check`, `updates.apply`, the commands' `run.enabled`, `run.network`, `run.network_commands` (a list: `'["git clone*", "npm install*"]'`, or one entry per line), `run.protect_git`, `run.timeout`, `run.max_timeout` and `run.background`, and a provider's `model`, `url` and `auth`.

## Hooks, custom commands and skills

Hooks are commands of yours that chook runs on events: format what the model wrote, refuse a call, add the current branch to every question ([hooks.md](hooks.md)). Custom commands are prompts kept as Markdown files that you type as `/name`, and skills are instructions the model loads when a task calls for them ([custom-commands.md](custom-commands.md)). `/hooks` and `/skills` list them.

## Driving chook from other programs

For scripts and CI, `--output json` prints one summary at the end and `--output stream-json` every event as a line; exit codes, `--max-turns` and `--max-cost` are in [scripting.md](scripting.md).

`chook serve --stdio` runs chook's engine as a JSON-RPC 2.0 server on standard input and output, one message per line: a program starts it, sends `initialize` and then messages, and gets the answer as it is written, the tool calls, approval requests to answer and the token counts as events. It takes the same options as a chat (`-m`, `--mode`, `--root`, ...), and on Linux it locks itself into the project folder before it reads anything, like chook in the terminal. [docs/protocol.md](protocol.md) describes the methods and events; `scripts/serve-client.py` is a small example client.

## Shell completions

Completion scripts ship in the release archives (`completions/`), or generate them with `chook --completions <shell>`:

| Shell | Install |
|---|---|
| bash | `chook --completions bash > ~/.local/share/bash-completion/completions/chook` |
| zsh | `chook --completions zsh > ~/.zfunc/_chook`, and in `~/.zshrc` before `compinit`: `fpath+=~/.zfunc` |
| fish | `chook --completions fish > ~/.config/fish/completions/chook.fish` |
| PowerShell | add `chook --completions powershell \| Out-String \| Invoke-Expression` to your `$PROFILE` |

## Which version you have

`chook --version` prints the version and, when chook was built from a git checkout (as the releases are), the commit it was built from: `chook 0.2.2 (abc1234)`. `chook version` (or `chook --version --verbose`) adds the details:

```
chook 0.2.2 (abc1234, 2026-11-30)
  built for    x86_64-unknown-linux-gnu
  protocol     version 1
  installed as the AppImage
  updates      up to date (last looked 2026-12-01 09:30)
               chook looks once a day
  config file  /home/me/.config/chook/config.toml
  data folder  /home/me/.local/share/chook
```

`chook version --check` asks GitHub for the newest release first (as `chook update --check` does), `chook version --json` prints the same as JSON ([version-report.json](protocol/version-report.json)). A chook built from crates.io or a source archive has no commit and says so; builders can name it with `CHOOK_BUILD_COMMIT` (and `CHOOK_BUILD_DATE`) at build time. In a chat, `/version` (or `/about`) prints the same details; the start line begins with the version, the full screen's side pane shows it in its last row, and the line chook prints when you leave the full screen starts with it. The desktop app has it in Settings › About ([gui/README.md](../gui/README.md)).

## Updating chook

`chook update` installs the newest release; `chook update --check` only says what is out. When a new version is out, chook also downloads it in the background and installs it the next time it starts in a terminal while no other chook runs. Every download is checked against chook's release signature first. The AppImage, the Windows installer (for you alone) and the Windows zip update this way; the Debian package is updated by apt. What exactly happens, what is sent and how to switch it off: [docs/updates.md](updates.md).

## Files and environment

| | Linux | macOS | Windows |
|---|---|---|---|
| Config file | `~/.config/chook/config.toml` (or `$XDG_CONFIG_HOME/chook/`) | `~/Library/Application Support/chook/config.toml` | `%APPDATA%\chook\config.toml` |
| Saved conversations | `~/.local/share/chook/` (or `$XDG_DATA_HOME/chook/`) | `~/Library/Application Support/chook/` | `%APPDATA%\chook\` |
| Memory | `memory/` in the folder of the saved conversations | same | same |
| A conversation's archive (what compactions took out, kept searchable) | `conversations/<id>.archive/` next to the conversation | same | same |
| Your instruction file | `CHOOK.md` next to the config file | same | same |

`chook --providers` prints the config path on your system. A few settings in the config file that change how chook looks:

| Setting | Meaning |
|---|---|
| `theme = "ocean"` | colour theme (see [docs/themes.md](themes.md)) |
| `footer = "oneshot"` | the line with tokens, cost and time after an answer: `"oneshot"` (default: after `chook "question"` only; the chat shows it in its status line), `"always"`, or `"never"` |
| `fun = false` | no logo, mascot, chicks or idle chicken facts |
| `effort = "high"` | how hard models that offer it think (`low`, `medium`, `high`, `xhigh`, `max`); also per provider (see [docs/effort.md](effort.md)) |
| `[updates]` `check = false` | no daily look for a newer release (see [docs/updates.md](updates.md)) |
| `[context]` `threshold = 0.8` | when chook compacts a long conversation by itself, and more (see [docs/context.md](context.md)) |
| `[updates]` `apply = false` | no download in the background and no installing at the next start; `chook update` still works |

| Variable | Meaning |
|---|---|
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `MISTRAL_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `XAI_API_KEY`, `OPENROUTER_API_KEY`, `TOGETHER_API_KEY` | keys for the built-in providers |
| `CHOOK_PROVIDER` | provider to use when `-p` is not given |
| `CHOOK_MODEL` | model to use when `-m` is not given |
| `CHOOK_URL`, `CHOOK_API_KEY` | same as `--url`, and the key that goes with it |
| `NO_COLOR` | set to anything to turn off colours and Markdown styling |
| `CHOOK_THEME` | colour theme (see [docs/themes.md](themes.md)) |
| `CHOOK_ANIMATIONS` | `off` for a still spinner without animation |
| `CHOOK_CONFIG` | use this config file instead of the default location (its folder also holds your `CHOOK.md`) |
| `CHOOK_DATA_DIR` | use this folder for saved conversations, the audit log and the memory |
| `CHOOK_SEED` | a number: the silly words and chicken facts come out the same way every run (for demos) |
| `CHOOK_TRACE` | a file path: chook writes a timing trace there, one line per event with the time and the process id: in the terminal how the input box reacts (for reporting a slow or laggy terminal); in `chook serve` (the desktop app's engine), its helper supervisor and its helpers every message they exchange (for reporting a request or a helper that never gets an answer) |
| `CHOOK_NO_UPDATE_CHECK` | `1`: chook does not look for a newer release and installs none at the start (see [docs/updates.md](updates.md)) |
| `CHOOK_NO_MODEL_DOWNLOAD` | `1`: a chat does not download the local model for meaning search by itself; `chook memory fetch-model` still does (see [docs/memory.md](memory.md)). Also the case when `CI` is set |
| `CHOOK_UPDATE_FEED` | a URL: releases come from there instead of GitHub (a mirror, a test server); they must be signed with chook's release key all the same |
| `HTTPS_PROXY`, `NO_PROXY` | proxy settings, honoured automatically |

## Help about chook

chook carries its own documentation (these pages, without the ones for developers and programs, and the help of every slash command), so it can answer questions about itself on any computer, also offline:

- **Ask the model.** In every mode, the plain chat too, the model can look things up with its `chook_help` tool and answers with the exact command, menu or file, with the real paths of your computer (the config file, the data folder, the folders of the session) instead of guessing: "how do I add a folder to the project?", "where is the config file?", "what does Landlock ABI 7 mean?". The tool only reads; it never changes a setting, so the model tells you the command or the place in the desktop app to use. It gets the provider's name, the model, the mode and the sandbox of the session, never a key or a provider's address. A model that takes no tools at all (some local servers) chats on without it.
- **Look it up yourself**, without the model: `/help add a folder to the project` in the chat, or `chook help "add a folder to the project"` in a shell, shows the three best sections, where to read on, and where this computer keeps chook's files. A command or topic name still shows its help as before (`/help model`, `chook help modes`); `chook help` alone lists the commands. To ask the model a question that starts with the word *help*, quote all of it: `chook "help me with this"`.

The search matches words (and words people often use for what the documentation calls otherwise, such as "helper" for subagent, "font" for text size); when the memory's local model for meaning search is loaded already, it also matches the meaning. The help never downloads that model by itself. The help is read-only and separate from your memory: it never shows among your remembered facts. The desktop app's `/help` opens the list of commands; ask the model there.

## Troubleshooting

| Message or symptom | What to do |
|---|---|
| `no key for provider ...` | Set the key variable shown by `chook --providers`, or add a `key_env` / `key_file` / `key_cmd` line to the config file. On Windows, open a new terminal after `setx`. |
| `the provider rejected the key` | The key is wrong, expired or for another provider. Check which source chook reads with `chook --providers`. |
| `unknown model` | List the available names with `chook -l` and pass one with `-m`. |
| `provider ... has no default model` (a question on the command line) | That provider has no `model` in the config file. Pass `-m NAME` for this question (`chook -p NAME -l` lists its models), or keep one: `chook config set providers.NAME.model MODEL`. An interactive session, `chook serve` and the desktop app start anyway: they choose a model from the provider's list and say which one and how to keep it. |
| `pick a model first: ... has no default model` | The provider has no default model and its model list could not be read when the session started (a server that is down or asleep). Choose a model with the model picker or `/model NAME`; `chook config set providers.NAME.model MODEL` keeps it for next time. |
| `the budget on this key is used up` | The key's spending limit is reached. `chook --usage` shows spend and reset date on LiteLLM gateways. |
| `rate limited (HTTP 429)` | Wait a minute, or use a different model. |
| `cannot reach the provider` | Check the URL (it should usually end in `/v1`), your network, and proxy variables. |
| chook waits and nothing happens when run from a script or editor | chook reads any piped input before asking. If the calling program leaves stdin open, close it: `chook "question" < /dev/null` (`< NUL` in cmd, `$null \| chook ...` in PowerShell). |
| Odd characters instead of colours | Use a terminal with ANSI colour support (on Windows: Windows Terminal), or set `NO_COLOR=1`, or pass `--raw`. |
| Non-English text arrives garbled when piped in Windows PowerShell 5.1 | Run `$OutputEncoding = [Text.Encoding]::UTF8` first, or use PowerShell 7. |
