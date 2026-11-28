# chook-gui

The desktop app for chook. It shows the conversation as cards with formatted answers and coloured code, asks before changes in a dialog with the diff, picks models, effort and mode, follows helper agents in tabs, resumes saved conversations and shows what chook remembers.

<p align="center"><img src="../docs/assets/gui-demo.gif" alt="chook-gui in action: opening a project, a question typed and answered with formatted text and a highlighted code block, a change approved in a dialog with its diff, a helper agent working live in its own tab and merged across two repositories, the memory, the helper workspaces, the model picker with tiers, effort levels and prices, and a parting chicken fact" width="840"></p>

The animation is recorded from the app itself against a scripted chook (`scripts/demo/record-gui.sh`, see [scripts/demo/README.md](../scripts/demo/README.md#the-desktop-apps-gif)).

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

The reader thread calls a `Wake` callback after every line, which `main.rs` wires to gloomy's `GloomyApp::waker`: the window redraws only when something happens (a line from chook, input, an animation, the caret blinking) and sleeps otherwise.

## Building and running

chook-gui is a Cargo workspace of its own (the repository's root `Cargo.toml` excludes `gui/`), so building the command line program never pulls in wgpu.

```sh
cd gui
cargo build --release
target/release/chook-gui ~/projects/myapp
```

It finds `chook` next to itself, else on `PATH`; `--chook PATH` chooses one. Options after `--` go to `chook serve`, for example `chook-gui ~/app -- --mode ask`. Without a folder it opens a start screen with a path field and the recent folders.

**Resumed conversations** are shown in full: after `session/resume` (or `chook-gui DIR -- -c`) the app asks `session/history` for the stored messages and rebuilds the questions, answers and tool lines.

## Packaging

`scripts/release.sh` builds the app's release files next to chook's, through `scripts/package-gui.sh` and `scripts/package-msi.sh`; the release workflow runs the same scripts and tests the packages.

- **Windows installer**: chook's MSI (`chook-<version>-x86_64.msi`) installs `chook-gui.exe` next to `chook.exe` and adds a second Start menu entry, "chook desktop", which starts the app without a console window. `scripts/test-msi.ps1` checks both entries, `chook-gui --version` and that uninstalling removes them.
- **Windows zip** (`chook-gui-<version>-x86_64-windows.zip`): `chook-gui.exe` with `chook.exe` next to it.
- **Linux .deb** (`chook-gui_<version>-1_amd64.deb`), with `packaging/linux/chook-gui.desktop` (icon `chook`, `StartupWMClass=chook-gui`, matching the window's app id). It depends on `chook`, whose package installs the program and the icon, and on the libraries the app opens at run time. `scripts/test-deb.sh` installs it with chook's package in clean Debian and Ubuntu containers.
- **Linux tarball** (`chook-gui-<version>-x86_64-linux.tar.gz`): `chook-gui` with `chook` next to it, the desktop entry and the icon.

How the binaries are built (`scripts/lib.sh`):

- **Linux**: the binary cannot be static like chook's: winit and wgpu open the Wayland/X11 and Vulkan/GL libraries at run time, which musl's static linking does not allow. `cargo zigbuild --target x86_64-unknown-linux-gnu.2.31` links it against glibc 2.31, so it runs on Debian 11, Ubuntu 20.04 and newer; it links only libc, libm, libpthread, libdl and the dynamic loader. `scripts/package-gui.sh` fails when a newer glibc symbol or another linked library shows up. Opened at run time: libxkbcommon and libwayland-client for Wayland; libX11, libX11-xcb, libxcb, libXcursor, libXi and libxkbcommon-x11 for X11; libvulkan or libEGL and the driver behind it. The .deb depends on all of them and recommends Mesa's drivers.
- **Windows**: `cargo zigbuild --target x86_64-pc-windows-gnu`. wgpu's DX12 backend links `d3dcompiler`, and zig's MinGW files have no import library for it; the script makes one from `packaging/windows/chook-gui-d3dcompiler.def` with `zig dlltool` (the DLL, `d3dcompiler_47.dll`, comes with Windows 8.1 and later). `build.rs` embeds the chicken icon (`packaging/windows/chook-gui.rc`) as chook's build does for `chook.exe`; without a resource compiler the build only warns. The window itself gets the icon and the app id `chook-gui` at run time. CI also builds the app with MSVC on Windows.

**gloomy dependency.** gloomy comes from https://github.com/KRuskowski/gloomy, pinned to one commit (`rev` in `Cargo.toml`); move `rev` forward to take a newer gloomy.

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
cargo fmt --check -p chook-gui
cargo clippy --all-targets --locked -- -D warnings
GLOOMY_SYSTEM_FONTS=0 cargo test --locked
```

CI runs the same on Ubuntu 24.04 with Mesa's software Vulkan driver (`mesa-vulkan-drivers`), and builds the app on Windows.

- Model and transcript tests run scripted JSON-RPC lines through the state machine.
- `tests/snapshots.rs` renders the main screens headlessly on a software adapter (`force_fallback_adapter`; `WGPU_ADAPTER_NAME=llvmpipe` pins one) and compares them with the screenshots in `docs/`. `CHOOK_GUI_BLESS=1` rewrites the images. Without any adapter the snapshots are skipped with a note, unless `CHOOK_GUI_REQUIRE_ADAPTER=1` is set (as in CI): then they fail.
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
| ![Merging two repositories](docs/merge-repos.png) | ![A conversation](docs/transcript.png) |
