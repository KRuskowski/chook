<img src="packaging/icons/png/chook-128.png" alt="chook icon: a chicken" width="96" align="right">

# chook

An AI assistant that works on your files: it reads and changes your project, runs your builds and tests, and hands bigger jobs to a team of helper agents. In the terminal or in a desktop app, with any OpenAI-compatible API and with Claude, locked into your project folder by the operating system.

<p align="center"><img src="docs/assets/gui-demo.gif" alt="chook-gui: a fix with its task list, a change approved on a card and the tests running in a command card; the changed file opened from a line of work in the editor beside the conversation, with a search marking every match; the memory view with 2,412 notes, filtered by layer, sorted by date, one note open on the right and four selected; back to the conversation with the speech-bubble button; the sandbox popover; and Settings › About with the versions" width="840"></p>

<p align="center"><img src="docs/assets/demo.gif" alt="chook in the terminal, full screen: the short start header, a request that runs the tests, fixes the code and ticks off its task list while a second message is typed in, a helper whose row under the input box says what it is doing until it finishes and leaves the list, chook answering how to add a folder from its own documentation, and the side pane with helpers, tasks and memory next to the conversation" width="840"></p>

## Install

Download from the [releases page](https://github.com/KRuskowski/chook/releases):

| System | Download |
|---|---|
| Windows | `chook-<version>-x86_64.msi`: no administrator rights needed, adds **chook** (terminal) and **chook desktop** to the Start menu, keeps itself up to date |
| Debian, Ubuntu | chook's apt repository, so `apt upgrade` updates it ([four setup lines](docs/install.md#debian-and-ubuntu)), or the packages: `sudo apt install ./chook_0.2.11-1_amd64.deb ./chook-gui_0.2.11-1_amd64.deb` |
| Any Linux | `chook-<version>-x86_64.AppImage`: chook and the desktop app in one file that updates itself (`aarch64` for ARM64); `chook-<version>-x86_64-linux.tar.gz`: one static binary for scripts and servers |
| From source (also macOS) | `cargo install --git https://github.com/KRuskowski/chook chook` with Rust 1.91 or newer; the desktop app: `cd gui && cargo build --release` |

Updates are signed and checked before they are installed; `chook update` installs one by hand ([docs/updates.md](docs/updates.md)). Checksums, silent installs and building from source: [docs/install.md](docs/install.md).

## Quick start

```sh
chook --login                         # pick a provider, paste its API key
chook                                 # chat, working on the files of this folder
chook "what does HTTP status 418 mean?"
git diff | chook "write a commit message for this"
chook-gui ~/projects/app              # the same in a window
```

In the chat, type `/` for the list of commands, Shift+Tab to switch the mode, and `/help` for help by topic.

## Two ways to use it

**The terminal app** takes the whole window: tabs for the chat, the helper agents, the memory, the workspaces, the task list, the team board and the changed files; a scrollback with search; a side pane that keeps helpers, tasks and memory in view. The chat starts with a short overview of what the session may do (`/status` explains it), your own messages stand out from the answers, and each helper has a row under the input box with its task and what it is doing right now. Everything works with the keyboard alone (Alt+1…7, `j`/`k`, single-letter actions) and with the mouse; `/version` says which build you run. `chook --inline` keeps the chat below your shell's output instead. See [docs/tui.md](docs/tui.md).

**The desktop app** (`chook-gui`) shows the same sessions in a window: several projects in tabs, helpers in a sidebar, changes approved on cards in the conversation, a Settings screen and zoom. An editor beside the conversation opens your message, your instruction files, memory notes and any project file (a file named on a line of work is a link), in tabs, with find and replace, a status bar and Markdown's preview side by side. The memory view is built for thousands of notes: layers and filters on the left, a sortable table, the chosen note on the right, several selected at once. The project's name, or the speech bubble, leads back to the conversation from any view; Settings › About (also in the ☰ menu) shows the versions. It talks to chook in the background, so chook keeps all of its protection. See [gui/README.md](gui/README.md).

## What it does

**Any provider.** OpenAI, Mistral, Gemini, DeepSeek, Groq, xAI, OpenRouter, Ollama, a LiteLLM gateway or your own server, and Claude through Anthropic's own API with your API key (prompt caching and web search included). `/model` picks the model and effort, with prices and context sizes, and chook starts with the model you chose last; the cost and context meter update after every step. Model quirks (gpt-oss, Llama, Mistral) are handled for you, and a tool call sent in a slightly wrong form is put right instead of refused. [docs/providers.md](docs/providers.md)

**Works on your files, safely.** chook reads, searches, edits, moves and deletes files in your project and shows every diff. Five modes, from read-only `plan` to `yolo` (which asks nothing it does not have to), plus rules per path, decide what needs your yes. `/undo` and `/rewind` take changes back in any folder, git or not. Projects can span several folders. [docs/agent.md](docs/agent.md), [docs/permissions.md](docs/permissions.md), [docs/projects.md](docs/projects.md)

**Runs your builds and tests in a sandbox.** Commands can change the project and use your toolchains, but not your keys or personal files; they get secure web connections (HTTPS) only, or none if you say so. Landlock on Linux, an AppContainer on Windows. [docs/commands.md](docs/commands.md)

**Helper agents and workspaces.** In a git project chook leads a team: it plans, hands parts of the work to helpers that each work in their own copy of the project, answers their questions, keeps a shared board of decisions, reviews their work and merges it with your yes. Stop halts the assistant and its helpers at once; what they changed stays in their copies. Watch them live, talk to them, and see what their copies take on disk. A helper's copy is deleted as soon as nothing in it is needed any more, and folders you added read-only are shared with the helpers instead of copied. [docs/subagents.md](docs/subagents.md), [docs/workspaces.md](docs/workspaces.md)

**A task list.** For a job of several steps chook writes a short plan and ticks it off as it goes.

**Help with chook itself.** Ask the model "how do I add a folder?" or "where is the config file?": it looks the answer up in chook's documentation, which comes with chook, and answers with the command or menu for your computer. Without the model and offline: `/help add a folder` in the chat, `chook help "add a folder"` in a shell. [docs/usage.md](docs/usage.md#help-about-chook)

**Memory.** `CHOOK.md` instruction files (and the `AGENTS.md`, `CLAUDE.md`, `GEMINI.md` and Copilot files a project already has), plus facts and reminders the model keeps between conversations. It saves what you ask it to keep and finds it again in other words or another language. All of it stays on your computer. [docs/memory.md](docs/memory.md)

**Steering.** Type while chook works: your message goes to the assistant after its current step, so you can correct course without stopping it. Up or Esc takes a queued message back. [docs/tui.md](docs/tui.md)

**Slash commands.** `/` opens a menu of all commands with descriptions and their choices (`/model`, `/mode`, `/resume`, `/workspaces`, `/memory`, `/undo`, ...). Your own prompts become commands too, and skills load when a task calls for them. [docs/custom-commands.md](docs/custom-commands.md)

**Long sessions.** When the context fills up, chook summarizes the older part and keeps everything it took out searchable; long jobs go on for hundreds of steps, and chook notices when the model goes in circles. [docs/context.md](docs/context.md)

**And more.** Web pages and search ([docs/web.md](docs/web.md)), pictures, PDFs, Word, Excel and PowerPoint files, and large documents ([docs/documents.md](docs/documents.md)), MCP tool servers ([docs/mcp.md](docs/mcp.md)), hooks ([docs/hooks.md](docs/hooks.md)), JSON output for scripts and CI ([docs/scripting.md](docs/scripting.md)), and `chook serve --stdio` for programs that drive it ([docs/protocol.md](docs/protocol.md)).

## Documentation

- [docs/usage.md](docs/usage.md): the full guide: the chat and its keys, files, helpers, memory, settings, troubleshooting; chook also answers questions about itself (`/help QUESTION`, `chook help "QUESTION"`, or just ask the model)
- [docs/install.md](docs/install.md) and [docs/updates.md](docs/updates.md): installing, checking downloads, updates
- [docs/tui.md](docs/tui.md): the terminal screen, its keys and the mouse
- [docs/desktop-app.md](docs/desktop-app.md): where everything is in the desktop app; [gui/README.md](gui/README.md): how it works and is built
- [docs/windows.md](docs/windows.md): what differs on Windows
- [docs/themes.md](docs/themes.md), [docs/effort.md](docs/effort.md), [docs/evals.md](docs/evals.md), [docs/architecture.md](docs/architecture.md)
- [CHANGELOG.md](CHANGELOG.md): what is new

## License

MIT, see [LICENSE](LICENSE).
