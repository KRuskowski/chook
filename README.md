<img src="packaging/icons/png/chook-128.png" alt="chook icon: a chicken" width="96" align="right">

# chook

An AI assistant that works on your files, in a window or in the terminal, with any OpenAI-compatible API and with Claude.

<p align="center"><img src="docs/assets/gui-demo.gif" alt="chook-gui in action: opening a project, a question typed while the chick pecks and answered with formatted text and a highlighted code block, a change approved on a card in the conversation with compact buttons that show their keys, a helper agent starting and the sidebar coming out with it, the helper watched live from its sidebar entry and its merge reviewed there, a workspace of an earlier conversation with its files, a second session opened in a new tab whose question pops up while the first tab is on show, answered there and the tab closed, and a parting chicken fact" width="840"></p>

<p align="center"><img src="docs/assets/demo.gif" alt="chook in the terminal: a streamed answer with a code block, fixing a failing test after a look at the diff, a helper agent pecking away in the helper panel and answering a message, merging its work from /workspaces, the model remembering a preference, and a chicken fact" width="840"></p>

## Highlights

- **Any provider.** OpenAI, Mistral, Gemini, DeepSeek, Groq, xAI, OpenRouter, Ollama, a LiteLLM gateway or your own server, and Claude through Anthropic's own API with prompt caching. See [docs/providers.md](docs/providers.md).
- **Works on your files, safely.** It reads, searches and edits the folder you start it in and shows every diff. Five modes, from read-only `plan` to `yolo`, plus rules per path decide what needs your yes. The operating system locks it into the folder: Landlock on Linux, an AppContainer on Windows. See [docs/agent.md](docs/agent.md) and [docs/permissions.md](docs/permissions.md).
- **Undo and rewind.** Before chook changes a file it keeps what the file was, in any folder, git or not: `/undo` takes back the last question's changes, `/rewind` goes back to before any question, the files, the conversation or both. It never overwrites what you changed yourself in the meantime without asking. See [docs/agent.md](docs/agent.md#undoing-changes-checkpoints).
- **Projects of several folders.** `chook -P shop` opens a saved project of folders that lie anywhere, `--add-dir` adds one for a session; each is reached under its name, can be read-only and brings its own instructions and repository. See [docs/projects.md](docs/projects.md).
- **Runs your builds and tests.** The model runs commands to build, test and check its own work, in a sandbox of their own: the project and your toolchains, no network unless you say so. Rules such as `allow = ["run:cargo test*"]` decide what runs without asking. See [docs/commands.md](docs/commands.md).
- **Helper agents.** The model acts as an orchestrator: it plans, hands the work to helpers, each in its own copy of the project (also across several repositories), answers their questions, shares decisions on a team board and reviews what they did. Watch them live, talk to them, then merge or drop their work. See [docs/subagents.md](docs/subagents.md) and [docs/workspaces.md](docs/workspaces.md).
- **Memory.** `CHOOK.md` instruction files (and the `AGENTS.md`, `CLAUDE.md`, `GEMINI.md` and Copilot files a project may already have) plus facts the model remembers between conversations, all kept on your computer. See [docs/memory.md](docs/memory.md).
- **Long sessions.** A meter shows how full the model's context window is. When it fills up, chook summarizes the older part and keeps everything it took out searchable on your computer, so details come back when they are needed. See [docs/context.md](docs/context.md).
- **MCP servers.** Model Context Protocol tool servers (GitHub, an issue tracker, a database) from your config, or from a project's `.mcp.json` once you approve them; the same permission rules apply, and on Linux each runs in a sandbox. See [docs/mcp.md](docs/mcp.md).
- **Web pages and search.** The model reads the pages you name or it finds, cut down to their content, and searches the web (Claude's own search, or SearXNG, Brave or Tavily). Each new site asks you first, and pages on your own computer or in your private network are not read unless you allow it. See [docs/web.md](docs/web.md).
- **Images, PDFs and files.** Attach screenshots, photos, PDFs and text files (`-a`, `@path`, `/screenshot`, or drop and paste them in the desktop app); the model also looks at the images in your project. Images are scaled down and sent without their metadata; large documents are indexed on your computer and searched instead of sent whole. See [docs/agent.md](docs/agent.md#images-pdfs-and-files) and [docs/documents.md](docs/documents.md).
- **A full-screen terminal app.** Tabs for the chat, the helper agents, the memory, the workspaces, the task list, the team board and the changed files; a conversation pane with its own scrollback and search; the mouse everywhere (click tabs, rows and buttons, drag to copy). `--inline` keeps the chat below your shell's output instead. See [docs/tui.md](docs/tui.md).
- **A desktop app and a terminal app.** The same engine behind both: saved conversations to resume, `/model` with effort levels and prices, Ctrl+G for your editor, colour themes, signed updates that install themselves, and a chicken fact at every start.
- **Hooks, custom commands and skills.** Commands of yours that run on events (format what the model wrote, refuse a call, add context), in the commands' sandbox; a project's run only once you approve them. Prompts kept as Markdown files become `/commands` (Claude Code's `.claude/commands` too), and skills the model loads when a task calls for them. See [docs/hooks.md](docs/hooks.md) and [docs/custom-commands.md](docs/custom-commands.md).
- **Scriptable.** `git diff | chook "review this"` works from the shell; `--output json` or `stream-json` for scripts and CI, with exit codes, `--max-turns` and `--max-cost` ([docs/scripting.md](docs/scripting.md)). `chook serve --stdio` lets other programs drive it ([docs/protocol.md](docs/protocol.md)).

## Install

Download from the [releases page](https://github.com/KRuskowski/chook/releases):

- **Windows:** `chook-<version>-x86_64.msi`. No administrator rights needed. It adds **chook** (terminal) and **chook desktop** (window) to the Start menu, and keeps itself up to date.
- **Debian and Ubuntu:** from chook's apt repository, so that `apt upgrade` updates it (the four setup lines are in the [install guide](docs/install.md#debian-and-ubuntu)), or the downloaded packages:

  ```sh
  sudo apt install ./chook_0.1.0-1_amd64.deb ./chook-gui_0.1.0-1_amd64.deb
  ```

- **Any Linux:** `chook-<version>-x86_64.AppImage`, one file with chook and the desktop app that keeps itself up to date (`aarch64` for ARM64). For scripts and servers, `chook-<version>-x86_64-linux.tar.gz` is a single static binary.
- **With Cargo** (also macOS): `cargo install --git https://github.com/KRuskowski/chook chook`

`chook update` installs a new version; updates are checked against chook's release signature first ([docs/updates.md](docs/updates.md)). Checksums, silent installs, zips and building from source are covered in [docs/install.md](docs/install.md).

## Quick start

```sh
chook --login                         # pick a provider, paste its API key
chook                                 # chat, working on the files of this folder
chook "what does HTTP status 418 mean?"
git diff | chook "write a commit message for this"
chook-gui ~/projects/app              # the same in a window
```

In the chat, Shift+Tab switches the mode, `/model` picks the model and effort, `/resume` brings back an earlier conversation, and `/help` lists the rest.

## The desktop app

chook-gui starts chook in the project folder you choose and talks to it in the background. chook keeps its protection, and the app itself never touches your files. Its keys, screens and how it is built are in [gui/README.md](gui/README.md).

## More

- [docs/usage.md](docs/usage.md): the full guide, covering the chat and its keys, working with files, helpers, memory, settings, environment variables and troubleshooting
- [docs/tui.md](docs/tui.md): the terminal screen (full screen or inline), all its keys and the mouse
- [docs/context.md](docs/context.md): long conversations: the context meter, compaction and the conversation's archive
- [docs/mcp.md](docs/mcp.md): MCP servers, their approval and their sandbox
- [docs/web.md](docs/web.md): reading web pages and searching the web, and what leaves your computer
- [docs/hooks.md](docs/hooks.md): hooks, what they can and cannot do
- [docs/custom-commands.md](docs/custom-commands.md): custom slash commands and skills
- [docs/scripting.md](docs/scripting.md): JSON output, exit codes and limits for scripts and CI
- [docs/windows.md](docs/windows.md): what differs on Windows
- [docs/updates.md](docs/updates.md): how chook tells you about new versions, what it sends, and the plans for updating
- [docs/evals.md](docs/evals.md): measuring with real models whether they use the memory and helpers where it helps
- [docs/themes.md](docs/themes.md), [docs/effort.md](docs/effort.md), [docs/architecture.md](docs/architecture.md)
- [CHANGELOG.md](CHANGELOG.md)

## License

MIT, see [LICENSE](LICENSE).
