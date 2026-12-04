# The desktop app

chook's desktop app (`chook-gui`) shows chook in a window: the conversation as cards, approvals with the exact change, the model, effort and mode on the status line, and memory, instructions and helpers in views of their own. It starts chook in the folder you choose, and chook stays locked in that folder as it is in the terminal. This page says where each thing is in the app; the terminal chat is in [tui.md](tui.md).

## Opening a folder (the start screen)

Without a folder the app opens on its start screen. **Open folder…** (<kbd>Ctrl+O</kbd> on this screen) opens your system's folder dialog; or type a path in the path field (<kbd>Tab</kbd> completes it) and press **Open**. Without a folder dialog on your desktop, the path field does the job. `chook-gui ~/projects/app` opens a folder directly. With several providers, the **Provider** row picks the one the next folder starts with. In a session, **≡ › Open folder…** (<kbd>Ctrl+Shift+O</kbd>) opens a folder in a new tab.

## Recent folders and saved projects

The start screen lists **Open a project** (saved projects) and **Recent folders** (the last 10); a click opens one. A new tab (<kbd>Ctrl+T</kbd>) shows the same screen plus **<folder> again** and **Resume a conversation in <folder>**.

## Creating a new project

On the start screen, **New project…** picks the first folder and shows the card **A new project**. Add more with **Add folder…** (or type a path and press **Add to project**); each folder has a **Read & write** / **Read only** button and an **×**. Name it and press **Create**, or **Open without saving**. See [projects.md](projects.md).

## Adding a folder to the project

Click the **folder icon** in the header (it shows the number of folders when there are several) or type `/folders`. The **Folders** popover lists each folder as **read & write** or **read only**. To add one, type its path (or use the folder-open button), switch on **Read only** if chook should not change it, and press **Add**. **×** removes a folder (the folder a single-folder session started in stays). chook restarts with the new folders and the conversation goes on; in a saved project the change is saved. The sandbox popover's **Add a folder…** leads here too.

## Tabs: several sessions in one window

<kbd>Ctrl+T</kbd> new tab, <kbd>Ctrl+W</kbd> close it (asks only while work runs), <kbd>Ctrl+Tab</kbd> / <kbd>Ctrl+Shift+Tab</kbd> switch. A background tab keeps working; when it asks something, a notification with **Show** appears.

## Opening Settings

The **gear** on the start screen, **≡ › Settings**, or <kbd>Ctrl+,</kbd> (also before a folder is open). Sections are on the left; **Search settings** finds a setting in any section; <kbd>Esc</kbd> clears the search, then closes. Changes are saved at once and apply to new sessions; effort, mode and orchestration also to the session on show. chook's settings go into chook's config file with your comments kept.

## Setting up a provider and key

**Settings › Providers & keys** lists your providers with address, model, where the key comes from (never the key) and a status: **works · 19 models**, **no key**, **key rejected**, **unreachable**, **not checked yet**. Click a provider's **circle** to make it the default. **Edit** changes address, model or key (**New key…**), **Check** tries the key and lists the models, **Remove** deletes it after one question. **Add a provider** offers **Your own server or gateway** (OpenAI-compatible; a local one needs no key) or a service chook knows, which asks only for the key. **Paste** the key (shown as dots); **Check and add** tries it and keeps it in your keyring or a file only you can read. For Anthropic, **Use my ant sign-in** works instead of a key. The start screen's **Set up a provider** button leads here. See [providers.md](providers.md).

## Choosing the default model, effort and mode

**Settings › Model defaults**: **Default model** (type and **Save**; empty uses the provider's default), **Effort** (model's own, low, medium, high, xhigh, max) and **Mode** (chat, plan, ask, auto-edit, yolo; see [permissions.md](permissions.md)). For the running session only, use the status line.

## Changing the theme

**Settings › Appearance › Theme**: **chook** (default), **dark** or **high contrast**.

## Changing the font size (zoom)

**Settings › Appearance** has three sizes. **Text size** zooms the whole window, 67 % to 200 %; anywhere, <kbd>Ctrl+=</kbd> (<kbd>Ctrl++</kbd>) / <kbd>Ctrl+-</kbd> / <kbd>Ctrl+0</kbd> zoom in, out and reset, as does Ctrl with the mouse wheel. **Code and editor font size** sets code in answers, command output, changes and the editors. **Conversation text size** sets messages and answers. With the keyboard, <kbd>Tab</kbd> moves between the size rows, <kbd>←</kbd> <kbd>→</kbd> change, <kbd>Backspace</kbd> resets.

## Turning off animations (reduced motion)

**Settings › Appearance › Reduced motion**: nothing slides, fades or pecks. `chook-gui --reduced-motion` or `GLOOMY_REDUCED_MOTION=1` does the same.

## Tab bar and sidebar

**Settings › Appearance › Tab bar**: **with several** sessions, **always**, or **never** (one session only); also in the **≡** menu. **Settings › Appearance › Sidebar** shows or hides chook and its helpers on the right, as do <kbd>Ctrl+B</kbd>, the panel button in the header and **≡ › Show the sidebar**; it comes out by itself for the first helper, and its left edge drags to resize. Line numbers and wrapping in the editors are the **Line numbers** and **Wrap** buttons in the editor.

## Behaviour: helpers, rounds, memory, web, compacting, updates, history

**Settings › Behaviour**: **Orchestrate helpers** and **Helpers at once** ([subagents.md](subagents.md)); **Tool rounds per question** (then a card asks **Keep going** or **Stop and sum up**); **Memory** and **Find notes by meaning** ([memory.md](memory.md)); **Web lookup** and **Web search** ([web.md](web.md)); **Compact long conversations** and **Compact at** ([context.md](context.md)); **Search earlier conversations** (off, this project, all); **Look for updates** and **Install updates**.

## Commands: network, time limits, git

**Settings › Commands**: **Commands** (may the model run commands at all), **Network** (off, listed, HTTPS, everything), **Commands with HTTPS**, **Protect git hooks and settings**, **Time limit**, **Longest time limit**, **Background commands**. See [commands.md](commands.md).

## Instructions & tools

**Settings › Instructions & tools**: **Open Instructions**, **Open the menu** (MCP servers, hooks and custom commands live in the **≡** menu), and **Config file**, which shows the path of chook's config file for everything else.

## Choosing the model

Click the model at the left of the status line or the chip icon in the header, press <kbd>Ctrl+M</kbd>, or type `/model`. Type to narrow the list; models are grouped by family, each provider in a group of its own. A model of another provider switches the session to it and the conversation goes on. <kbd>←</kbd> <kbd>→</kbd> change effort, <kbd>Enter</kbd> applies. **Add a key…** on a provider opens Settings.

## What the status line shows

Under the message field, left to right: the **model**; the **effort** (click for the meter, or `/effort`); the **mode** (click, <kbd>Shift+Tab</kbd> or `/mode`; **· this session** means new sessions start in another mode, and the popover offers **Use … for new sessions too**); the **context meter**; the last answer's tokens; the session's cost; the key's budget; working **helpers**; large or stale workspaces; the **notes** count (opens Memory); and the **sandbox** chip. Hover a piece to see what it means.

## Context meter and compacting now

Click the context meter or type `/context`: the **Context** popover shows tokens used of the window, what fills it, when it compacts by itself, and **Compact now** (<kbd>Enter</kbd>).

## What the sandbox popover shows

Click **sandboxed** (or **no sandbox**) in the status line. It says how commands are confined on this system, which **Folders** can be changed or only read, the **Network for commands** (off, listed commands only, HTTPS, everything), commands with HTTPS, **Protect git's hooks and settings**, time limits and warnings. Changes hold for the running session; **Use for new sessions** keeps them. The chip reads `sandboxed · HTTPS`, `sandboxed · offline`, `sandboxed · listed only`, `sandboxed · open network` or `no sandbox`. See [permissions.md](permissions.md).

## Answering an approval card

A card in the conversation shows the diff or command. Buttons and keys: **Yes** <kbd>Y</kbd> (once), **Session** <kbd>S</kbd> (every such call this session), **Always** <kbd>P</kbd> (a permanent rule, confirmed with **Add the rule**), **No** <kbd>N</kbd>, **Deny** <kbd>D</kbd> (no, with a reason for the model typed in the card). Only the answers chook offers for that question show. With several ways to say yes, <kbd>1</kbd>–<kbd>9</kbd> pick one. For a helper, **Its session** is the widest yes. <kbd>Esc</kbd> stops the answer.

## Saved conversations

The **history icon** in the header, <kbd>Ctrl+O</kbd> in a session, `/resume` or `/sessions` open **Conversations**: search, <kbd>Enter</kbd> or **Resume**, <kbd>Tab</kbd> or **Rename** for the current one, **New**. <kbd>Ctrl+N</kbd>, the pen icon or `/clear` start a new conversation; the old one stays saved. <kbd>↑</kbd> <kbd>↓</kbd> in the message field recall what you sent.

## Rewinding and undoing changes

**≡ › Rewind…** lists the questions with the files each changed: **Files and conversation**, **Files only** or **Conversation only**. On your message card, **Undo changes** takes back what that question changed.

## Slash commands and /help

`/` at the start of the message field lists commands: those the app runs (`/model`, `/effort`, `/mode`, `/context`, `/usage` or `/cost`, `/clear`, `/resume`, `/sessions`, `/memory`, `/board`, `/instructions`, `/documents`, `/folders`, `/workspaces`, `/help`, `/version` or `/about`) and your custom commands ([custom-commands.md](custom-commands.md)). <kbd>↑</kbd> <kbd>↓</kbd> choose, <kbd>Tab</kbd> or <kbd>Enter</kbd> run. In the app `/help` opens this list; for a question about chook itself ("how do I add a folder?", "where is the config file?"), ask the model in the conversation: it looks the answer up in chook's documentation, with this computer's real paths, in every mode. The documentation search of `/help QUESTION` works in the terminal chat and as `chook help QUESTION` in a shell. Terminal-only commands are never sent to the model; a note says so. `//` or a leading space sends text starting with a slash.

## Attaching files and screenshots

Beside the message field, the **paperclip** attaches images, PDFs and text, the **camera** takes a screenshot (your desktop asks what). Dropping files on the window or <kbd>Ctrl+V</kbd> works too. Chips with **×** show what goes with the next message. Large files become searchable documents. Click a picture to see it large.

## The memory screen

<kbd>Ctrl+Shift+M</kbd>, the **brain icon**, the **notes** count, **≡ › Memory** or `/memory`. It takes the conversation's place: **LAYERS** and filters on the left, notes as a table, the note on show on the right, search on top. Drag notes to another layer, or use **Wider** / **Narrower**; **New note**, **Edit**, **Forget**; **Graph** shows the links. <kbd>Esc</kbd> goes back. See [memory.md](memory.md).

## The Instructions panel (CHOOK.md)

<kbd>Ctrl+Shift+I</kbd>, **≡ › Instructions**, **Tell chook how you like to work** on a new session, or `/instructions`. Edits **Everywhere (you)**, **This project**, folders' files and other tools' files (`AGENTS.md`, `CLAUDE.md`). <kbd>Ctrl+S</kbd> saves, <kbd>Ctrl+P</kbd> toggles **Preview**, **Revert** drops unsaved text, **Write CHOOK.md with chook** / **Improve with chook** drafts it. If changed elsewhere: **Reload theirs** or **Overwrite with mine**.

## The Documents panel

`/documents`, or the **book icon** on the memory screen or by an indexed attachment: the large files the model searches, with **Keep for project**, **Everywhere** and **Delete**. See [documents.md](documents.md).

## Helpers, the sidebar and workspaces

The sidebar (<kbd>Ctrl+B</kbd>) lists **Agents**: chook and its helpers with state, tokens, cost and time; a mark means one waits for you. Click one or press <kbd>Ctrl+1</kbd>–<kbd>Ctrl+9</kbd>. A helper's view has **Cancel**, **Merge**, **Drop** and a rename pencil. **WORKSPACES** below (<kbd>Ctrl+Shift+W</kbd>, `/workspaces`) lists helper workspaces with **Resume**, **Merge**, **Drop**. The **Team board** (<kbd>Ctrl+Shift+B</kbd>, `/board`) shows what helpers posted. Click the project name top left, or <kbd>Esc</kbd>, to return. See [subagents.md](subagents.md), [workspaces.md](workspaces.md).

## MCP servers, hooks and custom commands

In the **≡** menu of a running session: **Switch on/off MCP …**, **Restart MCP …** or **Approve MCP …** per server; **Approve hook …** for project hooks; **Orchestrate helpers**; and custom commands, which a click puts in the message field. See [mcp.md](mcp.md), [hooks.md](hooks.md).

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| <kbd>Enter</kbd> / <kbd>Shift+Enter</kbd> | Send / new line |
| <kbd>Esc</kbd> | Stop the answer and helpers; close a popover or view |
| <kbd>Ctrl+M</kbd> / <kbd>Shift+Tab</kbd> | Model picker / next mode |
| <kbd>Ctrl+O</kbd> | Saved conversations (start screen: open folder) |
| <kbd>Ctrl+N</kbd> | New conversation |
| <kbd>Ctrl+T</kbd> / <kbd>Ctrl+W</kbd> / <kbd>Ctrl+Tab</kbd> | New / close / next tab |
| <kbd>Ctrl+Shift+O</kbd> | Open folder in a new tab |
| <kbd>Ctrl+,</kbd> | Settings |
| <kbd>Ctrl+=</kbd> / <kbd>Ctrl+-</kbd> / <kbd>Ctrl+0</kbd> | Zoom in / out / reset |
| <kbd>Ctrl+B</kbd>, <kbd>Ctrl+1</kbd>–<kbd>9</kbd> | Sidebar, show entry 1–9 |
| <kbd>Ctrl+Shift+M</kbd> / <kbd>I</kbd> / <kbd>B</kbd> / <kbd>W</kbd> | Memory / Instructions / Team board / Workspaces |
| <kbd>Ctrl+G</kbd> | Write the message in the editor (<kbd>Ctrl+Enter</kbd> sends) |
| <kbd>Ctrl+E</kbd> / <kbd>Ctrl+Shift+E</kbd> | Editor tabs / editor in the conversation's place |
| <kbd>Y</kbd> <kbd>S</kbd> <kbd>P</kbd> <kbd>N</kbd> <kbd>D</kbd> | Approval answers |

## Version, About and updates

**Settings › About chook**, **≡ › About chook**, the version line at the foot of the start screen, or `/version`. Shows the app's and chook's versions (warns if they differ), the build, how chook was installed, chook's config file and data folder, **Check for updates**, **Release page**, links and **Copy details** for bug reports. Automatic updates: **Settings › Behaviour**; see [updates.md](updates.md).

## Where the app keeps its settings and logs

| | Linux | Windows |
| --- | --- | --- |
| App settings (Appearance, editor options) | `~/.config/chook-gui/settings.toml` | `%APPDATA%\chook-gui\settings.toml` |
| Recent folders | `~/.config/chook-gui/recent` | `%APPDATA%\chook-gui\recent` |
| Logs of chook's starts (20 newest) | `~/.local/share/chook-gui/logs/` | `%LOCALAPPDATA%\chook-gui\logs\` |
| chook's config file | `~/.config/chook/config.toml` | `%APPDATA%\chook\config.toml` |
| chook's data folder | `~/.local/share/chook/` | `%APPDATA%\chook\` |

On Linux `$XDG_CONFIG_HOME` / `$XDG_DATA_HOME` move these; `CHOOK_CONFIG` and `CHOOK_DATA_DIR` move chook's own. All Settings except Appearance go into chook's config file.

## When the app cannot start chook

While chook starts, the app counts the seconds; after a few it offers **Keep waiting** or **Cancel** (it never gives up by itself). If chook does not start or stops, the window shows **chook did not start** or **chook stopped**, the reason, chook's last messages, and **Try again**, **Choose a folder**, **Open Settings** and **Open log** (the log's path below). A missing provider or model is fixed right there (for a model: pick one, **Use and remember**). A background tab whose chook stops says so in a notification.
