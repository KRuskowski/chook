# chook on Windows

chook runs on Windows 10 and 11 with the same features as on Linux, except for the kernel sandbox. This page lists what works, what is not confined, and the known limits. Installing is described in the [install guide](install.md#windows-installer-msi).

## What works

Checked on Windows 11 (25H2) with PowerShell 5.1 and cmd.exe:

| Area | Notes |
|---|---|
| Questions from the shell, piped input, colours, Ctrl+C | as on Linux |
| The chat's screen | the fixed input box, status line and helper panel at the bottom, the conversation scrolling above them, resizing the window, `/model`, `/theme`, `/permissions` and the other lists |
| Keys | everything in [tui.md](tui.md#keys): Shift+Tab, Alt+1 … Alt+9, Alt+0, Alt+↑↓ and Ctrl+↑↓, Esc, Alt+Enter and Ctrl+J for a new line, Ctrl+G, Ctrl+C, Ctrl+D |
| Approvals | the question appears in the chat as on Linux; Ctrl+C at the question stops the answer |
| Helper agents | started, watched (Alt+1), talked to, cancelled, merged and dropped; their questions come to the chat; `/workspaces` with all its actions, including a shell in a workspace (`%COMSPEC%`, normally cmd.exe) |
| Memory | the database and its `-wal` and `-shm` files in `%APPDATA%\chook\memory\`, `/memory`, `chook --memory stats`, `export` and `import` |
| `chook serve --stdio` | for programs that drive chook, including helpers; `scripts/serve-client.py` works with Windows' Python |
| Conversations | `chook -c`, `chook --resume`, `/resume` |
| `/login` | keys in the Windows Credential Manager, or in a key file where it cannot be reached (see below) |

Use Windows Terminal (the default on Windows 11) for the best rendering. Helper agents need [Git for Windows](https://git-scm.com/download/win) on the `PATH`.

## What is not confined

On Linux the kernel (Landlock) locks chook into the project folder, forbids it to start programs and limits its network connections. Windows has nothing chook can switch on from the inside, so:

- **Your chook session** relies on chook's own checks: every path a tool uses is resolved (links included) and must lie inside the project folder or an extra folder of your settings; chook's own settings, keys and data stay out of reach; modes, rules, approvals and the audit log work exactly as on Linux. The startup line says `Landlock not enforced (Landlock exists only on Linux)`.
- **Helper agents** are ordinary child processes with your user's rights, each working in its own clone and held there by the same path checks. chook says `helpers are not kernel-sandboxed on this system` when it starts them.
- **The network** is not restricted: `network = "provider"` has no effect.
- **The supervisor**, which runs git and starts helpers, is not confined on any system; it accepts only a fixed set of checked requests ([subagents.md](subagents.md#why-a-supervisor)).

There is still no tool that runs commands, on Windows as everywhere else.

## Files

| What | Where |
|---|---|
| Settings | `%APPDATA%\chook\config.toml` |
| Keys kept in a file | `%APPDATA%\chook\keys\<provider>` |
| Conversations, audit log, input history | `%APPDATA%\chook\` |
| Memory | `%APPDATA%\chook\memory\memory.db` |
| Helper workspaces | `%APPDATA%\chook\workspaces\` (setting `workspaces_dir`) |
| Your own themes | `%APPDATA%\chook\themes\` |

`CHOOK_CONFIG` and `CHOOK_DATA_DIR` move them, as on Linux.

## The editor (Ctrl+G)

chook opens `%VISUAL%`, else `%EDITOR%`, else Notepad. A program in a folder with spaces needs quotes around its path, and options may follow:

```bat
set EDITOR="C:\Program Files\Notepad++\notepad++.exe" -multiInst -nosession
```

An editor that hands the file to an already open window and returns at once must be told to wait (`code --wait`), otherwise chook reads the file back before you have changed it.

## Keys in the Credential Manager

`/login` and `chook --login` keep keys in the Windows Credential Manager (service `chook`, the provider's name as the account). Windows does not offer the Credential Manager to every kind of login: after an ssh login with a key, in a service, or in a scheduled task that runs without a saved password it cannot be reached. With `key_store = "auto"` (the default) chook then keeps the key in a file of its own in `%APPDATA%\chook\keys\` and finds it there later; `/login` says so when it saves. With `key_store = "keyring"` chook refuses instead and says why.

## The desktop app

The installer puts the desktop app, `chook-gui.exe`, next to `chook.exe` and adds a **chook desktop** entry to the Start menu that opens it without a console window; the zip `chook-gui-<version>-x86_64-windows.zip` has both programs. The app starts the `chook.exe` next to it and draws with Direct3D 12 or Vulkan. It has the same protection as chook itself on Windows, as described above: the app never touches your files, and chook's own checks hold chook in the project folder. The installer test (`scripts/test-msi.ps1`, also tried on Windows 11) installs, upgrades and removes the app and runs `chook-gui --version`; the window itself has only been tried on Linux so far, not yet on Windows.

## Known limits

- No kernel sandbox, as described above.
- The size `/workspaces` shows for a workspace counts files that git shares with your project through hard links in full.
- When git is set to convert line endings (`core.autocrlf = true`, the default of Git for Windows), a merged helper's files get Windows line endings in your project, as with any other git merge there.
- Every question from the shell in a git repository starts with two short lines on stderr (`helpers are not kernel-sandboxed on this system` and the `Landlock not enforced` line); they say that the sandbox is weaker than on Linux.
