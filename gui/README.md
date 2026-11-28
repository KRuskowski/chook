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

**Resumed conversations** are shown in full: after `session/resume` (or `chook-gui DIR -- -c`) the app asks `session/history` for the stored messages and rebuilds the questions, answers and tool lines.

## Packaging (sketch)

`scripts/package-gui.sh` is a first take on packages; it is not part of `scripts/release.sh` or the release workflow yet.

- **Linux .deb** (`scripts/package-gui.sh deb`): `chook-gui_<version>-1_amd64.deb`, built for glibc (`x86_64-unknown-linux-gnu`), with `packaging/linux/chook-gui.desktop` (icon `chook`, `StartupWMClass=chook-gui`, matching the window's app id). It depends on `chook`, whose package installs the program and the icon. The binary cannot be static like chook's: winit and wgpu open the Wayland/X11 and Vulkan/GL libraries at run time, which musl's static linking does not allow. `ldd` shows only libc, libm, libgcc_s and the dynamic loader; the rest is loaded on demand.
- **Windows** (`scripts/package-gui.sh windows`): `cargo zigbuild --target x86_64-pc-windows-gnu` compiles everything, wgpu and winit included. Linking failed once: wgpu's DX12 backend links `d3dcompiler`, and zig's MinGW files have no import library for it. The script makes one from `packaging/windows/chook-gui-d3dcompiler.def` with `zig dlltool` (the DLL, `d3dcompiler_47.dll`, comes with Windows 8.1 and later); with it the build links and gives a 16 MB `chook-gui.exe` (PE32+, GUI subsystem). Not done: the icon inside the .exe (embed-resource, as for chook.exe), an installer, and running it on Windows at all; the build is only cross-compiled.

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
| Ctrl+Shift+W | Workspaces: every helper workspace of the project with state, repositories, branch, commits ahead/behind, changes, size and age; the highlighted one with its files per repository; watch, merge (through the approval dialog, grouped by repository), resume, rename, drop and prune (both ask first). ↑↓ choose, Enter watches |
| Ctrl+Tab, Ctrl+Shift+Tab | Next / previous tab (main session, helpers) |
| Right click | On a message or code block: Copy, Select all, Copy code block |
| Ctrl+A, Ctrl+C | After clicking into the conversation: select all of it (across messages), copy |

Hovering a button or a piece of the status line shows what it does; the model, effort, mode and notes in the status line also open their picker (or switch the mode) when clicked.

## Tests

```sh
cd gui
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

- Model and transcript tests run scripted JSON-RPC lines through the state machine.
- `tests/snapshots.rs` renders the main screens headlessly on a software adapter (`force_fallback_adapter`; `WGPU_ADAPTER_NAME=llvmpipe` pins one) and compares them with the screenshots in `docs/`. `CHOOK_GUI_BLESS=1` rewrites the images. Without any adapter the snapshots are skipped with a note.
- `tests/e2e.rs` builds this repository's `chook` (or takes `CHOOK_BIN`), starts `chook serve --stdio` against a mock provider, sends a message from the composer, answers the approval with `y` and checks the written file; then it starts a new conversation, resumes the first and checks that it comes back in full, and opens the workspace manager (the test folder is no git repository, so it says why there are none).

No test opens a window.

## Screens

| | |
| --- | --- |
| ![Splash with the sandbox report](docs/splash.png) | ![Approval](docs/approval.png) |
| ![Model picker](docs/models.png) | ![Helper tab](docs/helper.png) |
| ![Memory](docs/memory.png) | ![Keeping a helper's notes](docs/approval-choices.png) |
| ![A helper asks](docs/approval-helper.png) | ![Start screen](docs/start.png) |
| ![A resumed conversation](docs/resumed.png) | ![Right-click menu on a code block](docs/menu.png) |
| ![Editing a note](docs/memory-edit.png) | ![Workspaces](docs/workspaces.png) |
| ![Merging two repositories](docs/merge-repos.png) | |
