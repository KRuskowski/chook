# The chat's screen

How chook's interactive chat uses the terminal (the whole window, or inline below your shell's output), which keys and mouse actions it understands, and how you watch and talk to [helper agents](subagents.md) from it. For the commands, `/help` in the chat lists them all.

## Two looks

chook's chat uses the terminal in one of two ways:

- **Full screen** (the default): chook takes the whole window, like zellij or a full-screen program. A tab bar on top, the conversation below it with a scrollback of chook's own, an optional side pane, and a bar with the keys of the moment at the bottom. No frames: the content has the whole width. Everything works by keyboard alone, and the mouse works everywhere too.
- **Inline**: chook stays below your shell's output. The conversation goes into the terminal's own scrollback, and you scroll back with your terminal as usual. `chook --inline`, or in the config file:

  ```toml
  [tui]
  mode = "inline"
  ```

chook is inline by itself when the output is not a terminal (then there is no box at all and chook prints exactly what it did before), when the window is smaller than 40 columns or 10 rows at the start, with `TERM=dumb`, with `CHOOK_LAUNCHER=never`, and on Windows for now. `CHOOK_TUI=inline` in the environment does the same as `--inline`.

## Layout

The full screen (the current tab in the accent colour and underlined):

```
 (•> chook proj  Chat  Agents 1  Memory  Workspaces  Tasks 1/3  Board  Files   Review the login  ● working  ◨ side
 › hatch a helper that reviews the login                                          │ Agents · 1
                                                                                  │ ● login              41s
 ● hatched proj-login                                                             │
 ● login is on it, in its own copy of the project.                                │ Tasks · 1/3
 ◝ Pecking… (gemini) 12s                                                          │ ✓ Read the login code
   Tasks · 1/3 done                                                               │ ▸ Review the session han
   ✓ Read the login code                                                          │ ○ Write the summary
   ▸ Review the session handling · login                                          │
 ╭──────────────────────────────────────────────────────────────────────────────╮ │ Memory
 │ > Ask anything · /help for commands                                          │ │ 14 facts in the index
 ╰──────────────────────────────────────────────────────────────────────────────╯ │
  (•> gemini · ▂▄▆ high · work · auto-edit · chicks: 1 · session $0.0021          │ session $0.0021
   1 ● login  Review the login · reading src/auth.rs        4.1k tok  41s         │
 Alt+1…7 tabs  PgUp scroll  Alt+W into the side pane  drag copies  Ctrl+Z suspend                              ×
```

A tab (here Memory, by Alt+3) shows its list over the conversation; the chat's box and status line stay below it, and the tab's keys are in the hint bar:

```
 (•> chook proj  Chat  Agents 1  Memory  Workspaces  Tasks 1/3  Board  Files                        ◧ side
 Memory · project proj
   short-answers        ★★  Prefers short answers
 ! call-mum             ★★  Call mum on Sunday

 ╭──────────────────────────────────────────────────────────────────────────────────────────────╮
 │ > Ask anything · /help for commands                                                          │
 ╰──────────────────────────────────────────────────────────────────────────────────────────────╯
  (•> gemini · auto-edit
 Enter read  / search  e describe  x forget  t done/open  Tab next layer  Esc back  ↑↓ move           ×
```

- **The tab bar** has the mascot (with the poultry on), the folder chook works in, a tab for the chat and one for each panel: the helper agents (with how many run), the memory, the workspaces, the task list (with how far it is), the team board and the files the conversation changed. The current tab is underlined in the accent colour. Alt+1 to Alt+7 (or F1 to F7) open a tab, Ctrl+PgUp and Ctrl+PgDn go to the one before or after, or click one. On the right: the conversation's title (where it fits), how far back you are while you read further up (`↑ 40 of 212 lines back`, or `↑ 40/212` on a narrower window), `● working` while the model works, and the button for the side pane.
- **The conversation** is the chat as you know it from the inline look: the conversation scrolls above the input box, the task list, the status line and the helper panel (described below). It has a scrollback of its own (the last 10,000 lines): see [Scrolling, searching and copying](#scrolling-searching-and-copying).
- **The side pane** (Alt+S, or `◧ side` on the top right; on windows at least 80 columns wide) keeps an overview next to the conversation, set off by a thin line: the helpers with their state, the task list, the memory (how many facts the model's index lists, and the instruction files in use), how full the context window is and what the session cost; its last row has chook's version (and commit), dim. Alt+W (or Right in a tab) puts the keys there: Up and Down move, Enter on a helper watches it, Enter on a heading opens its tab, Esc (or Left, or Alt+W again) goes back. Clicks work there too.
- **The hint bar** shows the keys of the moment: those of the chat, of the tab (its actions, which can be clicked), of the side pane, of scroll mode, or of a question that waits. Notes such as `copied 42 characters` appear on its right for a few seconds. `×` (or Ctrl+T then `?`) hides it; `? keys` in the tab bar brings it back. When a tab's keys do not all fit, the rest is shown under the tab's list.

The hint bar is there from 14 rows on; below 40 columns or 10 rows the chat gets the whole window. `[tui]` in the config file sets what you see at the start:

```toml
[tui]
side = false    # the side pane is open
hints = true    # the hint bar
```

### The start

The chat starts with a short header instead of one long line: chook's name and version, the provider, the model and the folder, then a few aligned rows with what the session may do, and one dim hint:

```
 (•> chook 0.2.10  work · gemini-2.5-flash · ~/src/app
     mode      yolo · no questions
     sandbox   Landlock fully enforced (ABI 7)
     network   TCP only to ports 443, 53
     commands  Landlock ABI 7, network not restricted
     helpers   off · they need a git repository
     helpers: run git init, or start chook in the repository's top folder · /status for details
```

The rows are the mode, the sandbox (the kernel's lock), the network the session may use, extra folders it may read or write (`also`), the commands' sandbox and the helpers. On a narrow window the values wrap under their own column. The hint says how to turn on what is off; when nothing is, it names `/help`, `/status` and Ctrl+D. `/status` prints the same rows with what each one means (what `yolo` still asks, why helpers are off), also later in the session. Without a terminal (`chook -i` with redirected input or output) the header is plain text on stderr, without colours.

### Your messages

What you send is set apart from everything chook prints: a blank line before it, the `›` mark in the accent colour, and a light tint behind the whole row, from margin to margin (a band a little lighter than the background on dark themes, a little darker on light ones; the colours come from the theme). This holds for messages typed while chook works, when they reach the model, and for the questions of a conversation you continue. Messages that wait for the model are listed above the box with the same mark. On a terminal with only 16 colours there is no tint, and with `NO_COLOR` the mark and the blank line set your messages apart.

### The chat's own parts

In both looks, everything below the conversation is pinned to the bottom (of the pane in the full screen, of the window inline), in this order:

```
 › hatch a helper that reviews the login                      the conversation:
                                                              scrolls up, into the
 ● hatched proj-login                                         pane's or terminal's
                                                              scrollback

 ● login is on it, in its own copy of the project.
 ◝ Pecking… (gemini) 12s                                      the working line
   Tasks · 1/3 done                                           the task list
   ✓ Read the login code
   ▸ Review the session handling · login
   ○ Write the summary
 ╭──────────────────────────────────────────────────────────╮  the input box
 │ > Ask anything · /help for commands                      │
 ╰──────────────────────────────────────────────────────────╯
  (•> gemini · ▂▄▆ high · work · auto-edit · chicks: 1 · session $0.0021   status and usage
   1 ● login  Review the login · reading src/auth.rs        41s  helper panel
```

- **The conversation** uses the rest of the pane or window. Lines that leave its top go into the pane's scrollback (full screen) or the terminal's own (inline), so nothing printed disappears.
- **The task list** is the model's plan for a request of several steps (see [agent.md](agent.md#the-task-list)): a heading with how many steps are done, then a row per step, `✓` done, `▸` in progress (highlighted), `○` open, `!` blocked, with the helper working on it (`· login`) and a note. It is pinned like the box and takes no rows while there is no list. A long list shows the steps around the current one and says how many more there are. When the window is short, it folds to one line, `▸ 1/3 done · current: Review the session handling · login`; when there is no room even for that (and in a helper's view), it is not shown. Once every step is done it stays for 20 seconds, then goes until the model writes a new list.
- **The input box** grows with long text (up to ten rows) and scrolls inside after that. It stays yours while chook works: what you send then is queued for the model's next step and listed dimmed above the box (see [Typing while chook works](#typing-while-chook-works)).
- **The status line** shows the model, its effort meter, the provider, the mode, helpers at work, what the key and this session have spent (with the session's helpers), how full the model's context window is (`ctx 62%`: khaki from 60 %, coral from 80 %, where chook compacts the conversation by itself; see [context.md](context.md)), and the tokens and time of the last answer. While the model works these move on after each of its requests, and the tokens of the turn so far take the place of the last answer's: `this turn 36M in (34M cached) → 15k out`. They are the turn's requests together: each round of tool calls sends the whole conversation again, so on a long turn the tokens in add up to many times the size of the conversation, most of them from the provider's prompt cache (which costs less); the cost next to them is what counts. Each part has its own colour from the theme; when the line is too long, the least important parts go first.
- **The helper panel** has one row per helper agent of this session and takes no room at all while there are none. Each row has the helper's number (for Alt+1 to Alt+9), a mark of its state in its colour (`●` at work, `◆` asks for your yes, `?` asks a question, `!` warns, `✓` done, `✗` failed), its short name, what it was asked to do (a short title, where the window is wide enough), what it does right now (`editing src/auth.rs`, `running `cargo test``, `thinking · last: read src/auth.rs` while it waits for its model, its latest progress report, `asks: apply? edit_file a.rs` when it needs your yes), and on the right its rounds, tokens and cost, and how long it has run (the time first, the rest where there is room). A finished helper's row is one line of its result: `finished · 2 files changed · ` and the first line of its answer, or why it failed. After 10 seconds it leaves the panel, so the panel only holds the helpers that work or wait (one you watch, or one with a warning you have not seen, stays); the finished ones are still in the full screen's side pane and Agents tab (Alt+2), in `/helpers` and in `/agents`. Nothing in a row moves by itself. The panel is at most six rows high (less on a short window); further helpers are summed up in a last `+3 more` row, and the rows scroll with the selection.

On a pane or window shorter than 10 rows the box is drawn right under the conversation instead, without the panel; from 14 rows on there is a status line.

The colours come from the active theme (`/theme`): psychotropic by default, or ocean, solarized and github. The full screen's own parts take the theme chook started with. With `NO_COLOR` set everything is plain text (the active tab and selected rows are shown reversed).

## The tabs

Each tab is a list. Up and Down (or `j` and `k`, or the wheel), PgUp, PgDn, Home and End move the selection, which is always highlighted; a click selects a row, Enter or a double click does what the tab is mostly for. The other keys are letters, shown in the hint bar (click them there, or press them). Esc goes back a step (from a fact to its layer, from a diff to the list) and, at the top, back to the chat. Typing anything else goes to the chat's input box, and the chat comes to the front.

| Tab | Rows | Keys |
|---|---|---|
| Agents (Alt+2) | the session's helpers: state, what they do or ask, their task, changed files, time | Enter or `w` watch (the helper's view), `m` message (typed below the list, sent as `helpers/send`), `a` answer its question, `c` cancel, `M` merge, `d` drop, `r` rename |
| Memory (Alt+3) | the knowledge layers (the agent's notes, the workspace, the project, global, helpers' notes) with their facts; Enter lists a layer's facts, Enter on a fact shows it in full | Enter read, Tab and Shift+Tab the next and the previous layer, `/` search (by words, meaning or file name), `e` change the one-line description, `x` forget, `t` mark a reminder done or open again, `g` look again, Esc back a step |
| Workspaces (Alt+4) | every helper workspace of the project, newest first: state (`stale` for a finished one never merged and unchanged for `stale_days`), size on disk (`…` while it is measured), age, commits ahead and behind, changed files, its task; the title has the total and how many are stale | Enter or `w` watch (a helper at work), `M` merge, `u` resume with a new message, `r` rename, `d` drop, `p` prune (delete the merged ones), `P` prune stale (delete the stale ones, unmerged work included), `g` look again; the last three ask first |
| Tasks (Alt+5) | the model's task list | Enter or `w` watches the helper working on that step |
| Board (Alt+6) | the team board, newest first | Enter reads an entry, `k` keeps it as a note in the project's memory, `g` look again |
| Files (Alt+7) | the files each question changed, newest first | Enter shows the file's diff (against the last commit, by git), `u` undo (`/undo`), `r` rewind (`/rewind`), `g` look again |

Merge and drop of a helper, watch, undo and rewind run the chat's own commands (`/merge NAME` and so on), so their questions and their output are in the conversation, as if you had typed them; while the model works they wait for its answer, except watch, which opens at once. The others ask chook's engine directly; what asks before it acts (forget, drop a workspace, merge a workspace, keep a board entry) asks in the line under the list: `y` or Enter for yes, `n` or Esc for no.

### The full screen's keys

These work everywhere in the full screen (except while you type a search):

| Key | What it does |
|---|---|
| Alt+1 … Alt+7, F1 … F7 | Chat, Agents, Memory, Workspaces, Tasks, Board, Files |
| Ctrl+PgUp, Ctrl+PgDn | the tab before, the tab after |
| Alt+Left, Alt+Right | the same, in a tab or the side pane (in the chat they move the box's cursor by words) |
| Esc | in a tab: back a step, then to the chat |
| Alt+S | open or close the side pane |
| Alt+W | into the side pane and back (Right from a tab's list goes there too) |
| PgUp, Shift+PgUp, Ctrl+S | in the chat: scroll mode (see below) |
| Ctrl+T, then a letter or 1 … 7 | a tab (`c a m w t b f`); `s` the side pane, `?` the hint bar |
| Ctrl+Z | suspend |

In the Chat tab the input box keeps the keys: typing, editing, history and Tab completion work as inline, also while chook works. The full screen takes only the keys above; Alt+8, Alt+9 and Alt+0 stay the chat's (watch helper 8 or 9, back to the main agent). Helpers are watched from the Agents tab (Alt+2, then Enter), from the chat's helper panel (Alt+Down or Ctrl+Down, then Enter or the helper's number), or with `/watch NAME`.

**Inside tmux and zellij.** tmux passes all of these keys on (Alt+digit, F1 to F7, Ctrl+PgUp and Ctrl+PgDn, Alt+S, Alt+W; tested). zellij takes some keys for itself in its default setup (going by its default key bindings; not tested here): Alt+Left and Alt+Right (and Alt+Up and Alt+Down, which the chat's helper panel uses), Ctrl+T (zellij's tab mode) and Ctrl+S (its scroll mode). There, use Alt+1 … Alt+7 or F1 … F7 and Ctrl+PgUp/Ctrl+PgDn for the tabs, PgUp or Shift+PgUp to scroll, and Ctrl+Down and Ctrl+Up for the helper panel; or lock zellij (Ctrl+G) while you work in chook. On macOS, Terminal and iTerm2 need the Option key set to send Meta (Esc+) for the Alt keys; F1 … F7 work without (with the fn key on a laptop keyboard).

## Scrolling, searching and copying

| Key or mouse | What it does |
|---|---|
| wheel | scrolls the conversation by 3 lines (over a tab's list: moves the selection) |
| PgUp, Shift+PgUp, Ctrl+S | scroll mode (PgUp scrolls a page up at once); the tab bar says how far back you are |
| any key while scrolled back | goes to the chat, and the pane follows the end again |
| `↓ new output` | the end of the conversation; it shows while output came below what you look at |

In scroll mode: Up and Down (`k`, `j`) a line, PgUp and PgDn (`b`, Space) a page, Ctrl+U and Ctrl+D half a page, Home (`g`) the start, End (`G`) the end. `/` searches (ignoring case, as you type; Enter keeps the hits, Esc drops them); `n` goes to the hit before, `N` to the one after, and the corner says which hit of how many is shown. Esc, `q` or Enter go back to the end. Typing anything else also goes back and types into the box. While a list is open in the chat (`/model`, `/resume`), PgUp and PgDn are the list's.

A continued conversation (`/resume`, `chook -c`, `chook --resume`) starts with its most recent part; the line above it (`↑ 1,612 earlier messages · scroll up to see them`) is where the earlier messages go. When you scroll up to within a screen of it, chook draws the next earlier part in its place, a few screens at a time, and what you look at stays where it is. Home brings everything that is left and goes to the start; `/` brings it too, so the search finds text from the whole conversation. The scrollback grows to hold the whole conversation (beyond its usual 10,000 lines).

Drag over the conversation to select it; when you let go, chook copies it with OSC 52, the terminal's own way to set the clipboard, which also works over ssh and in tmux (with `set -g set-clipboard on`), and says `copied N characters`. A double click copies a word (a path, a name). Hold Shift while dragging for your terminal's own selection; it is there in all of the terminals named below.

## The rest of the mouse

- A click in the input box puts the cursor there.
- Hovering a tab, a button or a row marks it.
- Clicking a helper in the side pane watches it.

## Suspending and leaving

Ctrl+Z gives the terminal back to your shell and stops chook (the model's answer goes on and waits); `fg` brings the full screen back as it was. Ctrl+D (in the empty box) leaves. The terminal is then exactly as before, and since the full screen's view goes with it, chook says how to go on:

```
chook 0.2.2 (abc1234) · "Review the login" · $0.0123 · 1 helpers
conversation saved: chook --resume 20261130-142233-7f3a
```

When chook ended with an error, its last lines come first. If chook crashes, the terminal is put back too.

Ctrl+G (your editor) and a shell in a workspace (`/workspaces`) get the whole window while they run, and the full screen comes back afterwards.

The full screen uses only what xterm-compatible terminals share (the alternate screen, SGR mouse reports, bracketed paste, OSC 52), so it is meant for kitty, xterm, GNOME Terminal, Konsole, WezTerm, Alacritty, foot, tmux, zellij and ssh sessions; it is tested in tmux. Pictures of the conversation are lines (`[image: plot.png, …]`) in the full screen; use `--inline` in kitty, WezTerm or a sixel terminal to see them drawn.

## Keys

| Key | What it does |
|---|---|
| Enter | send |
| `/` at the start of the box | the list of commands (see [The list of commands](#the-list-of-commands)) |
| Alt+Enter, Shift+Enter, Ctrl+J | new line (Shift+Enter where the terminal tells it from Enter) |
| Tab, Shift+Tab | take the command or value chosen in the list; complete `@` paths and the path after `/attach`; without a list or completions, Shift+Tab switches the mode |
| Up, Down, Ctrl+R | earlier messages; Ctrl+R searches them |
| Ctrl+G | write the message in your editor (`$VISUAL` or `$EDITOR`) |
| Backspace in the empty box | remove the last attached file |
| Ctrl+C | empty the box, or stop (the box first, if there is text in it): while chook works, the answer and the session's helpers; after the answer, the helpers that still work (see [subagents.md](subagents.md#stopping-everything)); with nothing at work, a hint how to leave |
| Ctrl+L | clear the screen |
| Ctrl+O | the whole output of the last command the model ran (`/output`) |
| Ctrl+D | leave (in a helper's view: back to the main agent) |
| **Alt+Down**, Ctrl+Down | into the helper panel, then down a row |
| **Alt+Up**, Ctrl+Up | up a row; above the first row, back to the box |
| **Alt+1** … **Alt+9** | watch helper 1 to 9 (in the full screen, Alt+1 … Alt+7 pick its tabs; there the Agents tab, Alt+2, watches helpers) |
| **Alt+0** | back to the main agent |
| Esc | in the panel: back to the box; in a helper's view with an empty box: back to the main agent; while chook works, in the empty box: the last queued message back, or (nothing queued) stop, as Ctrl+C does; after the answer, in the empty box while helpers still work: stop them |
| Up in the empty box while chook works | the last queued message back into the box |

While a row of the panel is highlighted:

| Key | What it does |
|---|---|
| Up, Down | move |
| Enter | watch that helper (on the `main` row: back to the main agent) |
| 1 … 9, 0 | watch that helper, or the main agent |
| c | cancel the helper: it stops, and what it changed so far stays in its workspace |
| m | merge: shows its changes and asks, like `/merge` |
| d | drop: deletes its workspace, after asking, like `/drop` |
| r | rename: puts `/nick NAME ` into the box for the new name |
| any other key | back to the box, where the key is typed |

These keys work in xterm, kitty, GNOME Terminal, Konsole, WezTerm, Alacritty, tmux and Windows Terminal, which send Alt+arrow and Ctrl+arrow as their own key codes and Alt+digit as Escape followed by the digit. On macOS, Terminal and iTerm2 need "Use Option as Meta key" (Terminal) or "Esc+" for the Option key (iTerm2) for the Alt keys; Ctrl+Up and Ctrl+Down work there only when Mission Control does not take them. Up and Down without a modifier always stay with the box's history.

The panel keys also work while the main agent is busy, for example while it waits for its helpers: you can watch a helper, talk to it, and come back without stopping the main agent. `c` works at once then; `m`, `d` and `r` are done as soon as the answer is complete.

## The list of commands

Type `/` at the start of the box and a list of the commands opens under it, each with its arguments and what it does. Typing filters it: commands whose name starts with what you typed come first, then names that contain it or have its letters in order, then commands whose description has a word starting with it (`/key` finds `/login`, which enters an API key). Your custom commands are in it too, with their descriptions.

```
 ╭──────────────────────────────────────────────────────────────────────────╮
 │ > /mo                                                                    │
 ╰──────────────────────────────────────────────────────────────────────────╯
  › /model     [name] [effort]     switch the model and its effort (a list …
    /models                        list the provider's models
    /mode      [name] [--default]  what the model may do: chat, plan, ask, …
    /memory    [search WORDS|rem…  what chook remembers: browse the layers, …
    /remove-dir  NAME              leave a folder out: chook starts again …
    ↑↓ choose · Tab complete · Enter run · Esc close · /help model for details
```

| Key | What it does |
|---|---|
| Up, Down (Ctrl+P, Ctrl+N; Shift+Tab goes up) | choose |
| Tab | put the chosen command into the box, with a space when arguments follow; the list then shows the values of its argument |
| Enter | run the chosen command; one that needs an argument (`/rename NAME`) is put in for it instead. A command name typed in full runs as typed |
| Esc | close the list (it opens again when you type) |

After the command's name the list turns to its argument: `/model` lists the provider's models with their tier (light, standard, frontier), price, context window and effort levels, and after a model its effort levels; `/mode` the modes with what each allows; `/theme` the themes; `/effort` the levels; `/resume` the saved conversations by title (Enter takes its ID); `/watch`, `/answer`, `/cancel`, `/nick`, `/merge` and `/drop` the helpers; `/login` and `/logout` the providers; `/help` the commands and topics; and commands with fixed words (`/memory search`, `/agent on`, `/sessions rm`, ...) those words. The one in use is marked `●`. `@path` and the path after `/attach` keep their own completion with Tab. Choosing a value with the arrows and pressing Enter runs the command with it (`/model gpt-oss`); `/model ` with Enter but nothing chosen opens the model picker as before.

While chook works, commands that wait for the end of the turn say `(after this turn)` in the list. Up and Down bring back earlier input as before: a command from the history shows no list, so Up goes on through it.

A message that should start with a slash is written with `//` (`//usr/bin is …` sends `/usr/bin is …`) or with a space first. A command chook does not know is never sent to the model: it says so, suggests the closest commands (`unknown command /usge. Did you mean /usage?`) and leaves the text in the box to be put right.

`/help` lists the commands by group, `/help NAME` explains one (usage, arguments, examples, related commands), `/help all` lists every command with what it does, and `/help keys`, `/help modes`, `/help helpers`, `/help memory`, `/help commands` (the model's commands and their network), `/help limits` and `/help steering` explain those topics. The desktop app's list above its message field comes from the same list of commands.

## Typing while chook works

The box keeps working while the model answers or runs tools: typing, editing, history (Up, Down, Ctrl+R), Tab completion, Ctrl+G, `@path` and `/attach`. The answer and the working line go on above it. Enter queues the message:

```
 ● read_file src/parse.rs
   ⎿ 214 lines
 ◝ Pecking… (gemini) 12s
   › also check the tests
   queued · will be sent after the current step · Esc/Up to edit
 ╭──────────────────────────────────────────────────────────╮
 │ > Type ahead · Enter queues it for the model's next step │
 ╰──────────────────────────────────────────────────────────╯
```

It goes to the model after the current round of tool calls, or starts the next turn when the answer ends first; then it appears in the conversation like a question (`› also check the tests`). Up or Esc in the empty box takes the last queued message back for editing. Esc in the empty box with nothing queued stops the answer, as Ctrl+C does; Ctrl+C with text in the box empties the box first. Both stop the session's helpers too, unless `[helpers] stop_with_main = false`: a line says which (`stopped: main agent + 2 helpers (api, docs); …`), and the helpers' work so far stays in their workspaces (see [subagents.md](subagents.md#stopping-everything)). `/cancel NAME`, or `c` on a helper's row, stops one helper only. Whatever was still queued when the answer stopped comes back into the box. Ctrl+D leaves only once the answer is done.

When chook asks for your yes while you type, the question waits until you pause typing, and your text stays in the box; the question then has the keys (`y`, `n`, ...) until you answer it, and the box has them again after.

Commands: those that only show something or are safe mid-turn run at once (`/help`, `/output`, `/attach`, `/agents`, `/board`, `/context`, `/rename`, `/mode NAME`, Shift+Tab, ...); those that need the session idle (`/model`, `/compact`, `/clear`, `/resume`, `/undo`, `/rewind`, `/retry`, `/exit`, custom commands, ...) are listed with `(after this turn)` and run when the turn is over, in the order typed. The full list is in [agent.md](agent.md#adding-to-a-running-turn).

On a window too short for the fixed box (under 10 rows) the box cannot stay up: keys typed while chook works wait for the next box, as before.

## Files and images

Files go with the next message: images (PNG, JPEG, WebP, GIF), PDFs and text files. What the model gets of each, what it costs and what is left out for privacy is in [agent.md](agent.md#images-pdfs-and-files).

- `@path` in a message attaches that file (`what is wrong in @src/main.rs?`, `@~/Downloads/plot.png`); Tab completes the path. A word after `@` that is no file stays text (`@alice`).
- `/attach PATH` attaches a file, `/attach` lists the attached ones, `/detach` removes the last (`/detach 2` the second, `/detach all` all of them); so does Backspace in the empty box.
- `/screenshot` takes a screenshot and attaches it: your desktop asks what to take (the desktop portal on GNOME, KDE and others; `grim` and `slurp` on wlroots compositors; `maim` on X11; the snipping overlay on Windows). `/screenshot full` takes the whole screen where the desktop allows. Nothing is taken without you: the model cannot ask for a screenshot. `[sandbox] exec` without `"screenshot"` switches this off.
- On the command line: `chook -a FILE "question"` (repeatable) and images or PDFs piped in (`cat shot.png | chook "what is this?"`), told apart from text by their first bytes.

The attached files wait as chips in the input box, one row each, with what they are and about how many tokens they cost with the model in use:

```
 ╭──────────────────────────────────────────────────────────╮
 │ + plot.png · 1280×720 · 412 KB · ~1.2k tokens            │
 │ + notes.md · 48 lines · 2 KB · ~560 tokens               │
 │ Backspace in the empty box removes the last              │
 │ > what is odd here?                                      │
 ╰──────────────────────────────────────────────────────────╯
```

A text file or PDF too large to send whole says so on its chip, and is indexed when you send the message: the model gets an outline and searches it ([documents.md](documents.md)):

```
 │ + NIST.SP.800-53r5.pdf · PDF, 492 pages · 6.1 MB · will be indexed: the model searches it instead of reading ~418k tokens │
```

While it is indexed, a line shows how far it is (`indexing NIST.SP.800-53r5.pdf · cutting into passages · 120/492`), and then what came of it (`indexed NIST.SP.800-53r5.pdf` · `492 pages · 795 passages · searched by words and meaning`). In the conversation it is a line `[document: NIST.SP.800-53r5.pdf, 492 pages, 6.1 MB · indexed in 795 passages, searched by the model]`, and the model's searches are lines like any tool call (`search_document "failed logons"` → `5 passages: p. 66, p. 67`).

- `/documents` lists the documents the model can search here: this conversation's, the project's and the global ones, with their size, passages, whether search by meaning is ready for them, and where they are kept.
- `/documents keep NAME` keeps one for the project, so later conversations in the project can search it too; `/documents keep NAME global` for every project.
- `/documents forget NAME` deletes one with its index (it asks first).

A file inside the project is read at once. One outside it is read only after you say yes (`attach ~/Downloads/plot.png from outside the project? [Y/n]`); while chook is locked into the project, chook's supervisor reads it, and refuses files that look like they hold secrets. If the model does not see images, chook asks before it sends the message without them, and keeps the message and its files in the box if you say no.

Pictures of the conversation (yours, and those the model read with `read_file`) are drawn in the conversation where the terminal can show pictures: with the kitty graphics protocol in kitty, WezTerm and Ghostty, as sixels in foot, mlterm and other sixel terminals. Elsewhere, and inside tmux or screen, each is a line: `[image: plot.png, 1280×720, 412 KB]`. Pictures go into the conversation above the box and its scrollback like text; the box stays where it is. `CHOOK_IMAGES=kitty`, `sixel` or `text` chooses when the guess is wrong.

## The web

When the model reads the web ([web.md](web.md)), each call is a line: the domain, the page's title, how much of the page was kept, and whether it was indexed or came from the cache. Searches show their results' domains; searches the provider ran inside its answer come after the answer's text, marked `(by the provider)`:

```
 ● web_search "duck egg incubation"
   ⎿ 3 results: poultry.example.org, hens.example.com, en.wikipedia.org
 ● web_fetch en.wikipedia.org/wiki/Muscovy_duck
   ⎿ en.wikipedia.org · "Muscovy duck - Wikipedia" · 412 KB → 61 KB · indexed, 21 passages
 ● web_fetch poultry.example.org/ducks
   ⎿ poultry.example.org · "Incubating duck eggs" · 38 KB → 7 KB · cached
```

A site no rule names asks first, with the address and the site: `y` once, `s` for every page of that site this session, `p` always (a rule in your config), `n`/`d` no:

```
 ● web_fetch hens.example.com/chart
   ⎿ Fetch https://hens.example.com/chart from hens.example.com
   fetch? [y/s/p/n/d/q]
```

`/permissions` lists the class `web` with its rules (`allow web:docs.rs`, `deny web:search`).

## Watching a helper

Alt+1 (or Enter on its row, or `/watch login`; in the full screen Enter on it in the Agents tab) opens a helper's *view*. It takes over the window like a full-screen program does (the terminal's alternate screen) and shows:

- a first line with the helper's name, workspace and model,
- everything the helper did so far: its task, its answers, the files it read and changed, each of its turns with tokens, cost and time,
- and then, live, what it does next.

The input box keeps its place at the bottom, with `→ login` in its frame: what you type goes to that helper (as `helpers/send` does for programs), and it answers in a turn of its own after what it is doing now. The status line starts with `watching login`, the panel marks the helper you watch with `▸` and gets a `main` row at the top, so you always see whether the main agent is working, waiting for you, or asking for an approval (then the status line says `main asks · Alt+0`).

Esc on an empty box, Alt+0, Ctrl+D or `/main` go back. The window then shows the main conversation exactly as you left it, scrollback included; whatever the main agent did meanwhile follows below it. Alt+1 to Alt+9 switch straight from one helper to another.

What a helper's view shows is kept in the chat for its last 3000 events (answers are joined into whole texts when it gets full, so long answers stay complete). It is gone when chook ends; the helper's own conversation and log stay in its workspace (see [subagents.md](subagents.md#workspaces)).

In a helper's view these commands work: `/main`, `/watch NAME`, `/helpers`, `/answer NAME TEXT`, `/board`, `/cancel NAME`, `/nick NAME NEW`, `/merge NAME` and `/drop NAME` (these two go back to the main conversation first, so their question and outcome stay in it; while the main agent is busy they have to wait for its answer), `/help`. Other commands answer that they belong to the main conversation. Ctrl+G works as usual, except while the main agent is busy: the editor belongs to the session the main agent is using, so the status line says to try again once its answer is done, and your text stays in the box.

## Helpers that ask

A helper works with `--yes`, so it asks only where an `ask` rule in your settings says so (for example `ask = ["edit:Cargo.toml"]`, see [permissions.md](permissions.md)). Such a question now comes to you: its row in the panel shows `◆ asks: apply? edit_file Cargo.toml`, and the status line `login asks · Alt+1` (in the full screen `login asks · Agents tab, Alt+2`).

- While you are at the box (in the main conversation or in any helper's view), chook asks right away, in the usual way, with the helper's name in front of the change: `● login · edit_file Cargo.toml`, the diff, and `apply? [y/s/p/n/d/q]`.
- While the main agent works, the question waits until you open the helper's view (Alt+1), or until the answer is complete.

`y`, `s`, `n`, `d` and `q` mean what they always mean, for that helper's session. `p` would write a rule into your settings file on behalf of a helper; chook does not do that, and allows the change for the rest of the helper's session instead. A helper waits for your answer until its time limit (`subagent_timeout`).

## Questions, warnings and the board

Helpers can also put questions to the main agent, the orchestrator, and report warnings while they work (see [subagents.md](subagents.md#questions-reports-and-the-team-board)). The panel shows them:

```text
   1 ? api   asks the orchestrator: cents or euros?            2.3k tok  41s
   2 ! web   warning: claims overlap on src/lib.rs             1.8k tok  38s
```

- `?`: the helper waits for an answer. Usually the orchestrator answers; when it passes the question on to you, the row says `asks you: … · /answer api …`, the status line `api asks you · /answer api …`, and the conversation gets a line `api asks you: cents or euros? (cents, euros) · the orchestrator: … · answer with /answer api TEXT`. Answer with `/answer api TEXT`, or open the helper's view (Alt+1): there, what you type answers its question instead of going to it as a message. You may answer any question yourself, also before the orchestrator does.
- `!`: the helper reported a warning or a blocker (the conversation says `web warns: …`). Opening its view marks it as seen.

The helper's view shows its questions, the answers and its reports as lines in its output. `/board` lists the team board: every entry with its id, kind, author, the files it is about and the time (`/board claim` only claims, `/board price cents` a search, `/board keep 3` keeps entry 3, a decision or an interface, as a note in the project's memory).

## The model's commands

A command the model runs ([commands.md](commands.md)) is a line like any other tool call, animated while it runs, with the last three lines of its output under it as they come (one on a window shorter than 16 rows), inside the conversation above the box, so the box, the status line and the panel stay where they are. When it ends, the line says how (`exit 0 · 4.2 s · 38 lines`) and its last four lines stay under it, with how many more there were:

```
 ● ran `cargo test -p parser`
   ⎿ exit 101 · 4.2 s · 38 lines
     test result: FAILED. 11 passed; 1 failed
     … 34 more lines · Ctrl+O shows all
```

| Command | What it does |
|---|---|
| Ctrl+O, `/output [ID]` | the whole output of the last command, or of command `ID` (what chook keeps: the first 64 KB and the last 192 KB) |
| `/commands` | the commands of this session, running ones first: number, state, time, lines, `[bg]` for background ones |
| `/stop ID` | stop a command and everything it started, a background one too |

Ctrl+C while a command runs stops it, and the answer with it. A command the model started in the background keeps running after the answer; when it ends, a line says so before your next prompt.

## Commands for helpers

| Command | What it does |
|---|---|
| `/helpers` | this session's helpers: number, name, state, what they do, tokens, cost, time |
| `/watch NAME` | open a helper's view |
| `/main` | back to the main agent |
| `/cancel NAME` | stop a helper; what it changed so far stays in its workspace |
| `/nick NAME NEW` | give a helper a new short name (the model may keep using the old one) |
| `/merge NAME` | review a helper's changes and merge them |
| `/drop NAME` | delete a helper's workspace (asks first) |
| `/answer NAME TEXT` | answer a helper's open question yourself |
| `/board [KIND\|WORDS\|keep ID…]` | the team board: all, one kind, a search, or keep entries as project notes |
| `/agents` | all helper workspaces of the project, also from earlier sessions |
| `/orchestrate [on\|off]` | whether the model plans and hands the work to helpers (the orchestrator) or does most of it itself, for this session |
| `/workspaces` | the workspace manager: every workspace with state, repositories, branch, commits ahead and behind, changes, size and age, and the total in its title; Enter on one to watch, merge, resume, rename, open, drop it; `prune` and `prune stale` at the end (see [workspaces.md](workspaces.md)) |
| `/prune [stale]` | delete the merged workspaces; `stale`: the stale ones (finished, never merged, unchanged for `stale_days`), listed first; asks once |

Without a terminal (`chook -i` with redirected input), `/watch NAME` prints the helper's last events instead, and `/helpers` lists this session's helpers as `/agents` does.

## Long conversations

When the conversation fills the model's context window, chook compacts it: a line spins while it does (`the context window is filling up: compacting the conversation`) and then says what came of it, for example `compacted the conversation: 812k tokens → 96k tokens`, with `214 messages summarized · 9 old outputs cut down · still searchable · the prompt cache starts over once` under it. When chook finds passages of the summarized part that fit a new question, a dim line says so under the question: `recalled 2 passages from earlier in this conversation (#12, #40)`.

A conversation you continue shows the same line where it was compacted, and, before the first message the model still got word for word, the summary it got in place of the messages above (`── earlier part summarised · 2026-12-01 15:56 ──`, the summary, `── end of the summary ──`). The summarized messages themselves are still there above it, as they were.

- `/compact [focus]` compacts now; the words after it tell the summary what to keep in mind. Ctrl+C stops it.
- `/context` shows what fills the window: the system prompt, instructions, memory index, tools, summary, messages, tool results, attachments and recalled passages, each with its tokens and a bar, then how often the conversation was compacted and what its archive holds.
- `/history search WORDS` searches the text of earlier conversations, when the conversation history is on (`[context] history = "project"`): each passage with its conversation's title, date, message number and id, and why it was found; `/resume ID` switches to one. `/history` alone says whether the history is on. With `history_recall = true` the dim line also names the earlier conversations: `recalled 1 passage from earlier conversations ("Set up the staging database" #5)`.
- `/sessions` lists the saved conversations; `/sessions rm ID` deletes one with its archive, documents, history passages and checkpoints (it asks first; not the current one). From the shell: `chook sessions list` and `chook sessions rm ID` (`--yes` does not ask).

See [context.md](context.md) for how it works and the settings.

## Undo and rewind

| Command | What it does |
|---|---|
| `/undo` | put back the files of the last turn that changed files (lists them and asks first) |
| `/rewind` | a list of the conversation's questions, newest first, each with the files its turn changed; Enter on one, then choose: files and conversation, files only, or conversation only |
| `/init` | the model proposes a `CHOOK.md` for the project (or improvements to the one there), shown for your approval |

After a turn that changed files, a dim line says `chook kept what the 3 files were before; /undo puts them back`. Before anything is put back, chook lists what it will do (`restore src/lib.rs`, `bring back NOTES.md`, `remove docs/api.md`, `remove the folder docs`) and asks `put the files back as they were to before question 2 (refactor)? [y/N]`. When something else changed one of the files since, its line says so and the question becomes `1 file was changed by something else since chook changed it: [o]verwrite it too, [s]kip it, or [n]o?`. A rewind of the conversation puts the question's text back into the input box. Merges of helpers in those turns are listed with the `git revert` command that undoes them. See [agent.md](agent.md#undoing-changes-checkpoints).

## MCP servers

`/mcp` lists the [MCP servers](mcp.md) of the session in the footer's list: each with its state (ready with its tools, starting, waiting for your approval, off, failed with why), its transport and where it comes from (your config or the project's `.mcp.json`).

```
 MCP servers · servers
 › github    ready · 26 tools · stdio · your config
   tracker   ready · 4 tools · 2 prompts · http · your config
   db        waits for your approval (Enter) · stdio · project .mcp.json
```

Enter on a server shows what can be done with it, with its command line (for a project's server, exactly what approving it lets it do) and its fence: `approve`, `off` or `on` for this project, `restart`, and `tools`, which lists its tools by the names the model and the permission rules use (`mcp__github__get_issue`, `mcp:github:get_issue`) and its prompts as the commands that send them: `/mcp:SERVER:PROMPT ARGUMENTS`. `/mcp NAME` goes straight to one server. Without a terminal, `/mcp` prints the list.

A call of an MCP tool shows as a line with the server, the tool and its arguments, then the first line of the result; Ctrl+C stops a call that takes too long and tells the server.

## Hooks

`/hooks` lists the session's [hooks](hooks.md): name, event, `match`, where it comes from and whether it runs (`ready`, `waits for approval`, `off`), with its command line. `/hooks approve NAME` (or `all`) shows what a project's hook would run and when, and asks before it approves it for this project.

Each hook that runs is a line of its own, like a tool call:

```
 ● hook `fmt` (PostToolUse)
   ⎿ ok · 0.2 s · added context
```

## Custom commands and skills

[Custom commands](custom-commands.md) are typed like the built-in ones: `/review src/parse.rs`. Tab completes their names, and the list under the box shows each one's argument hint and description:

```
 ╭──────────────────────────────────────────────────────────╮
 │ > /re                                                    │
 ╰──────────────────────────────────────────────────────────╯
      /rename
      /resume
      /retry
      /review  FILE · Review a file for bugs and unclear names
```

`/help` lists them after the built-in commands, `/skills` lists the skills and the commands with where they come from and what their front matter sets (tools, model, effort). A command that sets them says so in a line before the answer (`/audit for this answer: model claude-haiku-5-5 · tools Read, Grep`).

## Folders

| Command | What it does |
|---|---|
| `/folders` | the session's folders: name, `rw` or `ro`, path |
| `/add-dir [--read-only] PATH` | add a folder; chook starts again with it and goes on with the conversation |
| `/remove-dir NAME` | leave a folder out (the one chook was started in stays) |

With several folders the status line shows the project (`▣ shop`) or `2 folders`, and the startup line lists them: `folders: api (rw) · web (rw) · notes (ro)`. Adding or removing a folder is possible only while chook is idle; it starts the session again because the kernel lock cannot be widened (see [projects.md](projects.md)).

## Your instructions

`/instructions` lists the instruction files (`CHOOK.md`, and the files of other AI tools such as `AGENTS.md` and `CLAUDE.md`, see [memory.md](memory.md#instruction-files)) that apply to this session, in the order the model gets them, with who a file of another tool was written for and why a file that is there is not used:

```
 › /instructions
 ● everywhere (you)  ~/.config/chook/CHOOK.md     332 B · in use
 ○ this project      CHOOK.md                     not there yet · shared through the repository
 ● this project      AGENTS.md                    1.2 KiB · in use · written for AI agents in general · shared through the repository
 ○ this project      CLAUDE.md                    11 B · not in use: it only imports files that are in use anyway · written for Claude Code · shared through the repository
 /instructions global or /instructions project opens one in your editor; the model gets them in this order, the nearest last
```

A project's file of another tool opens by its path, like a folder's: `/instructions AGENTS.md`. Your own files for other tools (`user_instruction_files`) are listed but not opened here.

`/instructions global` opens your own file in your editor, `/instructions project` the project's `CHOOK.md`, and `/instructions src/CHOOK.md` a folder's file from the list. It is the editor Ctrl+G uses, started the same way (through the supervisor while the sandbox lock is on, and only when `[sandbox] exec` lists `editor`). A file that is not there yet starts with a short example in an HTML comment, which is not sent to the model. Save and close the editor to save the file; close it without a change to leave the file as it was. If the file was changed elsewhere while you edited it, chook asks whether to overwrite that change; if you say no, it prints your version so that nothing is lost. The change applies from your next message on.

## What chook remembers

`/memory` opens the memory in the footer's list, like `/model`: the open reminders first, a search, then every knowledge layer on its own with how many facts it has (the agent's own notes, the workspace, the project, global, and the helpers' agent layers, marked as a helper's own notes):

```
 › /memory
   open reminders     1 thing to do
   search             find facts by words, meaning or a file name (recall)
   agent main         2 facts
   project chook      14 facts
   global             5 facts
   agent docs         3 facts · a helper's own notes: look, move them out
 Enter: open · Esc closes
```

Enter on a layer lists its facts (type to filter); Enter on a fact prints it in full and offers what can be done with it: done or open again (a reminder), forget (asks first), move to each layer it can go to, importance 0 to 3. A helper's note can be moved out of its layer or forgotten, not changed there. `/memory search WORDS` (or `/memory WORDS`) starts with a search, each result with why it was found; `/memory reminders` with the open reminders. Esc goes back a step. Without a terminal, `/memory` prints the layers and facts (or the search's results). The same from the shell, without a chat: `chook memory` (see [memory.md](memory.md#in-the-shell-chook-memory)).

## How it is drawn

For people working on chook: `crates/chook/src/fullscreen/` (the full screen) and `crates/chook/src/tui/` (the chat's box, footer, pickers and helper views, in both looks).

### The full screen

- An interactive chat on a terminal already runs under a launcher (`chook_core::relaunch`, which starts the session again after `/add-dir`). In the full screen the launcher is also the host: it opens a pseudo terminal of the pane's size and starts the session on it, in a session of its own with the pseudo terminal as its controlling terminal (`host.rs`). The chat draws its inline look there; `/dev/tty`, Ctrl+C, the approval prompts and the editor work as on any terminal. The launcher holds no key and never locks itself in, as before.
- `vt.rs` emulates that terminal: UTF-8 and wide characters, wrapping, cursor movement, erasing, inserting and deleting, scroll regions, SGR colours (16, 256, RGB), the alternate screen, and the modes the host needs (mouse, bracketed paste, cursor keys). Lines that scroll out of a scroll region that starts at the top go into a scrollback of its own, so the conversation scrolls back while the chat's footer stays (`scroll.rs`). Questions about the cursor (`ESC [6n`) are answered there; questions only the real terminal can answer (the kitty keyboard protocol, device attributes, colours) and OSC 52 go on to it, and the answers come back with the input. Pictures and hyperlinks are left out.
- What the user types goes to the chat byte for byte (in the terminal's own encoding, the kitty keyboard protocol included), except the full screen's own keys and the mouse over its parts (`keys.rs`). Mouse reports in the pane's footer go on to the chat when it asked for them (the chat asks while its box is up, for clicks into the box).
- `ui.rs` makes each frame as a grid of cells (`grid.rs`: a character, its width and its style as data) from the emulated screen and the full screen's parts; only the cells that changed since the last frame are written, inside a synchronized update, at most 60 frames a second. A resize, the side pane and the hint bar change the pane's size: the pseudo terminal gets the new size and the chat redraws.
- The panels (`panels.rs`) ask the chat's engine over a socket (`link.rs`, descriptor 3 in the chat, JSON-RPC one message per line) with the methods the desktop app uses with `chook serve` (`status`, `helpers/list`, `memory/*`, `workspaces/*`, `board/*`, `session/checkpoints`), answered by `serve`'s own dispatch. Four methods are the host's: `host/command` runs a line in the chat when its box is next up (a click on "merge" runs `/merge NAME`), `host/type` puts text into the box, `host/exclusive` gives the terminal to the editor or a shell and takes it back, and `host/picker` says that a list takes PgUp and PgDn.
- Ctrl+Z, a panic and the end undo everything on the real terminal: raw mode, the alternate screen, the mouse and paste modes, and the keyboard flags the chat pushed; on `fg` they are set again and the whole frame is drawn. The same happens when the chat itself is killed: the host notices that it ended.
- Keys: `ui.rs` turns the full screen's own keys into effects (the tabs, the side pane and its focus, scroll mode); a tab's keys are `panels.rs`'s, whose buttons (key, word, action) feed both the hint bar and, when it has no room, the row under the list. With the kitty keyboard protocol, Shift with a letter arrives as the letter and a Shift flag; it is taken as the capital (`M`), as without the protocol.

### The inline look

- The conversation is the terminal's scroll region (DECSTBM); the footer (box, status line, panel) is drawn below it with absolute positions, inside save and restore of the cursor, so it can be redrawn at any time, even while an answer streams in, without moving the output. The terminal's cursor stays at the end of the output; the box's cursor is a reversed cell.
- The footer is a grid of cells, and only cells that changed are written (`cells.rs`). Typing a letter costs a few dozen bytes; the panel adds nothing to that, because its animation frame comes from the clock (a new frame every 100 ms) and not from the key.
- `book.rs` keeps the helpers' state and a bounded buffer of each helper's events, filled by the engine's event sink from any thread; `panel.rs` lays out the rows (height, the `+N more` row, the window that follows the selection, widths by `unicode-width`); `focus.rs` decides what a key does; `transcript.rs` turns a helper's events into the text of its view, the way the main chat prints them.
- A helper's view is the alternate screen (`ESC [?1049h`) with a footer of its own. Leaving it (`ESC [?1049l`) brings back the main screen as the terminal kept it; chook then puts the cursor back where the main output ended and sets the scroll region again, because terminals differ in whether they restore the cursor themselves. While the view is open, the main conversation's spinners are paused (they keep ticking without drawing) and its events wait in their queue.
- While the main agent works and there are helpers, the terminal's line buffering is off (echo stays off and Ctrl+C still stops the answer), so the panel keys arrive at once; other keys typed meanwhile are kept and land in the box afterwards, as before.
- A terminal resize redraws the footer at once, also while chook prints and in a helper's view.
- The launcher keeps the terminal's settings from its start and puts them back whenever the chat ends; when a signal ended the chat (killed, so it could not clean up itself), it also switches off bracketed paste, the mouse reports and the keyboard protocol, resets the scroll region and shows the cursor. Only in the foreground: a launcher in the background leaves the terminal alone.
