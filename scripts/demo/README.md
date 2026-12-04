# The demo GIFs

The two animations in the README are recorded from scripts, so they can be made again whenever chook's look changes. Nothing in them is real: the model is a scripted stand-in, the projects are throwaway, the key is the word `demo`.

## The terminal: `docs/assets/demo.gif`

```sh
scripts/demo/record.sh
```

That builds chook (release), records every `*.tape` in this folder and writes the shrunk GIFs to `docs/assets/`. Recording takes about a minute (plus the build). The GIF runs for about 40 seconds and is about 1.5 MB. To record a single tape: `scripts/demo/record.sh scripts/demo/demo.tape`.

Needs [vhs](https://github.com/charmbracelet/vhs) (with `ttyd` and a Chromium it can find), `gifsicle`, `python3`, `git` and the Fira Code font. Linux only, since the demo shows the Landlock lock. vhs records with a headless Chromium: no window opens.

| Variable | Meaning |
|---|---|
| `CHOOK_BIN=path` | record this binary instead of building one |
| `KEEP_RAW=dir` | also keep the unshrunk GIFs, for looking at single frames |
| `LOSSY=n` | gifsicle's `--lossy` level (default 0, lossless); smaller files, but even 30 leaves speckles on the dark background |
| `CHOOK_SEED=n` | another seed for the spinner words and the chicken facts (default 7) |
| `CHOOK_DEMO_DIR=dir` | where the demo world is built (default `/tmp/chook-demo`; `record.sh` writes the folder into a copy of the tape) |
| `DEMO_CONTEXT=n` | the context window the demo model claims, in tokens (default in `setup.sh`) |
| `MOCK_LOG=file` | the mock server writes one JSON line per request there: its kind (main or helper), step, tool calls and prompt tokens |

### The parts

| File | What it does |
|---|---|
| `record.sh` | starts the mock server, builds the demo world per tape, runs vhs, shrinks the GIFs, cleans up |
| `setup.sh` | builds the demo world: a copy of the binary, a HOME with chook's config (`auto-edit` mode, the side pane open, rules that let the tests and the `docs` helper run without asking, meaning search off so nothing is downloaded), the `coop` project inside that HOME (an egg counter with a slow test script, `check.py`, and one failing test) and a shell started with a clean environment and a `$ ` prompt. Because the project lives in the demo HOME, chook shows it as `~/projects/coop` and the helper's folder as `~/workspaces/...`, so no path of the recording machine appears |
| `mock_server.py` | an OpenAI-compatible server (standard library only) that streams the scripted answers, tool calls and usage, lists models and reports a made-up LiteLLM budget |
| `demo.tape` | what is typed and how long each moment stays on screen; 117 columns by 34 rows |

### The story

1. `chook` takes the whole window: the tab bar on top, the start header (version, provider, model, folder, and the rows `mode`, `sandbox`, `network`, `commands`, `helpers`), the side pane (helpers, tasks, memory, context and cost; `setup.sh` has it open from the start), the input box, the status line and the hint bar.
2. "the egg tests fail, fix them please": the model writes a task list of four steps, shown above the input box and in the side pane, and ticks it off; `python3 check.py` runs with its lines going by live (one test fails), the model reads `coop/eggs.py`, fixes the off-by-one (the diff is shown), runs the tests again. "and keep the answer short", typed meanwhile, is queued and reaches the model after its current step, which answers in one line. Both messages stand out with the accent `›` and a tinted band.
3. "hatch a helper to write the usage docs": the helper `docs` starts in its own copy. Its row under the status line shows its task and what it does right now: it claims the README on the team board and asks the lead "eggs or ova?" (`?`), the lead answers, it reads the README, posts the decision on the board and writes the section. Its row then sums up the result (`finished · 1 file changed · ...`), and the lead lists the board entries.
4. "how do I add a folder to this project?": the model looks it up with `chook_help` and answers with `/add-dir` and `chook project new`. Meanwhile, ten seconds after it finished, the helper's row leaves the list under the box.
5. Alt+2: the Agents tab still lists the finished helper with its changed file. Esc.

### Changing the story

The answers live in `mock_server.py`. Which one comes next depends only on the request: the words of the last question pick the script (`folder`, `hatch` or `helper`, `fail` or `fix`), and the number of tool rounds since that question picks the step. A message typed while chook works arrives as a user message with chook's mark in front (`STEERED_MARK`); it does not start a new script, it only changes the answer (`short`). The helper is recognised by its tools (`ask_orchestrator`, no `spawn_agent`). The texts of `edit_file` calls must match the files `setup.sh` writes, exactly.

Timing is in two places: the server's pauses before an answer (`THINK_*`) and the tape. chook takes the whole window, so vhs's `Wait+Screen` sees what is on show, and the tape waits for the screen (`4/4 pass.`, `#2 decision`, `then start with`) wherever an answer ends; the `Sleep`s after that are how long a moment stays. The helper is slowed down on purpose (`THINK_HELPER`, `THINK_QUESTION`) so that its row can be read while it works, and the tape waits long enough after the last answer for the finished helper's row to leave the list (ten seconds after it finished).

vhs wants the key after Alt quoted: `Alt+"2"`. The side pane is opened by the config (`[tui] side = true`) rather than by Alt+S: lines printed before the pane opens are cut at its edge, not wrapped again.

Commit dates and names in the demo repository are fixed, so commit hashes are the same in every recording.

To look at single frames of a recording:

```sh
KEEP_RAW=/tmp/raw scripts/demo/record.sh
ffmpeg -i /tmp/raw/demo.gif -vf fps=1 /tmp/frame-%03d.png
```

## The desktop app: `docs/assets/gui-demo.gif`

It shows chook-gui, in the README's section on the desktop app and at the top of `gui/README.md`. It is recorded from the app itself: `gui/examples/demo` drives the real model, views and input handling (typed text, key presses, clicks) and draws every frame headlessly on a software adapter, as the snapshot tests do. No window opens. The engine on the other end is a scripted stand-in for `chook serve --stdio` (`gui/examples/demo/engine.rs`): it reads the app's JSON-RPC requests and answers with the responses and events the real engine sends (docs/protocol.md), each checked against the protocol's types before the app gets it. Nothing is real: no model, no files, no git.

```sh
scripts/demo/record-gui.sh
```

That builds the example (debug, without debug info), records the frames, and writes the GIF with ffmpeg and gifsicle. It takes under a minute after the build. The app's animations run on the recording's own clock (a fixed step per frame), so they come out the same every time.

Needs `cargo`, `ffmpeg`, `gifsicle` and a software GPU adapter (Mesa's lavapipe or llvmpipe). The fonts are the app's embedded ones plus two fallbacks for arrows and emoji, from Debian's `fonts-dejavu-core` and `fonts-noto-color-emoji`; nothing else on the machine changes the picture. Linux only: the demo gives itself a home folder through `HOME`, so the project shows as `~/projects/coop`.

| Variable | Meaning |
|---|---|
| `KEEP_FRAMES=dir` | keep the frames (one PNG per distinct frame) and `frames.ffconcat`, their durations for ffmpeg |
| `CHOOK_DEMO_FONTS=a.ttf:b.ttf` | other fallback fonts |
| `DEMO_TIMES=1` | print when each wait of the story ended, to tune its length |

How it stays the same from run to run: time moves in fixed steps of 50 ms per frame, not with the clock; the caret does not blink and tooltips stay away (both follow the wall clock); the typing rhythm and the streaming of answers come from fixed pseudo-random sequences. Identical frames are merged into one longer frame, so pauses cost almost nothing in the file.

What the recorder adds on top of the app: the mouse pointer and a ring where it clicks, and a caption for each shortcut (Ctrl+G, Esc, ...) in the bottom left corner.

### The story

1. The start screen; a click on the recent folder `coop`.
2. The splash: the chick, the version, a chicken fact, the sandbox report.
3. "Henrietta shows 0 eggs. Fix and test it": reasoning, a task list of three steps, a read and a search, the change asks first on a card in the conversation and is answered with its compact Yes button; `cargo test` runs in a card with its output and its Stop button, the steps tick off, the answer streams in.
4. The wheel scrolls back up to the lines of work; a click on `api/src/eggs.rs` in one of them opens the file in the editor beside the conversation (tabs, path, line numbers, Rust in colour, the status bar). Ctrl+F and `today`: every match marked and counted. Esc closes the search bar, Esc again puts the editor away.
5. A click on the memory button: the memory view with 2,412 notes, the layers and filters with their counts on the left, the table in the middle. A click on the layer "project coop", a click on the column "Changed" (newest first), a click on a row: the note's text, links, topics and history on the right. Shift and a click select four notes: the bar with what can be done to all of them.
6. The speech bubble in the header: back to the conversation.
7. A click on "sandboxed" on the status line: the sandbox popover with the lock, the folders, the commands' network and the protection of `.git`. Esc.
8. The ☰ menu, "About chook": Settings › About with the versions of the app and of chook, how it was installed and the update status.

The recording lasts about 40 seconds and the GIF is about 2.4 MB.

### Changing it

The story, with how long each moment stays on screen, is `story()` in `gui/examples/demo/main.rs`; the answers, events and their timing are in `engine.rs`; the memory's notes, a few written by hand and the rest made from word lists, and how `memory/list` filters, sorts and pages them, are in `notes.rs`. The recorder also answers what the window's glue would ask chook (`chook version --json` for About, `chook config show --json` for Settings). The story waits for states of the app (an approval on show, the answer done, a popover open) rather than for fixed times, so the engine's timing can change without breaking it; a wait that lasts longer than 30 seconds of recording time stops the recorder with the name of what it waited for.

To look at single frames, keep them: `KEEP_FRAMES=/tmp/frames scripts/demo/record-gui.sh`; the PNGs are numbered in order and `frames.ffconcat` says how long each one stays.
