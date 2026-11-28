# chook-gui

The desktop app for chook. It shows the conversation as cards with formatted answers and coloured code, asks before changes in a dialog with the diff, picks models, effort and mode, follows helper agents in tabs, resumes saved conversations and shows what chook remembers.

![A conversation](docs/transcript.png)

## How it works

chook-gui is a separate program. It starts `chook serve --stdio` in the project folder and talks to it in JSON-RPC 2.0, one message per line (see [docs/protocol.md](../docs/protocol.md)). The engine locks itself into the folder with Landlock before it reads anything; chook-gui, which needs the GPU and the display and therefore cannot be locked, has no file tools at all. Everything that touches the project goes through the protocol. The only file chook-gui writes itself is its list of recently opened folders (`chook-gui/recent` in the user's config folder, not chook's own config folder).

```
chook-gui (gloomy, wgpu, winit)          chook serve --stdio (locked)
  model  <- reader thread <- stdout  <-  events, responses
  model  -> outbox        -> stdin   ->  requests
```

| Path | What it holds |
| --- | --- |
| `src/model.rs` | The state machine: protocol lines in, state and requests out. No window, no process, tested with scripted lines. |
| `src/transcript.rs` | A conversation as cards (user, answer, reasoning, tool lines, changes, approvals), built from events. |
| `src/app.rs` | Widget trees, keyboard, mouse and actions on top of the model, still without a window. |
| `src/view.rs`, `src/ui.rs` | The screens and the gloomy widgets. |
| `src/highlight.rs` | Code blocks through syntect with chook's psychotropic theme (`../themes/psychotropic.tmTheme`), diffs by line. |
| `src/rpc.rs` | The child process and its reader threads. |
| `src/start.rs` | Command line, finding `chook`, recent folders. |
| `src/main.rs` | The window. |

The reader thread calls a `Wake` callback after every line. gloomy's event loop still redraws every frame, so it is a no-op for now; once gloomy's `GloomyApp::waker` is available, `main.rs` passes `Arc::new(move || waker.wake())` and the window sleeps while nothing happens.

## Building and running

chook-gui is a Cargo workspace of its own (the repository's root `Cargo.toml` excludes `gui/`), so building the command line program never pulls in wgpu.

```sh
cd gui
cargo build --release
target/release/chook-gui ~/projects/myapp
```

It finds `chook` next to itself, else on `PATH`; `--chook PATH` chooses one. Options after `--` go to `chook serve`, for example `chook-gui ~/app -- --mode ask`. Without a folder it opens a start screen with a path field and the recent folders.

**gloomy dependency.** gloomy is used by path (`../../gloomy`, a checkout next to this repository) while its branch is not published. When it is, `Cargo.toml` switches to a git dependency on `https://github.com/KRuskowski/gloomy`. Until then CI does not build `gui/`: a checkout of chook alone has no gloomy next to it.

## Keys

| Keys | Action |
| --- | --- |
| Enter / Shift+Enter | Send / new line |
| Esc | Stop the running answer (an open approval is answered "stop") |
| y, s, p, n, d | Approval: yes, yes for the session, always (asks to confirm the rule), no, deny with a reason |
| y, s/p, n, d for a helper | A helper's question (its tab shows a dot): p is yes for the helper's session, since a helper cannot add a permanent rule |
| 1 to 9 | Approval with several ways to say yes (keeping a helper's notes for the project or everywhere): pick one |
| Ctrl+M | Model picker: ↑↓ model, ←→ effort, Enter applies |
| Shift+Tab | Next mode (chat, plan, ask, auto-edit, yolo) |
| Ctrl+O / Ctrl+N | Saved conversations (resume, rename) / new conversation |
| Ctrl+Shift+M | Memory: the remembered facts, one in full, forget it or keep it for the project or everywhere |
| Ctrl+Tab, Ctrl+Shift+Tab | Next / previous tab (main session, helpers) |

## Tests

```sh
cd gui
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

- Model and transcript tests run scripted JSON-RPC lines through the state machine.
- `tests/snapshots.rs` renders the main screens headlessly on a software adapter (`force_fallback_adapter`; `WGPU_ADAPTER_NAME=llvmpipe` pins one) and compares them with the screenshots in `docs/`. `CHOOK_GUI_BLESS=1` rewrites the images. Without any adapter the snapshots are skipped with a note.
- `tests/e2e.rs` builds this repository's `chook` (or takes `CHOOK_BIN`), starts `chook serve --stdio` against a mock provider, sends a message from the composer, answers the approval with `y` and checks the written file.

No test opens a window.

## Screens

| | |
| --- | --- |
| ![Splash with the sandbox report](docs/splash.png) | ![Approval](docs/approval.png) |
| ![Model picker](docs/models.png) | ![Helper tab](docs/helper.png) |
| ![Memory](docs/memory.png) | ![Keeping a helper's notes](docs/approval-choices.png) |
| ![A helper asks](docs/approval-helper.png) | ![Start screen](docs/start.png) |
