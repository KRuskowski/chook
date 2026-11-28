<img src="packaging/icons/png/chook-128.png" alt="chook icon: a chicken" width="96" align="right">

# chook

<p align="center"><img src="docs/assets/demo.gif" alt="chook in action: a streamed answer with a code block, fixing a failing test after a look at the diff, a helper agent pecking away in the helper panel and answering a message, merging its work from /workspaces, the model remembering a preference, and a chicken fact" width="840"></p>

chook is a small, fast terminal client for large language models. It talks to any service that offers an OpenAI-compatible chat API: OpenAI itself, Mistral, Google Gemini, Anthropic, OpenRouter, a local Ollama or llama.cpp server, a LiteLLM gateway, or your own deployment. One static binary, no runtime to install, and it works the same on Linux, macOS and Windows.

```console
$ chook "what does HTTP status 418 mean?"
$ git diff | chook "review this"
$ chook                      # interactive chat, with the files of this folder
$ chook --chat               # a plain chat, no file tools
```

## Features

- **One-shot questions** straight from the shell: `chook "your question"`. The answer streams in as it is written.
- **Readable answers**: headings, lists, quotes, bold and italic text and colour-highlighted code blocks are rendered in the terminal. `--raw` prints the Markdown exactly as received.
- **Piping**: text piped in is added to the question, so `cat error.log | chook "what went wrong?"` works, and output piped onward stays plain text.
- **Any OpenAI-compatible provider**: ready-made presets for OpenAI, Anthropic, Gemini, Mistral, DeepSeek, Groq, xAI, OpenRouter, Together and Ollama; anything else is one `--url` flag or a few lines of config.
- **Claude in its own protocol**: the `anthropic` preset speaks the Claude Messages API directly, with prompt caching, preserved thinking and effort ([docs/providers.md](docs/providers.md#claude-native)).
- **Keys stay off the command line**: read from an environment variable, a file, a password-manager command, or the config file.
- **Cost at a glance**: in the chat, the status line under the input box shows what the session and your key have spent; after a one-shot answer, a short footer line shows the model, tokens used, the cost of the answer and, on LiteLLM gateways, how much of your budget is left.
- **Interactive chat** with commands for switching models, retrying and saving conversations, `-c` to pick up where you left off, and `--resume` to choose any earlier conversation from a list. Ctrl+G opens your message in `$EDITOR`.
- **Effort and model tiers**: for models that can think harder (Claude, Gemini, GPT-5, gpt-oss and others), `--effort`, the config file or the arrow keys in `/model` choose how hard; the status line shows it as a small meter. The model list marks each model as light, standard or frontier and shows its price where known. See [docs/effort.md](docs/effort.md).
- **Works with your files**, on by default: the model can list, read, search, write and edit the files of the folder chook starts in. Five modes, switched with Shift+Tab, decide how much it may do without asking, from read-only `plan` to `yolo`; by default (`auto-edit`) changes inside the folder apply right away and you see every diff. Rules in your config allow, ask about or deny reads and changes per path, a project can add stricter rules of its own, and on Linux the kernel (Landlock) locks chook into the folder and to your provider's network port. `--chat` gives a plain chat. See [docs/agent.md](docs/agent.md) and [docs/permissions.md](docs/permissions.md).
- **Helper agents and their workspaces**: the model can hand independent pieces of work to helpers that run in the background, each in its own copy of the project, also across several git repositories at once. Nothing reaches your project before you have seen the changes and said yes. `/workspaces` lists every helper workspace, also from earlier sessions, with its changes and size, and merges, resumes, opens or cleans them up. See [docs/subagents.md](docs/subagents.md) and [docs/workspaces.md](docs/workspaces.md).
- **Memory between conversations**: `CHOOK.md` files hold standing instructions (yours, and a project's), and the model can remember facts (your preferences and corrections, decisions about a project) and find them again in later sessions. `/memory` shows, searches and forgets them; secrets are refused. See [docs/memory.md](docs/memory.md).
- **Colour themes**: four built in, with the high-contrast psychotropic as the default, a light theme for light terminals, and `--import-theme nvim:NAME` to bring your Neovim colour scheme along. See [docs/themes.md](docs/themes.md).
- **Ctrl+C** stops an answer without killing your terminal session.
- **Shell completions** for bash, zsh, fish and PowerShell, and a man page.
- **A desktop app**, chook-gui, for those who prefer a window to a terminal: formatted answers, a dialog with the diff before every change, model and mode pickers, helper agents in tabs, saved conversations and the memory. It drives the same chook underneath, with the same protection. See [The desktop app](#the-desktop-app).

## Install

Every version on the [releases page](https://github.com/KRuskowski/chook/releases) comes with:

| File | For |
|---|---|
| `chook_<version>-1_amd64.deb`, `chook_<version>-1_arm64.deb` | Debian, Ubuntu and their derivatives (x86_64, ARM64) |
| `chook-<version>-x86_64.msi` | Windows 10 and 11, installer |
| `chook-<version>-x86_64-windows.zip` | Windows 10 and 11, without installing |
| `chook-<version>-x86_64-linux.tar.gz`, `chook-<version>-aarch64-linux.tar.gz` | any Linux distribution (fully static binary) |
| `chook-gui_<version>-1_amd64.deb` | the desktop app for Debian 12, Ubuntu 22.04 and newer (x86_64) |
| `chook-gui-<version>-x86_64-windows.zip` | the desktop app for Windows, without installing (the `.msi` already includes it) |
| `chook-gui-<version>-x86_64-linux.tar.gz` | the desktop app for other Linux distributions (x86_64, glibc 2.31 or newer) |
| `SHA256SUMS` | checksums of all of the above |

### Check the download

Download `SHA256SUMS` next to the file and compare the checksum. On Linux:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

In PowerShell on Windows (prints `True` if the file is intact):

```powershell
$file = 'chook-0.1.0-x86_64.msi'
$line = Select-String -Path SHA256SUMS -SimpleMatch "  $file" | Select-Object -First 1
(Get-FileHash $file -Algorithm SHA256).Hash -eq $line.Line.Split(' ')[0]
```

### Debian and Ubuntu

```sh
sudo apt install ./chook_0.1.0-1_amd64.deb
```

The `./` tells apt to install the file instead of looking the name up online. The package puts `chook` into `/usr/bin`, installs the man page (`man chook`) and tab completion for bash, zsh and fish, adds chook to your desktop's app menu (it opens in a terminal), and works on every Debian and Ubuntu release, old or new, because the program inside is a static binary. There is no apt repository yet: to update, install the newer `.deb` the same way. To remove chook: `sudo apt remove chook`.

For the desktop app, install its package together with chook's (x86_64 only):

```sh
sudo apt install ./chook_0.1.0-1_amd64.deb ./chook-gui_0.1.0-1_amd64.deb
```

It adds chook-gui to the app menu, with the graphics and keyboard libraries it needs. `sudo apt remove chook-gui` removes it again.

### Windows installer (MSI)

Double-click the `.msi`, or run it from a terminal:

```powershell
msiexec /i chook-0.1.0-x86_64.msi
```

- **Just for you (default):** no administrator rights needed. chook goes into `%LOCALAPPDATA%\Programs\chook` and that folder is added to your own `PATH`. Open a new terminal afterwards and run `chook --version`.
- **Start menu:** the installer adds a **chook** entry. It opens a terminal window in your profile folder with chook running; the window stays open after chook ends, so you can read its messages or start it again. A second entry, **chook desktop**, opens the [desktop app](#the-desktop-app).
- **For everyone on the computer:** from an administrator terminal, `msiexec /i chook-0.1.0-x86_64.msi ALLUSERS=1`. chook goes into `C:\Program Files\chook` and onto the system `PATH`.
- **Silent install** (scripts, Intune, SCCM and other deployment tools): `msiexec /i chook-0.1.0-x86_64.msi /qn`, plus `ALLUSERS=1` for a per-machine install. Deployment tools that run as SYSTEM need `ALLUSERS=1`, otherwise chook is installed for the SYSTEM account only.
- **Updates:** installing a newer `.msi` replaces the older version in the same scope (per user or per machine); there is no need to uninstall first.
- **Uninstall:** *Settings → Apps → Installed apps → chook*, or `msiexec /x chook-0.1.0-x86_64.msi /qn`. This also takes the folder off the `PATH` again.
- **PowerShell tab completion:** the installer puts the completion script next to `chook.exe`. To enable it, add this line to your PowerShell profile (`notepad $PROFILE`):

  ```powershell
  . "$env:LOCALAPPDATA\Programs\chook\completions\_chook.ps1"
  ```

  For a per-machine install use `"$env:ProgramFiles\chook\completions\_chook.ps1"`.

**"Windows protected your PC":** chook is not signed with a code-signing certificate, so Microsoft Defender SmartScreen may warn about an unrecognised app when you open the installer or `chook.exe`. Check the download against `SHA256SUMS` as shown above, then click **More info** and **Run anyway**. Your browser may ask you to confirm the download for the same reason.

### Windows without installing (zip)

1. Unzip `chook-<version>-x86_64-windows.zip`, for example to `%LOCALAPPDATA%\Programs\chook`.
2. Add that folder to your user `PATH`. In PowerShell:

   ```powershell
   $dir = "$env:LOCALAPPDATA\Programs\chook"
   $path = [Environment]::GetEnvironmentVariable('Path', 'User')
   [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'User')
   ```

   Or use *Settings → System → About → Advanced system settings → Environment Variables*. Avoid `setx PATH "%PATH%;..."`: it copies the system PATH into your user PATH and cuts it off at 1024 characters.
3. Open a new terminal and run `chook --version`.

Windows 10 and 11 are supported. Use Windows Terminal (the default on Windows 11) for the best rendering. What works there and what differs from Linux: [docs/windows.md](docs/windows.md).

### Linux without a package (tar.gz)

```sh
tar xzf chook-*-x86_64-linux.tar.gz
cd chook-*-x86_64-linux
install -Dm755 chook ~/.local/bin/chook
install -Dm644 chook.1 ~/.local/share/man/man1/chook.1
```

Use the `aarch64-linux` archive on ARM64 machines. Make sure `~/.local/bin` is on your `PATH` (most distributions add it automatically once the directory exists).

### With Cargo

On any platform with Rust 1.91 or newer, including macOS:

```sh
cargo install --git https://github.com/KRuskowski/chook chook
```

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

A section named after a built-in preset (for example `[providers.openai]`) changes only the fields you write. See [docs/providers.md](docs/providers.md) for each provider's details and more examples.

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

The box and the status line stay on the bottom rows of the window; the conversation scrolls above them and into your terminal's scrollback as usual. You type into the box; Enter sends, and Alt+Enter (or Shift+Enter, where the terminal tells them apart) starts a new line. Your message is repeated above the answer with a `›`, answers start with a `●`, and everything keeps a column of space on both sides. The line under the box shows the model, its effort level as a small meter (`▂ low` to `▂▄▆█ max`, for models that have one), the provider, the mode (`chat`, `plan`, `ask`, `auto-edit` or `yolo`; Shift+Tab switches it), helper agents at work, what the key and this session have spent, and the tokens and time of the last answer when there is room. Each part has its own colour: the mode from calm blue for `chat` and `plan` over khaki and lime to coral for `yolo`, and the budget from green over khaki to coral as it gets used up. With `NO_COLOR` set it is plain text. (Want the old line after every answer back? Set `footer = "always"` in the settings file.) Inside the chat:

| Command | What it does |
|---|---|
| `/model` | pick another model from a list: type to filter, ↑↓ choose the model, ←→ its effort level, Enter applies both |
| `/model <name> [effort]` | switch to that model directly, e.g. `/model gemini-pro high` |
| `/theme` | pick another colour theme; it applies from the next answer on |
| `/clear` | start a fresh conversation |
| `/resume` | switch to an earlier conversation from a list (the current one stays saved) |
| `/rename <name>` | give this conversation a name for the `/resume` list |
| `/retry` | ask for a new answer to the last question |
| `/save` | save the conversation |
| `/copy` | copy the last answer to the clipboard |
| `/mode` | how much the model may do without asking (Shift+Tab steps through the modes) |
| `/permissions` | what the model may do: classes, rules and their sources; change a class for this session |
| `/helpers` | this session's helper agents: state, what they do, tokens, cost, time |
| `/watch <name>` | watch a helper live and talk to it; `/main` goes back |
| `/help` | list all commands |

Press **Ctrl+G** to write the message in your own editor (`$VISUAL` or `$EDITOR`); the text comes back into the box for you to send. Up and Down bring back earlier messages, Ctrl+R searches them, Tab completes commands and model names, Ctrl+C empties the box, Ctrl+L clears the screen, and Ctrl+D leaves.

When the model starts [helper agents](docs/subagents.md), a panel under the status line lists them, one row each: a coloured dot for its state, its short name, what it does right now, its tokens and cost, and how long it has run. Pick one and you see its work live, in a view of its own, and what you type goes to it:

| Key | What it does |
|---|---|
| Alt+↓, Alt+↑ (or Ctrl+↓, Ctrl+↑) | select a helper in the panel; Enter watches it, `c` cancels it, `m` merges, `d` drops, `r` renames |
| Alt+1 … Alt+9 | watch helper 1 to 9 |
| Alt+0, or Esc on an empty box | back to the main agent; its conversation is just as you left it |

This also works while the main agent is busy waiting for its helpers. A helper that needs your yes (because of an `ask` rule) asks you in the chat, with its name in front. [docs/tui.md](docs/tui.md) describes the screen, all keys and the helper views.

There is some poultry: a chick hatches when the chat starts and leaves a chicken fact under the banner, a small chicken in the status line dozes off when you leave it alone, cheers when an answer arrives and concentrates (`(ò>`) at effort `xhigh` and `max`, helper agents are counted as chicks (and peck away in the helper panel while they work), and `/cluck` has a chicken fact. Set `fun = false` in the settings file (or `CHOOK_ANIMATIONS=off`) to keep it all quiet. `CHOOK_SEED=1` makes the silly words and facts repeat the same way every run, for demos and recordings.

When the output is not a terminal (piped into a file or another program), answers are printed exactly as before: plain text, no margins, no markers.

## Working with files

```sh
chook "the tests in tests/parse.rs fail, find out why and fix it"
chook --mode plan "explain how the config file is loaded"
chook --mode ask "tidy up the README"
chook --chat "just a question"
```

The model gets tools to list, read and search files and to write and edit them, all inside the current folder (or `--root DIR`). Paths outside it, `.git/`, files that look like secrets and chook's own settings are refused. How much it may do without asking is the *mode*, shown in the status line and switched with Shift+Tab, `/mode` or `--mode`:

| Mode | What the model may do |
|------|-----------------------|
| `chat` | nothing: a plain chat |
| `plan` | read only |
| `ask` | read; every change asks you first |
| `auto-edit` | the default: changes inside the folder apply without asking (each diff is shown); helper agents ask |
| `yolo` | everything without asking |

Rules win over the mode, for example `deny = ["edit:Cargo.lock"]` or `ask = ["write"]` under `[permissions]` in the config file. When a change needs your yes, answer `y` (yes), `s` (yes to this file for the session), `p` (yes, and add a permanent rule), `n` (no), `d` (no, with a reason for the model) or `q` (stop). A project can bring a `.chook/config.toml` with stricter rules of its own; it can never loosen yours. `chook --permissions` prints what applies in the current folder.

On Linux chook additionally asks the kernel to block all file access outside the folder (Landlock) and, on Linux 6.7 and later, every network connection except to your provider, so even a bug in chook could not escape; on Windows and macOS chook's own checks apply. Every tool call is recorded, with the rule that decided it, in `audit.log` next to the saved conversations. chook has no tool for running commands, on purpose.

Details: [docs/agent.md](docs/agent.md) and [docs/permissions.md](docs/permissions.md).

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

Details: [docs/subagents.md](docs/subagents.md) and [docs/workspaces.md](docs/workspaces.md).

## Memory

```sh
echo "Answer briefly. Use metric units." > ~/.config/chook/CHOOK.md
chook "remember that this project only builds with a nightly toolchain"
chook "why does the build fail on stable?"     # a later session knows
```

chook keeps two kinds of memory. **Instruction files** are yours to write: `CHOOK.md` next to the config file applies to every session, `CHOOK.md` at the top of a project to that project (marked as coming from the repository, so it cannot override you). **Remembered facts** are saved by the model with a `remember` tool when you state a preference, correct it, or a decision is made, and found again with `recall`; every session starts with a short index of them. Facts are kept per project, globally (only what applies everywhere), per helper workspace and for the current session.

`/memory` in the chat lists the facts by region, searches them, shows one with its links, and forgets it, moves it to the project or to global, or changes its importance. `chook --memory stats|export DIR|import DIR` works from the shell; an export is a folder of Markdown files. `plan` mode and a `deny = ["memory:write"]` rule keep the model from changing the memory, `--no-memory` starts without any of it, and anything that looks like a password, key or token is refused. Everything stays in `memory/` in chook's data folder, on your computer; facts reach your provider only as part of a conversation.

Details: [docs/memory.md](docs/memory.md).

## Resuming conversations

Every conversation is saved after each answer. `chook -c` continues the most recent one, and `chook -c "and in German?"` asks a follow-up in it without opening the chat.

`chook --resume` (or `-r`) lists all saved conversations, newest first: the first question (or the name given with `/rename`), when, the model and provider, how many messages, and the folder it was in. Type to filter by title or folder, Enter resumes, Esc leaves. The conversation continues exactly like with `-c`, in the same file. `chook --resume ID` resumes one directly; the ID is the file name, as `chook --resume | cat` prints it. Inside the chat, `/resume` opens the same list.

```
 ╭─ Resume a conversation ────────────────────────────────────────────────────╮
 │ > type to filter by title or folder                                        │
 │ ❯   tidy up the landing page     2 h ago · gemini-pro · work · 2 messages… │
 │     why does the parser drop co… yesterday · gpt-oss · work · 6 messages…  │
 ╰─ ↑↓ choose · Enter resume · Esc leave ─────────────────────────────────────╯
```

## The desktop app

<p align="center"><img src="docs/assets/gui-demo.gif" alt="chook-gui in action: opening a project, a question typed while the chick pecks and answered with formatted text and a highlighted code block, a change approved on a card in the conversation, the effort meter and the modes opening right on the status line, a helper agent working live in its own tab and its merge reviewed there, the memory and the helper workspaces in a side panel, the model picker with tiers, effort levels and prices, and a parting chicken fact" width="840"></p>

chook-gui shows chook in a window: the conversation as cards with formatted answers and coloured code, a card right in the conversation with the exact change before anything is written (yes, yes for the session, always, no, or no with a reason), the model, effort and mode chosen right on the status line, helper agents in tabs, saved conversations, and the memory and the helper workspaces in a panel beside the conversation. It starts chook in the project folder you choose and talks to it like any other program would (see below), so chook keeps its protection: on Linux the kernel locks it into the folder, and the app itself never touches your files.

How to get it:

- **Windows:** the installer (`.msi`) includes it; open **chook desktop** from the Start menu. Without installing, unzip `chook-gui-<version>-x86_64-windows.zip` and run `chook-gui.exe`; the zip has `chook.exe` next to it.
- **Debian and Ubuntu:** install `chook-gui_<version>-1_amd64.deb` together with chook's package (see [Debian and Ubuntu](#debian-and-ubuntu)) and open **chook** from the app menu, or run `chook-gui` in a project folder.
- **Other Linux distributions:** unpack `chook-gui-<version>-x86_64-linux.tar.gz`; it has `chook` next to `chook-gui`. The app needs a Vulkan or OpenGL driver (Mesa's drivers do) and opens on Wayland and X11.

`chook-gui ~/projects/app` opens a folder directly; without one, the app starts with a list of recent folders. The keys, screenshots and how it is built are in [gui/README.md](gui/README.md).

## Driving chook from other programs

`chook serve --stdio` runs chook's engine as a JSON-RPC 2.0 server on standard input and output, one message per line: a program starts it, sends `initialize` and then messages, and gets the answer as it is written, the tool calls, approval requests to answer and the token counts as events. It takes the same options as a chat (`-m`, `--mode`, `--root`, ...), and on Linux it locks itself into the project folder before it reads anything, like chook in the terminal. [docs/protocol.md](docs/protocol.md) describes the methods and events; `scripts/serve-client.py` is a small example client.

## Shell completions

Completion scripts ship in the release archives (`completions/`), or generate them with `chook --completions <shell>`:

| Shell | Install |
|---|---|
| bash | `chook --completions bash > ~/.local/share/bash-completion/completions/chook` |
| zsh | `chook --completions zsh > ~/.zfunc/_chook`, and in `~/.zshrc` before `compinit`: `fpath+=~/.zfunc` |
| fish | `chook --completions fish > ~/.config/fish/completions/chook.fish` |
| PowerShell | add `chook --completions powershell \| Out-String \| Invoke-Expression` to your `$PROFILE` |

## Files and environment

| | Linux | macOS | Windows |
|---|---|---|---|
| Config file | `~/.config/chook/config.toml` (or `$XDG_CONFIG_HOME/chook/`) | `~/Library/Application Support/chook/config.toml` | `%APPDATA%\chook\config.toml` |
| Saved conversations | `~/.local/share/chook/` (or `$XDG_DATA_HOME/chook/`) | `~/Library/Application Support/chook/` | `%APPDATA%\chook\` |
| Memory | `memory/` in the folder of the saved conversations | same | same |
| Your instruction file | `CHOOK.md` next to the config file | same | same |

`chook --providers` prints the config path on your system. A few settings in the config file that change how chook looks:

| Setting | Meaning |
|---|---|
| `theme = "ocean"` | colour theme (see [docs/themes.md](docs/themes.md)) |
| `footer = "oneshot"` | the line with tokens, cost and time after an answer: `"oneshot"` (default: after `chook "question"` only; the chat shows it in its status line), `"always"`, or `"never"` |
| `fun = false` | no hatching chick, chicken fact under the banner, mascot, chicks or idle chicken facts |
| `effort = "high"` | how hard models that offer it think (`low`, `medium`, `high`, `xhigh`, `max`); also per provider (see [docs/effort.md](docs/effort.md)) |

| Variable | Meaning |
|---|---|
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `MISTRAL_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `XAI_API_KEY`, `OPENROUTER_API_KEY`, `TOGETHER_API_KEY` | keys for the built-in providers |
| `CHOOK_PROVIDER` | provider to use when `-p` is not given |
| `CHOOK_MODEL` | model to use when `-m` is not given |
| `CHOOK_URL`, `CHOOK_API_KEY` | same as `--url`, and the key that goes with it |
| `NO_COLOR` | set to anything to turn off colours and Markdown styling |
| `CHOOK_THEME` | colour theme (see [docs/themes.md](docs/themes.md)) |
| `CHOOK_ANIMATIONS` | `off` for a still spinner without animation |
| `CHOOK_CONFIG` | use this config file instead of the default location (its folder also holds your `CHOOK.md`) |
| `CHOOK_DATA_DIR` | use this folder for saved conversations, the audit log and the memory |
| `CHOOK_SEED` | a number: the silly words and chicken facts come out the same way every run (for demos) |
| `CHOOK_TRACE` | a file path: chook writes a timing trace of the input box there (for reporting a slow or laggy terminal) |
| `HTTPS_PROXY`, `NO_PROXY` | proxy settings, honoured automatically |

## Troubleshooting

| Message or symptom | What to do |
|---|---|
| `no key for provider ...` | Set the key variable shown by `chook --providers`, or add a `key_env` / `key_file` / `key_cmd` line to the config file. On Windows, open a new terminal after `setx`. |
| `the provider rejected the key` | The key is wrong, expired or for another provider. Check which source chook reads with `chook --providers`. |
| `unknown model` | List the available names with `chook -l` and pass one with `-m`. |
| `provider ... has no default model` | That provider has no preset model; pass `-m` or set `model` in the config file. |
| `the budget on this key is used up` | The key's spending limit is reached. `chook --usage` shows spend and reset date on LiteLLM gateways. |
| `rate limited (HTTP 429)` | Wait a minute, or use a different model. |
| `cannot reach the provider` | Check the URL (it should usually end in `/v1`), your network, and proxy variables. |
| chook waits and nothing happens when run from a script or editor | chook reads any piped input before asking. If the calling program leaves stdin open, close it: `chook "question" < /dev/null` (`< NUL` in cmd, `$null \| chook ...` in PowerShell). |
| Odd characters instead of colours | Use a terminal with ANSI colour support (on Windows: Windows Terminal), or set `NO_COLOR=1`, or pass `--raw`. |
| Non-English text arrives garbled when piped in Windows PowerShell 5.1 | Run `$OutputEncoding = [Text.Encoding]::UTF8` first, or use PowerShell 7. |

## Building from source

```sh
cargo build --release              # binary in target/release/chook
cargo install --path crates/chook  # or build and install it
cargo test --workspace
```

The repository is a Cargo workspace of three crates:

- `crates/chook-protocol`: the types of the engine protocol (JSON-RPC over stdio), the only crate a program that drives chook needs;
- `crates/chook-core`: the engine (providers, the chat and agent loop, file tools, permissions, sandbox, helper agents);
- `crates/chook`: the `chook` program (command line, terminal UI, `chook serve`).

[docs/architecture.md](docs/architecture.md) shows how they fit together.

The desktop app is in `gui/`, a Cargo workspace of its own so that building chook never pulls in its graphics libraries: `cd gui && cargo build --release` (see [gui/README.md](gui/README.md)).

`scripts/release.sh` builds all release files (Linux and Windows archives, packages and the installer, for chook and the desktop app) from a Linux machine; the comment at the top of the script lists what it needs.

## License

MIT, see [LICENSE](LICENSE).
