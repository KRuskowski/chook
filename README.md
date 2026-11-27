<img src="packaging/icons/png/chook-128.png" alt="chook icon: a chicken" width="96" align="right">

# chook

<p align="center"><img src="docs/assets/demo.gif" alt="chook in action: a streamed answer, switching models, fixing a failing test in agent mode, and two helper agents whose changes are merged after approval" width="840"></p>

chook is a small, fast terminal client for large language models. It talks to any service that offers an OpenAI-compatible chat API: OpenAI itself, Mistral, Google Gemini, Anthropic, OpenRouter, a local Ollama or llama.cpp server, a LiteLLM gateway, or your own deployment. One static binary, no runtime to install, and it works the same on Linux, macOS and Windows.

```console
$ chook "what does HTTP status 418 mean?"
$ git diff | chook "review this"
$ chook                      # interactive chat
```

## Features

- **One-shot questions** straight from the shell: `chook "your question"`. The answer streams in as it is written.
- **Readable answers**: headings, lists, quotes, bold and italic text and colour-highlighted code blocks are rendered in the terminal. `--raw` prints the Markdown exactly as received.
- **Piping**: text piped in is added to the question, so `cat error.log | chook "what went wrong?"` works, and output piped onward stays plain text.
- **Any OpenAI-compatible provider**: ready-made presets for OpenAI, Anthropic, Gemini, Mistral, DeepSeek, Groq, xAI, OpenRouter, Together and Ollama; anything else is one `--url` flag or a few lines of config.
- **Keys stay off the command line**: read from an environment variable, a file, a password-manager command, or the config file.
- **Cost at a glance**: in the chat, the status line under the input box shows what the session and your key have spent; after a one-shot answer, a short footer line shows the model, tokens used, the cost of the answer and, on LiteLLM gateways, how much of your budget is left.
- **Interactive chat** with commands for switching models, retrying and saving conversations, and `-c` to pick up where you left off. Ctrl+G opens your message in `$EDITOR`.
- **Agent mode** (`-a`): the model can list, read, search, write and edit files in one folder. Every change is shown as a diff and needs your OK; on Linux the kernel (Landlock) locks chook into that folder. See [docs/agent.md](docs/agent.md).
- **Colour themes**: four built in, with the high-contrast psychotropic as the default, a light theme for light terminals, and `--import-theme nvim:NAME` to bring your Neovim colour scheme along. See [docs/themes.md](docs/themes.md).
- **Ctrl+C** stops an answer without killing your terminal session.
- **Shell completions** for bash, zsh, fish and PowerShell, and a man page.

## Install

Every version on the [releases page](https://github.com/KRuskowski/chook/releases) comes with:

| File | For |
|---|---|
| `chook_<version>-1_amd64.deb`, `chook_<version>-1_arm64.deb` | Debian, Ubuntu and their derivatives (x86_64, ARM64) |
| `chook-<version>-x86_64.msi` | Windows 10 and 11, installer |
| `chook-<version>-x86_64-windows.zip` | Windows 10 and 11, without installing |
| `chook-<version>-x86_64-linux.tar.gz`, `chook-<version>-aarch64-linux.tar.gz` | any Linux distribution (fully static binary) |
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

### Windows installer (MSI)

Double-click the `.msi`, or run it from a terminal:

```powershell
msiexec /i chook-0.1.0-x86_64.msi
```

- **Just for you (default):** no administrator rights needed. chook goes into `%LOCALAPPDATA%\Programs\chook` and that folder is added to your own `PATH`. Open a new terminal afterwards and run `chook --version`.
- **Start menu:** the installer adds a **chook** entry. It opens a terminal window in your profile folder with chook running; the window stays open after chook ends, so you can read its messages or start it again.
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

Windows 10 and 11 are supported. Use Windows Terminal (the default on Windows 11) for the best rendering.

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
cargo install --git https://github.com/KRuskowski/chook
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
  (•> gemini · work · chat · session $0.00002 · eggs laid: 1
```

The box and the status line stay on the bottom rows of the window; the conversation scrolls above them and into your terminal's scrollback as usual. You type into the box; Enter sends, and Alt+Enter (or Shift+Enter, where the terminal tells them apart) starts a new line. Your message is repeated above the answer with a `›`, answers start with a `●`, and everything keeps a column of space on both sides. The line under the box shows the model and provider, whether the model may change files (`chat`, `agent · asks before edits`, `agent · auto-approve`, `agent · read-only`), helper agents at work, what the key and this session have spent, and the tokens and time of the last answer when there is room. (Want the old line after every answer back? Set `footer = "always"` in the settings file.) Inside the chat:

| Command | What it does |
|---|---|
| `/model` | pick another model from a list (type to filter, Enter to choose) |
| `/model <name>` | switch to that model directly |
| `/theme` | pick another colour theme; it applies from the next answer on |
| `/clear` | start a fresh conversation |
| `/retry` | ask for a new answer to the last question |
| `/save` | save the conversation |
| `/copy` | copy the last answer to the clipboard |
| `/agent` | show or toggle agent mode (when started with `-a`) |
| `/help` | list all commands |

Press **Ctrl+G** to write the message in your own editor (`$VISUAL` or `$EDITOR`); the text comes back into the box for you to send. Up and Down bring back earlier messages, Ctrl+R searches them, Tab completes commands and model names, Ctrl+C empties the box, Ctrl+L clears the screen, and Ctrl+D leaves.

There is some poultry: a chick hatches when the chat starts, a small chicken in the status line dozes off when you leave it alone and cheers when an answer arrives, helper agents are counted as chicks, and `/cluck` has a chicken fact. Set `fun = false` in the settings file (or `CHOOK_ANIMATIONS=off`) to keep it all quiet. `CHOOK_SEED=1` makes the silly words and facts repeat the same way every run, for demos and recordings.

When the output is not a terminal (piped into a file or another program), answers are printed exactly as before: plain text, no margins, no markers.

## Agent mode

```sh
chook -a "the tests in tests/parse.rs fail, find out why and fix it"
chook --read-only -a "explain how the config file is loaded"
```

With `-a` the model gets tools to list, read and search files and to write and edit them, all inside the current folder (or `--root DIR`). Paths outside it, `.git/` and files that look like secrets are refused. Each change is shown as a coloured diff and applied only after you answer `y` (or `a` for the rest of the session; `--yes` approves everything). On Linux chook additionally asks the kernel to block all file access outside the folder (Landlock), so even a bug in chook could not escape it; on Windows and macOS only chook's own checks apply. Every tool call is recorded in `audit.log` next to the saved conversations. chook has no tool for running commands, on purpose.

Details: [docs/agent.md](docs/agent.md).

`chook -c` continues the most recent conversation, and `chook -c "and in German?"` asks a follow-up in it without opening the chat.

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

`chook --providers` prints the config path on your system. A few settings in the config file that change how chook looks:

| Setting | Meaning |
|---|---|
| `theme = "ocean"` | colour theme (see [docs/themes.md](docs/themes.md)) |
| `footer = "oneshot"` | the line with tokens, cost and time after an answer: `"oneshot"` (default: after `chook "question"` only; the chat shows it in its status line), `"always"`, or `"never"` |
| `fun = false` | no hatching chick, mascot, chicks, eggs or idle chicken facts |

| Variable | Meaning |
|---|---|
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `MISTRAL_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `XAI_API_KEY`, `OPENROUTER_API_KEY`, `TOGETHER_API_KEY` | keys for the built-in providers |
| `CHOOK_PROVIDER` | provider to use when `-p` is not given |
| `CHOOK_MODEL` | model to use when `-m` is not given |
| `CHOOK_URL`, `CHOOK_API_KEY` | same as `--url`, and the key that goes with it |
| `NO_COLOR` | set to anything to turn off colours and Markdown styling |
| `CHOOK_THEME` | colour theme (see [docs/themes.md](docs/themes.md)) |
| `CHOOK_ANIMATIONS` | `off` for a still spinner without animation |
| `CHOOK_CONFIG` | use this config file instead of the default location |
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
cargo build --release          # binary in target/release/chook
cargo test
```

`scripts/release.sh` builds the Linux (static musl) and Windows release archives from a Linux machine; the comment at the top of the script lists what it needs.

## License

MIT, see [LICENSE](LICENSE).
