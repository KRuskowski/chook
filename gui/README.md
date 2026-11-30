# chook-gui

The desktop app for chook. It shows the conversation as cards with formatted answers and coloured code, asks before changes on a card in the conversation with the diff, shows the model's commands as cards with their output as it comes (a coloured chip with how they ended, folded to their last lines, a Stop button while they run), picks models, effort and mode right on the status line, lists chook and its helper agents in a sidebar on the right (as Claude Code does) together with the project's helper workspaces, keeps several sessions open in tabs, resumes saved conversations, manages what chook remembers in a view of its own (the knowledge layers side by side, drag and drop between them, a live search, a graph of the links) and edits your standing instructions (`CHOOK.md`) in a panel beside the conversation. Choices are made in place: popovers next to what opened them, cards and panels instead of dialogs; only deleting a helper's workspace, closing a tab that still works and rewinding (which puts files back) ask in a dialog. Icons ([Lucide](https://lucide.dev), through gloomy) mark the buttons, tools, states and status, keys show as keycaps (<kbd>Y</kbd>, <kbd>Ctrl+T</kbd>), and things move a little: Send turns into Stop, cards slide in, the chick pecks while chook works, a working helper's entry pulses. `--reduced-motion` (or `GLOOMY_REDUCED_MOTION=1`) keeps everything still.

<p align="center"><img src="../docs/assets/gui-demo.gif" alt="chook-gui in action: opening a project, a question typed while the chick pecks and answered with formatted text and a highlighted code block, a change approved on a card in the conversation with compact buttons that show their keys, a helper agent starting and the sidebar coming out with it, the helper watched live from its sidebar entry and its merge reviewed there, a workspace of an earlier conversation with its files, a second session opened in a new tab whose question pops up while the first tab is on show, answered there and the tab closed, and a parting chicken fact" width="840"></p>

The animation is recorded from the app itself against a scripted chook (`scripts/demo/record-gui.sh`, see [scripts/demo/README.md](../scripts/demo/README.md#the-desktop-apps-gif)).

## How it works

chook-gui is a separate program. For each session (tab) it starts `chook serve --stdio` in that session's project folder and talks to it in JSON-RPC 2.0, one message per line (see [docs/protocol.md](../docs/protocol.md)). The engine locks itself into the folder with Landlock before it reads anything; chook-gui, which needs the GPU and the display and therefore cannot be locked, has no file tools at all. Everything that touches the project goes through the protocol. The only files chook-gui writes itself (project definitions are written by `chook project`) are in `chook-gui/` in the user's config folder (not chook's own config folder): `recent`, the recently opened folders, and `settings.toml`, its settings:

```toml
tabs = "auto"        # the tab bar: "auto" (with several sessions), "always" or "never"
sidebar = "hidden"   # "shown" or "hidden"; it shows itself for the first helper anyway
sidebar_width = 300  # dragged at its left edge
theme = "psychotropic"  # or "dark", "high-contrast"
reduced_motion = false  # true: nothing slides, fades or pecks
```

Besides, each `chook serve` writes its stderr to a log file in `chook-gui/logs/` in the user's local data folder (the 20 newest are kept), so that why chook stopped can still be read; chook's own settings are written by `chook config` (see Settings below).

```
chook-gui (gloomy, wgpu, winit)          chook serve --stdio (locked), one per tab
  session  <- reader thread <- stdout  <-  events, responses
  session  -> outbox        -> stdin   ->  requests
```

The session on show lives in the app's fields; the others are parked (`src/app/sessions.rs`) and keep taking in what their engines send, so a background tab keeps working and its questions are announced.

| Path | What it holds |
| --- | --- |
| `src/model.rs` | The state machine: protocol lines in, state and requests out. No window, no process, tested with scripted lines. |
| `src/transcript.rs` | A conversation as cards (user, answer, reasoning, tool lines, commands, changes, approvals), built from events. A command's card takes the place of its `run_command` line and fills from `command_output` events. A web call's line keeps what `web_fetched` or `web_searched` reported. |
| `src/app.rs` | Widget trees, keyboard, mouse and actions on top of the model, still without a window. |
| `src/app/sessions.rs` | Several sessions in one window: parking the ones not on show, their tabs, closing, announcing their questions. |
| `src/view.rs`, `src/ui.rs` | The screens, popovers, cards, panels and a workspace's view, and the gloomy widgets. |
| `src/model/rewind.rs`, `src/view/rewind.rs` | The Rewind dialog and the "Undo changes" of a question: `session/checkpoints`, `session/rewind`, and `/init` of the Instructions panel. |
| `src/model/instructions.rs`, `src/view/instructions.rs`, `src/app/instructions.rs` | The Instructions panel: its state and requests, its widgets, its keys and clicks. |
| `src/model/memory.rs`, `src/view/memory.rs`, `src/app/memory.rs` | The memory view: its state and the `memory/*` requests, its columns, cards, pane and graph, its keys, clicks and drags. |
| `src/memgraph.rs` | The force layout of the memory's link graph, settling a few steps per frame. |
| `src/attach.rs`, `src/app/attach.rs`, `src/view/attach.rs` | Attachments: the drafts for the next message and their chips, paste and drop, the pictures of the conversation and the lightbox. The glue (`main.rs`) runs the file picker (`rfd`) and `chook __screenshot` on threads of their own. |
| `src/app/editor.rs`, `src/view/editor.rs` | The larger editor of Ctrl+G. |
| `src/view/sidebar.rs` | The sidebar: agents and workspaces with their state, activity, tokens, cost and time, hover actions and the dragged edge. |
| `src/motion.rs` | The pecking chick, the shimmer and the timings of the animations (gloomy's `Animator` runs them). |
| `src/highlight.rs` | Code blocks through syntect with chook's psychotropic theme (`../themes/psychotropic.tmTheme`), diffs by line. |
| `src/rpc.rs` | The child process and its reader threads. |
| `src/hub.rs` | One child process per session: starts and stops them, moves lines and requests (the window and the end-to-end tests use it). |
| `src/start.rs` | Command line, finding `chook`, recent folders, the settings file. |
| `src/projects.rs` | How a session's chook starts (folder, `-P`, `--add-dir`, a restart), the saved projects from `chook project list --json`, the `chook project` commands, path completion. |
| `src/picker.rs`, `src/app/open.rs` | The system's folder and file dialogs behind a `Picker` trait (`rfd`: the desktop portal on Linux, then zenity; IFileOpenDialog on Windows), telling a cancelled dialog from one that could not open; Open folder…, Add folder… and what a chosen folder is for. |
| `src/glue.rs` | The jobs the window runs off its thread: the dialogs, `chook config` and `chook project` commands (one after the other on one thread), behind the `Picker` and `ChookCli` traits so that tests script them. |
| `src/app/settings.rs`, `src/view/settings.rs` | The Settings view: its rows and sections (Commands with the network and the list of commands with HTTPS), `chook config` jobs, the login form with its masked key field, the app's own settings. |
| `src/main.rs` | The window. |

**A question at a limit** ([docs/agent.md](../docs/agent.md#limits-and-loops)): the app asks for `continue_prompts` in `initialize`, so when a question reaches its limit of tool rounds, its cost limit, or the model goes in circles, a card in the conversation asks whether to go on, with **Keep going** (as many rounds again) and **Stop and sum up** (`turn/continue`); once answered, the card says what was chosen.

**Web pages** ([docs/web.md](../docs/web.md)): a `web_fetch` line shows the page's domain as a chip (its name only: chook-gui fetches nothing from the site, no icon either), what was kept of the page, whether it was indexed or came from the cache, and the page's title as a link; a search shows its results as links with their domains. A link opens in the browser only when it is clicked, and only `http` and `https` (`gloomy_core::links::open_url`, run by the glue in `main.rs`). A new site asks with the usual approval card, `fetch?`.

The reader thread calls a `Wake` callback after every line, which `main.rs` wires to gloomy's `GloomyApp::waker`: the window redraws only when something happens (a line from chook, input, an animation, the caret blinking) and sleeps otherwise. Animations ask for frames only while they move; the chick, the shimmer and the pulses step thirty times a second, so a running turn does not redraw at the display's full rate.

**The working line** above the message field shows the chick, a verb and the seconds while chook works. Each part has a slot as wide as its widest form (the chick's poses, the verbs, the seconds), so nothing in the line moves sideways. The motion is calm: the chick pecks once every 0.8 s and rests for half of it, a soft glow glides across the verb in 2.6 s and pauses, and the grain's dots fade in and out one after another (`src/motion.rs`). With reduced motion all of it stands still.

**The splash** (the start of a session, before the first message) sits in the middle of the conversation's area when it fits. In a low window it switches to a compact form: a small chick with the version, the sandbox report in a line or two with **Details** for all of it (and the session's notes), and the keys behind a **?** button (also its tooltip); what fits of the chicken fact and the keys is still shown. When even that is too tall, it scrolls (wheel; it stops at its end). It goes once the first message is sent. The conversation's area clips whatever it holds, so nothing of the splash or the transcript ever draws over the message field, the status line, a side panel or the sidebar.

**The model popover** (<kbd>Ctrl+M</kbd>, or a click on the model in the status line) has a search field that has the keys when it opens: typing narrows the list to models whose name, family or tier has every word. The models are grouped by family (Gemini, Gemma, Llama, gpt-oss, Mistral, Claude, ...) under small headings, the family of the model in use first; models for embeddings are left out (a line under the list says how many). The list takes the height the window has and scrolls with the wheel, ↑↓ and PgUp/PgDn (the highlighted model is kept in view); a line says how many more are below.

**The mode popover** offers "Use … for new sessions too" (it writes `permissions.mode` with `chook config set`; for yolo it warns that new sessions would ask nothing), and the status line says `· this session` when the session's mode is not the one new sessions start in. "Try again" after chook stopped starts it in the mode the session was in.

## Building and running

chook-gui is a Cargo workspace of its own (the repository's root `Cargo.toml` excludes `gui/`), so building the command line program never pulls in wgpu.

```sh
cd gui
cargo build --release
target/release/chook-gui ~/projects/myapp
```

It finds `chook` next to itself, else on `PATH`; `--chook PATH` chooses one. Options after `--` go to `chook serve` (of every session), for example `chook-gui ~/app -- --mode ask`. Without a folder it opens the start screen: **Open folder…** (the system's folder dialog), **New project…**, your saved projects and the recent folders, a path field (<kbd>Tab</kbd> completes) and **Settings** in the corner. When no provider can answer yet (no key anywhere), the start screen says so, with a button to Settings › Providers.

<p align="center"><img src="docs/start.png" alt="The start screen: Open folder… and New project…, the keys for them, the path field, the recent folders, and Settings in the corner" width="720"></p>

**Folder dialogs.** Open folder… (on the start screen, <kbd>Ctrl+O</kbd> there; in the app's menu, <kbd>Ctrl+Shift+O</kbd>, which opens the folder in a new tab, or in the same tab with tabs off), Add folder… of a new project and the folder button of a session's folders list open the system's folder dialog: on Linux the desktop portal's file chooser (GNOME, KDE, and the GTK portal on wlroots desktops; libdbus is opened at run time), else `zenity`; on Windows the system's dialog. The app runs it on a thread of its own. `rfd` answers "nothing chosen" both for a cancel and when no dialog could open; the app listens to what `rfd` logs meanwhile to tell them apart, and when no dialog could open the start screen says why and its path field takes over. A real dialog cannot be tested without a desktop: the tests script the `Picker` trait, and only the build checks the real one (Linux and the Windows cross-build).

**Settings** (the gear on the start screen, the app's menu, <kbd>Ctrl+,</kbd>, with or without a session) replace the screen with a rail of sections and a search box (typing anywhere searches, <kbd>Esc</kbd> clears it, then closes): **Providers & keys** (each provider with its default model and where its key comes from, the default marked; Log in, a new key (the lock), Make default, remove a stored key (×); Add a provider… for any OpenAI-compatible server, without a key for a local one; Claude through the `ant` sign-in), **Model defaults** (model of the default provider, effort, mode), **Appearance** (theme, reduced motion, tab bar, sidebar), **Behaviour** (orchestration, helpers at once, tool rounds per question, memory, finding notes by meaning, web lookup and search, compacting and when, earlier conversations, updates), **Commands** (commands on or off; the network: off, listed commands only, HTTPS (the default) or everything; the commands that get HTTPS with the network off, each with a × and a field to add one; protecting git's hooks and settings; the time limit, the longest one and how many run in the background) and **Instructions & tools** (to the Instructions panel and the app's menu with the MCP servers and hooks, and where the config file is). Each row says what it does in a sentence. The app reads chook's settings with `chook config show --json` and changes them with `chook config set`/`unset` (comments in the file stay, every value is checked first; a refused value shows its reason under the row), one after the other on the glue's job thread, and reads them back. A key is typed or pasted into a field that draws only dots, goes to `chook config login` on its stdin (never on a command line), is tried and kept in the keyring (or a private file) as `chook --login` does; the app keeps no key. Changes apply to new sessions; effort, mode and orchestration also to the session on show (`effort/set`, `mode/set`, `helpers/orchestrate`).

<p align="center"><img src="docs/settings-providers.png" alt="Settings, Providers & keys: the providers with their models and keys, the default marked, the login form for Claude with the key as dots" width="720"></p>

**Starting and stopping.** While a session's chook starts, its view shows for how long; after a few seconds it says that the computer seems busy and offers **Keep waiting** and **Cancel**, and there is no time limit. Nothing of chook runs on the window's thread: the process starts on a thread of its own, requests queue for a writer thread, and the `chook project` and `chook config` commands are jobs (a desktop closes a window that stops answering, which once ended the app with "Connection reset by peer"). When chook does not start or stops, the window stays: the view shows why (the exit status), chook's last lines of stderr, **Try again**, **Choose a folder** and **Open log**; a notification says the same, and for a tab not on show it leads there (the tab is marked too).

**Projects of several folders** ([docs/projects.md](../docs/projects.md)). The start page lists your saved projects (as `chook project list` knows them) above the recent folders; a click opens one (`chook serve -P NAME`). To make a new one, type a folder in the path field (<kbd>Tab</kbd> completes the path) and press "Add to project", repeat for each folder, mark the ones chook may only read, give the project a name and press Create: the app asks chook to save it (`chook project new`) and opens it. "Open without saving" opens the folders for this session only (`--add-dir`). In a session, the folder button in the header (with the number of folders) opens a list of the session's folders with their access and path; folders are added there (optionally read-only) and removed. chook's sandbox cannot widen while it runs, so the app then starts the tab's chook again with the new folders (`folders/add` answers with `CHOOK_RESTART`) and the conversation comes back; in a saved project the change is also saved to the project (`chook project add` or `rm`). The header shows the project's name and its folders. The app never writes a project file itself.

**The sidebar** lists the session's agents (chook itself, then every helper) and the project's helper workspaces, those of earlier conversations too (done, merged, dropped). Each entry shows its state (pulsing while it works), its short name, what it does now, its tokens, cost and time, and a marker while it waits for an answer. A click shows it in the main view: a helper's conversation (watch it, talk to it), or a workspace's view with its repositories and changed files, whose message field gives a finished workspace its next task. Merge, resume, rename, cancel and drop are on the entry (rest the pointer on it, or right-click it) and in the view's header. The sidebar comes out by itself when the first helper starts.

**The task list.** For work of several steps chook keeps a short plan ([docs/agent.md](../docs/agent.md#the-task-list)), which the app shows as a card above the message field: a heading with how many steps are done, then one row per step, the one in progress highlighted, a tick for each one done (it pops in, with a little bounce, when the step is done), a stop sign for a blocked one, and the helper working on a step with its name beside it. A click on the heading folds the card to one line with the current step, and unfolds it again. A long list shows the steps around the current one. A list that is all done goes with your next question. Each helper's view shows that helper's own list. While a helper works on a step of chook's list, its sidebar entry says which (with what it does right now behind it), and chook's entry shows its own current step.

<p align="center"><img src="docs/tasks.png" alt="The task list card above the message field while chook orchestrates two helpers: two steps ticked off, the helpers' steps in progress with their names, the next step open; the sidebar names the step each helper works on" width="720"></p>

**Orchestration.** The app's menu (≡) has "Orchestrate helpers", ticked while chook plans the work and hands it to helpers (the default), as `/orchestrate on|off` does in the terminal ([docs/subagents.md](../docs/subagents.md#the-orchestrator)); it switches for the rest of the session. It shows only in a session that can have helpers.

**Helpers that talk.** A helper may put a question to chook while it works, report a warning or a blocker, and post on the team board ([docs/subagents.md](../docs/subagents.md#questions-reports-and-the-team-board)). In the sidebar, a helper that waits for an answer gets a marker in the warning colour and its question as its line; one that reported a warning or blocker you have not looked at gets a marker in the error colour (showing its view clears it). Its view shows the question as a card: what it asks, chook's note when chook passed the question on to you, and the suggested answers as buttons; the message field answers it too while it waits. Warnings, blockers and questions passed on to you also pop up as notifications. Under the agents, the sidebar shows the newest entries of the team board; its button (or a click on an entry) opens the board in the side panel, newest first, each entry with its kind, author, age and files, and for decisions and interfaces a button that keeps it as a note in the project's memory. In the conversation, the helper and team tools have icons of their own: a speech bubble for `message_agent`, a question mark for `ask_orchestrator`, a bell for `report`, a sticky note, an inbox and a star for posting, reading and keeping board entries, an hourglass for `wait_agents`, a list with ticks for `update_tasks`.

**Tabs** are sessions: each has its own folder, its own `chook serve`, conversation, helpers, sidebar and status line. A new tab offers the recent folders, the current folder again, or a saved conversation of it. Background tabs keep working; a tab shows a dot while it works and a mark while it waits, and a question from a tab not on show pops up as a notification with a Show button. The tab bar shows once there are two tabs (`tabs = "auto"`), or always, or never (then no second tab is offered: gloomy's app runs one window); the app's menu (≡, top right) switches it.

**Memory** (the brain button at the top or in the sidebar, the app's menu, <kbd>Ctrl+Shift+M</kbd>) opens what chook remembers in place of the conversation. The knowledge layers stand side by side as columns of cards: the agent's own notes, the workspace, the project (with the helpers' notes under it) and global, each with how many notes it has, how much room they take, when one last changed and how many have a vector for meaning search. A card shows a note's kind, name, importance, its description, its age and, for a reminder, when it comes up. **Drag a card to another column** to keep the note more widely or more narrowly; the columns that take it light up, the card slides into its new place. Tick cards (their box, <kbd>Ctrl</kbd>+click, <kbd>Shift</kbd>+click for a range) to move or forget several at once from the bar that appears. The search box searches as you type: the matching notes stay, best first, with the matched words highlighted and the notes found by meaning marked. Open reminders are chips at the top with a button to mark them done. **Graph** draws how the notes link to each other and to the files they are about (dots in their layer's colour, bigger when more important; files as small squares; links dotted), settling as it is drawn; a click on a dot shows the note. A click on a card shows the note in a pane on the right, where **Edit** changes it in place. On a narrow window the columns that do not fit fold into strips that still take a dropped card. <kbd>Esc</kbd> steps back (the form, the note, the ticks, the search, the view); <kbd>Ctrl+F</kbd> or typing goes to the search, <kbd>↑</kbd> <kbd>↓</kbd> move between notes, <kbd>Del</kbd> forgets (asks first).

**Instructions** (the app's menu, <kbd>Ctrl+Shift+I</kbd>, the button at the top of the memory view, or "Tell chook how you like to work" on the start page) opens a panel beside the conversation with the instruction files that apply to the session: your own for every session ("Everywhere (you)"), the project's `CHOOK.md` ("This project") and the folders' files, each marked as yours or as coming from the repository (shared with everyone who uses it). The file on show is edited in a monospace field; <kbd>Ctrl+P</kbd> shows how it reads as formatted text, <kbd>Ctrl+S</kbd> saves, Revert goes back to the saved file, and a dot in the title and on the file's button marks unsaved changes, which stay when you switch to another file or close the panel. A counter shows the size against the limit of 32 KiB. If the file was changed elsewhere since it was opened, chook does not save over it: the panel says so and offers to reload the other version or to overwrite it with yours. Saved instructions apply from your next message. The app writes nothing itself: `chook serve` saves the project's files and, while it is locked, its supervisor your own (see [docs/memory.md](../docs/memory.md#editing-them)).

**Files and images.** The paperclip left of the message field opens the system's file picker (the desktop portal on Linux, the usual dialog on Windows), and files dropped onto the window (Windows and X11; winit, under gloomy, has no drag and drop on Wayland yet) or pasted with <kbd>Ctrl+V</kbd> (a picture, say a screenshot in the clipboard, or files copied in a file manager) are attached too. The camera button takes a screenshot: the app runs `chook __screenshot`, and your desktop asks what to take (the portal's dialog, `grim` with `slurp`, `maim`, the Windows snipping overlay); if none is there, a notification says so. The files wait as chips above the message field, with a thumbnail, the name, what it is, the size and about how many tokens they cost with the model in use, and a × that removes them; they go with the next message to the main conversation (helpers take text only). The app sends the files' bytes, since the locked `chook serve` cannot read your Downloads folder; chook scales images down and drops their metadata (see [docs/agent.md](../docs/agent.md#images-pdfs-and-files)). If the model does not see images, a dialog asks whether to send the message without them; the model list marks with an eye which models see images. Pictures in the conversation, yours and those the model read with `read_file`, show as thumbnails; a click opens one larger, <kbd>Esc</kbd> or a click closes it.

**Documents.** A large text file or PDF (over about 20,000 tokens of text; for Claude a PDF of more than 100 pages) says "will be indexed" on its chip: chook indexes it on your computer when the message goes, and the model searches it instead of reading it whole, citing pages (see [docs/documents.md](../docs/documents.md)). While it is indexed, a line above the message field shows how far it is; then a notice says what came of it. In the conversation the file's line says "indexed · 492 pages · 795 passages", with a Documents button. The model's searches show as lines like any tool call (`search_document "failed logons"`, `5 passages: p. 66, p. 67`). The **Documents** panel (the book button at the top of the memory view, or the button on an indexed file) lists the documents the model can search here: this conversation's, the project's and those kept for every project, each with its size, passages and whether search by meaning is ready. **Keep for project** lets later conversations in the project search it, **Everywhere** every conversation, and the bin deletes it with its index after a question.

<p align="center"><img src="docs/attachments.png" alt="A question with a screenshot and a text file, the model reading an image of the project, and two files waiting as chips above the message field" width="720"></p>

**Undo and rewind.** Before chook changes a file it keeps what the file was, so what a question changed can be taken back ([docs/agent.md](../docs/agent.md#undoing-changes-checkpoints)). A question whose turn changed files has an **Undo changes** button under it, with how many files; the app's menu has **Rewind…**. Both open the Rewind dialog: the questions of the conversation, newest first, each with the files its turn changed; what to take back (the files and the conversation, the files only, or the conversation only); and what that does to each file (restore, bring back, remove), so nothing happens unseen. A file that something else changed since chook changed it is marked in the warning colour; going back then asks whether to overwrite it too or skip it. Taking the conversation back puts the question into the message field to change and send again. A helper's merge is listed with the git command that reverts it.

<p align="center"><img src="docs/rewind.png" alt="The Rewind dialog over a conversation: the two questions, the first chosen, Files only selected, and the files it puts back, one of them marked as changed by something else since" width="720"></p>

**A `CHOOK.md` from chook.** In the Instructions panel, **Write CHOOK.md with chook** (or **Improve with chook** when the project has one) starts `/init`: the model looks through the project and proposes the file, which comes as an approval card with the diff in the conversation, whatever the mode ([docs/memory.md](../docs/memory.md#a-chookmd-written-by-the-model-init)).

**A larger editor.** <kbd>Ctrl+G</kbd> (or the arrows button next to the message field) opens the message in a large editor, the Instructions panel's kind: a monospace field, <kbd>Ctrl+P</kbd> for how it reads as formatted text. <kbd>Ctrl+S</kbd> puts the text back into the message field, <kbd>Ctrl+Enter</kbd> puts it back and sends it, <kbd>Esc</kbd> closes it and keeps what you wrote there for the next <kbd>Ctrl+G</kbd> (as long as the message field is unchanged).

**Long conversations.** The status line shows how full the model's context window is (`ctx 62%`; `ctx 41k` when chook does not know the model's window), calm at first, khaki from 60 % and coral from 80 %, where chook compacts the conversation by itself. A click opens what fills the window: the system prompt, the instruction files, the memory index, the tools, the summary, the messages, tool outputs, attachments and recalled passages, each with its tokens and a bar, how often the conversation was compacted and how much of it the archive keeps searchable. **Compact now** (or <kbd>Enter</kbd>) has the model summarize the conversation so far and says what it saved, or why there was nothing to compact yet. Where a conversation was summarized, a divider says so ("conversation summarized here · show summary"; a click shows the summary the model now works from), also in resumed conversations; everything before it stays in the transcript. When chook found passages of the summarized part for your question and sent them along, a small line under the question says which ("recalled 2 passages from earlier (#12, #40)"). The model list shows each model's context window next to its price. See [docs/context.md](../docs/context.md).

<p align="center"><img src="docs/context.png" alt="The context popover above the status line: 712k of 1M tokens used, the parts that fill the window with bars, the archive's passages, and Compact now with the line of what it did" width="720"></p>

**MCP servers** ([docs/mcp.md](../docs/mcp.md)) are listed in the app's menu (≡) with what can be done with each: a server of the project's `.mcp.json` that waits for your approval shows "Approve MCP NAME…", which opens a dialog with exactly what it would run and get (the command line, the folder, your environment variables it would receive) before anything starts; a running one can be switched off for the project, an off one on, a failed one restarted. When the session starts with servers waiting for approval, a notification says so. Calls of their tools show as tool cards with a server icon and `server · tool {arguments}`; their questions come on the approval card like every other call. The app keeps the list from `mcp/list` and the `mcp_server` events.

<p align="center"><img src="docs/mcp-approve.png" alt="The app asking whether to run a project's MCP server, with its command line, the environment variable it gets and its access to the project; an MCP tool call in the conversation behind it" width="720"></p>

**Custom commands and hooks.** Typing `/` in the message field lists your [custom commands](../docs/custom-commands.md) above it as you type their name, each with its argument hint, its description and where it comes from (yours, the project's, Claude Code's); <kbd>↑</kbd> <kbd>↓</kbd> choose, <kbd>Tab</kbd> or a click puts `/name ` in the field for its arguments, and <kbd>Enter</kbd> sends it: chook fills in the arguments and applies the command's tools, model and effort for that answer. The app's menu (≡) lists them too. [Hooks](../docs/hooks.md) that run show as tool cards with a lightning icon (`hook \`fmt\` (PostToolUse)`, `ok · 0.2 s`); a project's hooks that wait for approval are in the menu ("Approve hook NAME…"), which shows exactly what the hook would run before it approves it, and a notification says so when the session starts.

<p align="center"><img src="docs/slash.png" alt="Typing /re in the message field: the custom commands /release-notes and /review listed above it with their argument hints, descriptions and where they come from" width="720"></p>

**Resumed conversations** are shown in full: after `session/resume` (or `chook-gui DIR -- -c`) the app asks `session/history` for the stored messages and rebuilds the questions, answers and tool lines.

**Searching conversations**: the conversations popover (the history button in the header, <kbd>Ctrl+O</kbd>) has a search field. Typing filters the list by title and folder; with the conversation history on (`[context] history`, see [docs/context.md](../docs/context.md#searching-earlier-conversations)) it also searches what was said in earlier conversations (`history/search`) and lists the passages under "Said in earlier conversations", each with its conversation's title and message number. ↑↓ and Enter (or a click) resume the conversation. <kbd>Tab</kbd> goes to the field that renames the current conversation and back.

## Packaging

`scripts/release.sh` builds the app's release files next to chook's, through `scripts/package-gui.sh` and `scripts/package-msi.sh`; the release workflow runs the same scripts and tests the packages.

- **Windows installer**: chook's MSI (`chook-<version>-x86_64.msi`) installs `chook-gui.exe` next to `chook.exe` and adds a second Start menu entry, "chook desktop", which starts the app without a console window. `scripts/test-msi.ps1` checks both entries, `chook-gui --version` and that uninstalling removes them.
- **Windows zip** (`chook-gui-<version>-x86_64-windows.zip`): `chook-gui.exe` with `chook.exe` next to it.
- **Linux .deb** (`chook-gui_<version>-1_amd64.deb`), with `packaging/linux/chook-gui.desktop` (icon `chook`, `StartupWMClass=chook-gui`, matching the window's app id). It depends on `chook`, whose package installs the program and the icon, and on the libraries the app opens at run time. `scripts/test-deb.sh` installs it with chook's package in clean Debian and Ubuntu containers.
- **Linux tarball** (`chook-gui-<version>-x86_64-linux.tar.gz`): `chook-gui` with `chook` next to it, the desktop entry and the icon.

How the binaries are built (`scripts/lib.sh`):

- **Linux**: the binary cannot be static like chook's: winit and wgpu open the Wayland/X11 and Vulkan/GL libraries at run time, which musl's static linking does not allow. `cargo zigbuild --target x86_64-unknown-linux-gnu.2.31` links it against glibc 2.31, so it runs on Debian 11, Ubuntu 20.04 and newer; it links only libc, libm, libpthread, libdl and the dynamic loader. `scripts/package-gui.sh` fails when a newer glibc symbol or another linked library shows up. Opened at run time: libxkbcommon and libwayland-client for Wayland; libX11, libX11-xcb, libxcb, libXcursor, libXi and libxkbcommon-x11 for X11; libvulkan or libEGL and the driver behind it. The .deb depends on all of them and recommends Mesa's drivers.
- **Windows**: `cargo zigbuild --target x86_64-pc-windows-gnu`. wgpu's DX12 backend links `d3dcompiler`, and zig's MinGW files have no import library for it; the script makes one from `packaging/windows/chook-gui-d3dcompiler.def` with `zig dlltool` (the DLL, `d3dcompiler_47.dll`, comes with Windows 8.1 and later). `build.rs` embeds the chicken icon (`packaging/windows/chook-gui.rc`) as chook's build does for `chook.exe`; without a resource compiler the build only warns. The window itself gets the icon and the app id `chook-gui` at run time. CI also builds the app with MSVC on Windows.

**gloomy dependency.** gloomy comes from crates.io ([gloomy-core](https://crates.io/crates/gloomy-core), source at https://github.com/KRuskowski/gloomy); raise the version in `Cargo.toml` to take a newer gloomy.

## Keys

| Keys | Action |
| --- | --- |
| <kbd>Enter</kbd> / <kbd>Shift+Enter</kbd> | Send / new line |
| <kbd>Esc</kbd> | Stop the running answer (a waiting approval is answered "stop"); the button next to the message field is a square Stop icon while a turn runs |
| <kbd>Y</kbd> <kbd>S</kbd> <kbd>P</kbd> <kbd>N</kbd> <kbd>D</kbd> | Approval card: yes, yes for the session, always (asks to confirm the rule, in the card), no, deny with a reason (typed in the card). The card's buttons show these keys as keycaps; the card has the keys when it arrives, and after clicking into the message field a click on the card's "answer with the keys" line gives them back |
| <kbd>Y</kbd> <kbd>S</kbd>/<kbd>P</kbd> <kbd>N</kbd> <kbd>D</kbd> for a helper | A helper's question (its entry in the sidebar is marked): p is yes for the helper's session, since a helper cannot add a permanent rule |
| <kbd>1</kbd> to <kbd>9</kbd> | Approval with several ways to say yes (keeping a helper's notes for the project or everywhere): pick one |
| <kbd>Ctrl+M</kbd> | Model popover on the status line: type to narrow it, ↑↓ (PgUp/PgDn) model, the wheel scrolls, ←→ effort, Enter applies; a click on a model takes it |
| Click on effort, mode | The effort meter (click, drag or ←→; each change applies at once) or the modes (↑↓ Enter, or a click) open above the status line |
| <kbd>Shift+Tab</kbd> | Next mode (chat, plan, ask, auto-edit, yolo) |
| <kbd>↑</kbd> <kbd>↓</kbd>, <kbd>Tab</kbd> after `/` | Choose a custom command in the list above the message field, put it in the field |
| <kbd>Tab</kbd> on the start page | Completes the folder typed in the path field |
| <kbd>Ctrl+O</kbd> on the start page | Open folder…: the system's folder dialog |
| <kbd>Ctrl+Shift+O</kbd> | Open folder… in a new tab (the app's menu has it too) |
| <kbd>Ctrl+,</kbd> | Settings, also without a session; <kbd>Esc</kbd> clears the search, then closes them |
| <kbd>Ctrl+O</kbd> / <kbd>Ctrl+N</kbd> | Saved conversations in a popover below the header (search, resume, rename) / new conversation |
| <kbd>Ctrl+Shift+M</kbd> | Memory, in place of the conversation: the layers side by side (drag a card to another one), a live search, the open reminders, the link graph; again closes it |
| <kbd>Ctrl+Shift+I</kbd> | Instructions, in a panel beside the conversation: your `CHOOK.md`, the project's and the folders'; <kbd>Ctrl+S</kbd> saves, <kbd>Ctrl+P</kbd> switches to the preview and back, <kbd>Esc</kbd> closes (unsaved text stays for next time) |
| <kbd>Ctrl+B</kbd> | Show or hide the sidebar (remembered); its left edge is dragged to change its width |
| <kbd>Ctrl+1</kbd> to <kbd>Ctrl+9</kbd>, <kbd>Alt+1</kbd> to <kbd>Alt+9</kbd> | Show entry 1 to 9 of the sidebar (1 is chook itself) |
| <kbd>Ctrl+Shift+W</kbd> | The sidebar with the workspaces, freshly listed |
| <kbd>Ctrl+T</kbd> / <kbd>Ctrl+W</kbd> | New tab / close the tab (asks only while a turn or helpers run in it; its chook stops) |
| <kbd>Ctrl+Tab</kbd>, <kbd>Ctrl+Shift+Tab</kbd>, <kbd>Ctrl+PgDn</kbd>, <kbd>Ctrl+PgUp</kbd> | Next / previous tab; with a single tab, next / previous agent |
| Right click | On a message or code block: Copy, Select all, Copy code block. On a sidebar entry: its actions |
| <kbd>Ctrl+A</kbd>, <kbd>Ctrl+C</kbd> | After clicking into the conversation: select all of it (across messages), copy |

A command card's **Show all** unfolds its whole output (what chook keeps of it: the last 256 KB in the card) and **Stop** ends a running command and everything it started; <kbd>Esc</kbd> stops a command that runs in the foreground together with the answer. A helper's commands are shown in its view and end with the helper.

Hovering a button or a piece of the status line shows what it does, with its keys (the header's and the sidebar's buttons are icons only); the model, effort, mode and notes in the status line also open their popover or panel when clicked. A helper's merge asked for from its view is reviewed on a card there; a question waiting in another view shows a bar above the message field that leads there, and one waiting in another tab a notification with a Show button.

## Tests

```sh
cd gui
cargo fmt --check -p chook-gui
cargo clippy --all-targets --locked -- -D warnings
GLOOMY_SYSTEM_FONTS=0 cargo test --locked
```

CI runs the same on Ubuntu 24.04 with Mesa's software Vulkan driver (`mesa-vulkan-drivers`), and builds the app on Windows.

- Model and transcript tests run scripted JSON-RPC lines through the state machine.
- `tests/snapshots.rs` renders the main screens headlessly on a software adapter (`force_fallback_adapter`; `WGPU_ADAPTER_NAME=llvmpipe` pins one) and compares them with the screenshots in `docs/`. `CHOOK_GUI_BLESS=1` rewrites the images. Without any adapter the snapshots are skipped with a note, unless `CHOOK_GUI_REQUIRE_ADAPTER=1` is set (as in CI): then they fail. One of them checks pixel by pixel that the icons of the Send/Stop button and the header's buttons sit in their middle; others that the splash draws nothing outside the conversation's area at 1512×611, 1100×700, 900×500, 1920×1080, beside the Instructions panel and scrolled in a window too low for it (`CHOOK_GUI_DUMP=folder` writes those renders out to be looked at), that the chick and the verb of the working line keep their place in every frame (with a strip of the frames), and that the icons of the attach, screenshot and editor buttons sit on the middle of the message field.
- `src/app/tests_open.rs` drives the folder dialogs and Settings through the glue's jobs with a scripted `Picker` and a scripted `chook`: choosing, cancelling, no dialog at all (the path field), folders for a project and a session, settings changed and refused, a key typed and pasted that never shows and reaches chook only on stdin.
- `tests/robust.rs` (Unix) plays chook with shell scripts through the hub: a start that takes long (no time limit; keep waiting, cancel), one that ends at once with messages on stderr (the window stays, the log file has them, Try again), and a tab in the background whose chook dies.
- `tests/e2e.rs` builds this repository's `chook` (or takes `CHOOK_BIN`), starts `chook serve --stdio` against a mock provider, sends a message from the composer, answers the approval card with `y` and checks the written file; then it starts a new conversation, resumes the first and checks that it comes back in full, and lists the workspaces (the test folder is no git repository, so it says why there are none). A second test opens two tabs, each with its own `chook serve` in its own folder, through the same hub the window uses: a question arrives in the tab that is not on show, its notification leads there, it is answered, and closing the tab ends its process. A third adds a read-only folder from the header's folder list after a turn: the hub starts chook again with `CHOOK_RESTART`, and the test checks that the conversation and the folders are there; then a new tab puts a project of two folders together on the start page, chook saves it, and the project opens.

No test opens a window.

## Screens

| | |
| --- | --- |
| ![Splash with the sandbox report](docs/splash.png) | ![An approval card in the conversation, its keys as keycaps](docs/approval.png) |
| ![A helper's view, with the sidebar of agents](docs/helper.png) | ![A workspace of an earlier session, from the sidebar](docs/workspaces.png) |
| ![Two sessions in tabs; the other one asks](docs/tabs.png) | ![A new tab: a folder, this one again, or a saved conversation](docs/new-tab.png) |
| ![The app's menu, and a sidebar entry's actions](docs/app-menu.png) | ![A helper asks; its entry is marked](docs/approval-helper.png) |
| ![A helper's question passed on to you; markers and the board in the sidebar](docs/question.png) | ![The team board in the side panel](docs/board.png) |
| ![The model popover](docs/models.png) | ![The effort meter](docs/effort.png) |
| ![The modes](docs/modes.png) | ![Memory: a search, a note found by meaning on show](docs/memory.png) |
| ![Memory: a card dragged to global, another one ticked](docs/memory-drag.png) | ![Memory: how the notes link](docs/memory-graph.png) |
| ![Keeping a helper's notes](docs/approval-choices.png) | ![Start screen](docs/start.png) |
| ![A resumed conversation](docs/resumed.png) | ![Right-click menu on a code block](docs/menu.png) |
| ![Editing a note](docs/memory-edit.png) | ![Merging two repositories, reviewed in the helper's view](docs/merge-repos.png) |
| ![Start screen without a provider: the hint to Settings](docs/start-no-provider.png) | ![No folder dialog on this desktop: the path field takes over](docs/start-no-dialog.png) |
| ![Settings: Providers & keys with a login](docs/settings-providers.png) | ![Settings: no provider can answer yet](docs/settings-no-provider.png) |
| ![Settings: model defaults](docs/settings-model.png) | ![Settings: appearance](docs/settings-appearance.png) |
| ![Settings: behaviour](docs/settings-behaviour.png) | ![Settings: a search across sections](docs/settings-search.png) |
| ![Settings: commands, the network and the commands with HTTPS](docs/settings-commands.png) | ![The splash in a low window: the compact form](docs/splash-low.png) |
| ![Sixteen models in a low window: search, families, scrolling](docs/models-low.png) | ![The same models in a tall window](docs/models-tall.png) |
| ![chook starting slowly on a busy computer](docs/starting-slow.png) | ![chook did not start: why, its last words, Try again, Open log](docs/start-failed.png) |
| ![A conversation while the chick pecks](docs/transcript.png) | ![Your instructions, with an unsaved line](docs/instructions.png) |
| ![The instructions as they read](docs/instructions-preview.png) | ![The project's instructions, changed elsewhere meanwhile](docs/instructions-conflict.png) |
| ![A large PDF, indexed: the model searches it, and the Documents panel](docs/documents.png) | ![The web: a search's results, pages with their domain and link, a new site asking](docs/web.png) |
| ![Custom commands above the message field; hooks' lines in the conversation](docs/slash.png) | ![Approving a project's hook](docs/hook-approve.png) |
