# The demo GIF

`docs/assets/demo.gif`, at the top of the README, is recorded from a script, so it can be made again whenever chook's look changes. Nothing in it is real: the model is a scripted mock server, the project is a throwaway git repository, the key is the word `demo`.

## Re-recording

```sh
scripts/demo/record.sh
```

That builds chook (release), records every `*.tape` in this folder and writes the shrunk GIFs to `docs/assets/`. Recording takes about a minute (plus the build). The GIF runs for about 48 seconds and is about 2 MB. To record a single tape: `scripts/demo/record.sh scripts/demo/demo.tape`.

Needs [vhs](https://github.com/charmbracelet/vhs) (with `ttyd` and a Chromium it can find), `gifsicle`, `python3`, `git` and the Fira Code font. Linux only, since the demo shows the Landlock lock.

| Variable | Meaning |
|---|---|
| `CHOOK_BIN=path` | record this binary instead of building one |
| `KEEP_RAW=dir` | also keep the unshrunk GIFs, for looking at single frames |
| `LOSSY=n` | gifsicle's `--lossy` level (default 0, lossless); smaller files, but even 30 leaves speckles on the dark background |
| `CHOOK_SEED=n` | another seed for the spinner words and the chicken facts (default 7) |
| `CHOOK_DEMO_DIR=dir` | where the demo world is built (default `/tmp/chook-demo`; the tape expects that path) |

## The parts

| File | What it does |
|---|---|
| `record.sh` | starts the mock server, builds the demo world per tape, runs vhs, shrinks the GIFs, cleans up |
| `setup.sh` | builds the demo world: a copy of the binary, a HOME with chook's config (in `ask` mode, so the fix asks before it is applied), the `calc` project inside that HOME (a tiny Python package with one failing test) and a shell started with a clean environment and a `$ ` prompt. Because the project lives in the demo HOME, chook shows it as `~/projects/calc` and the helper's folder as `~/workspaces/...`, so no path of the recording machine appears |
| `mock_server.py` | an OpenAI-compatible server (standard library only) that streams the scripted answers, tool calls and usage, lists models and reports a made-up LiteLLM budget |
| `demo.tape` | what is typed and how long each moment stays on screen; 117 columns by 34 rows |

## The story

1. `chook` starts: the chick hatches, a chicken fact, the coloured status line.
2. A question about evaluating `2 + 3 * 4` without `eval`: a streamed answer with a highlighted code block.
3. "the divide test fails": two reads and an edit, whose diff waits for `y`.
4. "hatch a helper called docs": the model starts a helper with the short name `docs` (one more `y`), and it pecks away in the panel under the status line.
5. Alt+1 opens the helper's view; "add a chicken joke too" goes to the helper, which answers once its task is done. Esc goes back.
6. `/workspaces` lists the finished workspace with its changes; Enter, Enter merges it after one look at the whole diff, and `y`.
7. "remember: I like a chicken pun in every answer": the model saves that for later chats, and `/memory` finds it with a search for `pun`.
8. `/cluck`, for a parting chicken fact.

## Changing the story

The answers live in `mock_server.py`. Which one comes next depends only on the request: the words of the last message (`remember` saves a memory, `fail` starts the fix, `helper` or `hatch` starts the helper, anything else gets the Python answer) and which tools the model called last. The helper is recognised by its tools (no `spawn_agent`); its first message is its task, and any later message is the one typed in its view. The texts of `edit_file` calls must match the files `setup.sh` writes, exactly.

Timing is in two places: the server's pauses before an answer (`THINK_*`) and the `Sleep`s in the tape. If an answer takes longer, give the tape more time after it, or the next line is typed while chook is still busy. The helper is the tight spot: its task takes three slow rounds (`THINK_HELPER`) so that it is still at work when the tape sends it a message, and the tape has to wait for both before it presses Esc.

vhs does not parse `Alt+1`; the tape writes `Alt+"1"`, which sends the same Escape-then-1 that terminals send.

Commit dates and names in the demo repository are fixed, so commit hashes in the merge lines are the same in every recording.

To look at single frames of a recording:

```sh
KEEP_RAW=/tmp/raw scripts/demo/record.sh
ffmpeg -i /tmp/raw/demo.gif -vf fps=2 /tmp/frame-%03d.png
# or one frame, 27 seconds in
ffmpeg -ss 27 -i /tmp/raw/demo.gif -frames:v 1 /tmp/watch.png
```

vhs records with a headless Chromium: no window opens.

## The desktop app's GIF

`docs/assets/gui-demo.gif`, in the README's desktop app section and at the top of `gui/README.md`, shows chook-gui. It is recorded from the app itself: `gui/examples/demo` drives the real model, views and input handling (typed text, key presses, clicks on buttons) and draws every frame headlessly on a software adapter, as the snapshot tests do. No window opens. The engine on the other end is a scripted stand-in for `chook serve --stdio` (`gui/examples/demo/engine.rs`), one per tab: it reads the app's JSON-RPC requests and answers with the responses and events the real engine sends (docs/protocol.md), including approvals that wait for the app's answer and a helper agent working alongside. Nothing is real: no model, no files, no git.

```sh
scripts/demo/record-gui.sh
```

That builds the example (debug, without debug info), records the frames, and writes the GIF with ffmpeg and gifsicle. It takes under a minute after the build. The GIF runs for about 45 seconds at 1100×700 and is about 2.5 MB. The app's animations run on the recording's own clock (a fixed step per frame), so they come out the same every time.

Needs `cargo`, `ffmpeg`, `gifsicle` and a software GPU adapter (Mesa's lavapipe or llvmpipe). The fonts are the app's embedded ones plus two fallbacks for arrows and emoji, from Debian's `fonts-dejavu-core` and `fonts-noto-color-emoji`; nothing else on the machine changes the picture. Linux only: the demo gives itself a home folder through `HOME`, so the project shows as `~/projects/coop`.

| Variable | Meaning |
|---|---|
| `KEEP_FRAMES=dir` | keep the frames (one PNG per distinct frame) and `frames.ffconcat`, their durations for ffmpeg |
| `CHOOK_DEMO_FONTS=a.ttf:b.ttf` | other fallback fonts |
| `DEMO_TIMES=1` | print when each wait of the story ended, to tune its length |

How it stays the same from run to run: time moves in fixed steps of 50 ms per frame, not with the clock; the caret does not blink and tooltips stay away (both follow the wall clock); the typing rhythm and the streaming of answers come from fixed pseudo-random sequences. Every run gives the same frames with the same timing; glyph edges can differ by a few shades, as in the snapshot tests. Identical frames are merged into one longer frame, so pauses cost almost nothing in the file.

What the recorder adds on top of the app: the mouse pointer and a ring where it clicks, and a caption for each shortcut (Ctrl+Tab, Ctrl+M, ...) in the bottom left corner.

### The story

1. The start screen; a click on the recent folder `coop` (two repositories, `api` and `web`).
2. The splash: the chick, a chicken fact, the sandbox report.
3. A question about `eggs_today`: reasoning, two tool lines, a streamed answer with a highlighted Rust block, and an edit whose diff waits on a card in the conversation; a click on its compact "Yes" button with the keycap Y.
4. "hatch a helper for docs": the model starts the helper `docs` and the sidebar comes out with it, its entry pulsing; a click on the entry watches it read, edit and answer.
5. A click on Merge: the merge of both repositories reviewed on a card in the helper's view, unfolded and answered with Y.
6. A click on the workspace `feeder` of an earlier conversation: its view with the repositories and changed files; Ctrl+1 back to chook.
7. Ctrl+T: a new tab with the folder choice; a click on the recent folder `calc` starts a second session with an engine of its own. A message there, then Ctrl+Tab back to `coop`: the question arrives in the tab that is not on show, with a dot on its tab and a notification; its Show button leads there, Y answers it, and Ctrl+W closes the tab (it is still at work, so it asks; Enter).
8. A parting chicken fact, with a chicken.

### Changing it

The story, with how long each moment stays on screen, is `story()` in `gui/examples/demo/main.rs`; the answers, events and their timing are in `engine.rs`. Which answer a message gets depends on its words (`helper` starts the helper, `fact` the chicken fact, anything else the egg fix). The story waits for states of the app (an approval on show, a helper finished) rather than for fixed times, so the engine's timing can change without breaking it; a wait that lasts longer than 30 seconds of recording time stops the recorder with the name of what it waited for.

Toasts are closed before a dialog opens: a toast over a dialog currently shows the dialog's button labels through it (a drawing order issue in gloomy's overlay).

To look at single frames, keep them: `KEEP_FRAMES=/tmp/frames scripts/demo/record-gui.sh`; the PNGs are numbered in order and `frames.ffconcat` says how long each one stays.
