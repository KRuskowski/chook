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
