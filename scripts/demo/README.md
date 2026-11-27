# The demo GIF

`docs/assets/demo.gif`, at the top of the README, is recorded from a script, so it can be made again whenever chook's look changes. Nothing in it is real: the model is a scripted mock server, the project is a throwaway git repository, the key is the word `demo`.

## Re-recording

```sh
scripts/demo/record.sh
```

That builds chook (release), records every `*.tape` in this folder and writes the shrunk GIFs to `docs/assets/`. A run takes about a minute and a half. To record a single tape: `scripts/demo/record.sh scripts/demo/demo.tape`.

Needs [vhs](https://github.com/charmbracelet/vhs) (with `ttyd` and a Chromium it can find), `gifsicle`, `python3`, `git` and the Fira Code font. Linux only, since the demo shows agent mode's Landlock lock.

| Variable | Meaning |
|---|---|
| `CHOOK_BIN=path` | record this binary instead of building one |
| `KEEP_RAW=dir` | also keep the unshrunk GIFs, for looking at single frames |
| `LOSSY=n` | gifsicle's `--lossy` level (default 0, lossless); smaller files, but even 30 leaves speckles on the dark background |
| `CHOOK_SEED=n` | another seed for the spinner words and the `/cluck` fact (default 7) |
| `CHOOK_DEMO_DIR=dir` | where the demo world is built (default `/tmp/chook-demo`; the tape expects that path) |

## The parts

| File | What it does |
|---|---|
| `record.sh` | starts the mock server, builds the demo world per tape, runs vhs, shrinks the GIFs, cleans up |
| `setup.sh` | builds the demo world: a copy of the binary, a HOME with chook's config, the `henhouse` project (a tiny Python package with one failing test) and a shell started with a clean environment and a `$ ` prompt |
| `mock_server.py` | an OpenAI-compatible server (standard library only) that streams the scripted answers, tool calls and usage, lists models and reports a made-up LiteLLM budget |
| `demo.tape` | what is typed and how long each moment stays on screen |

## Changing the story

The answers live in `mock_server.py`. Which one comes next depends only on the request: the words of the last message (`test` and `fail` start the bug fix, `chick` or `helper` hatch the helpers, `merge` reviews and merges their work, anything else gets the Rust answer) and which tools the model called last. Helper agents are recognised by their tools (no `spawn_agent`) and their task (`README` or not). The texts of `edit_file` calls must match the files `setup.sh` writes, exactly.

Timing is in two places: the server's pauses before an answer (`THINK_*`) and the `Sleep`s in the tape. If an answer takes longer, give the tape more time after it, or the next line is typed while chook is still busy.

Commit dates and names in the demo repository are fixed, so commit hashes in the merge lines are the same in every recording.

To look at single frames of a recording:

```sh
KEEP_RAW=/tmp/raw scripts/demo/record.sh
ffmpeg -i /tmp/raw/demo.gif -vf fps=2 /tmp/frame-%03d.png
```
