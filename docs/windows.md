# chook on Windows

chook runs on Windows 10 and 11 with the same features as on Linux. Instead of Linux's Landlock, the operating system locks chook into the project folder with an AppContainer. This page lists what works, how the sandbox works and what it does not cover, and the known limits. Installing is described in the [install guide](install.md#windows-installer-msi).

## What works

Checked on Windows 11 (25H2) with PowerShell 5.1 and cmd.exe:

| Area | Notes |
|---|---|
| Questions from the shell, piped input, colours, Ctrl+C | as on Linux |
| The chat's screen | the fixed input box, status line and helper panel at the bottom, the conversation scrolling above them, resizing the window, `/model`, `/theme`, `/permissions` and the other lists |
| Keys | everything in [tui.md](tui.md#keys): Shift+Tab, Alt+1 … Alt+9, Alt+0, Alt+↑↓ and Ctrl+↑↓, Esc, Alt+Enter and Ctrl+J for a new line, Ctrl+G, Ctrl+C, Ctrl+D |
| Approvals | the question appears in the chat as on Linux; Ctrl+C at the question stops the answer |
| Helper agents | started, watched (Alt+1), talked to, cancelled, merged and dropped; their questions come to the chat; `/workspaces` with all its actions, including a shell in a workspace (`%COMSPEC%`, normally cmd.exe) |
| Memory | the knowledge layers (one database each) and the local model in `%APPDATA%\chook\memory\`, `/memory`, `chook memory` (search, list, edit, stats, `export`, `import`, `fetch-model`, ...) |
| `chook serve --stdio` | for programs that drive chook, including helpers; `scripts/serve-client.py` works with Windows' Python |
| The model's commands | in an AppContainer of their own: the checks of `crates/chook-core/tests/commands_windows.rs` (reading and writing outside, the network, the environment, timeouts, stopping, the end of the session) pass on Windows 11 25H2 |
| Conversations | `chook -c`, `chook --resume`, `/resume` |
| `/login` | keys in the Windows Credential Manager, or in a key file where it cannot be reached (see below) |
| MCP servers | stdio and HTTP servers, `/mcp`, `.mcp.json` with its approval; servers are not sandboxed (see below) |

Use Windows Terminal (the default on Windows 11) for the best rendering. Helper agents need [Git for Windows](https://git-scm.com/download/win) on the `PATH`.

## The sandbox (AppContainer)

On Linux the kernel (Landlock) locks chook into the project folder. On Windows an **AppContainer** does the same: a program in an AppContainer can open none of your files unless they have been opened to it explicitly. The header at the start of the chat says so (`/status` explains each row):

```
     sandbox   AppContainer fully enforced (profile chook.session.4321.9f3a0c12, 2 folders)
     network   not limited to the provider: an AppContainer gets the whole network or none
```

Windows can only put a program into an AppContainer when it starts, so chook starts itself a second time: the chook you started stays outside, opens exactly the folders Landlock allows on Linux to the sandbox, starts the sandboxed chook, waits for it and takes everything back when it ends. You do not see the difference; the chat, Ctrl+C, Ctrl+G, `/login`, piped input and helpers all work as before.

What the sandboxed chook can reach:

| | |
|---|---|
| The project folder | read and change |
| chook's data folder (conversations, audit log, input history, memory, helper workspaces, temporary files) | read and change |
| The extra folders of `[sandbox]` | `extra_read` read only, `extra_write` read and change |
| The folders of a project ([projects.md](projects.md)) | read and change, or read only for a read-only folder |
| Your project definitions (`projects\`) | read only |
| Your themes and your global `CHOOK.md` | read only |
| chook's program | read and run |
| Windows' own system files | read only, as for every AppContainer program |
| Anything else: your other files, your user folder, other drives | nothing |

It cannot start any program either: it runs in a *job object* that allows only one process, kills it when the outer chook ends and cannot be left. Ctrl+G, `/login`, permanent rules, git and helpers go through the *supervisor*, which stays outside, as on Linux ([permissions.md](permissions.md#the-supervisor-what-the-locked-chook-asks-for)).

## Commands

The model's [commands](commands.md) run in a sandbox of their own. The chook outside starts a *runner* in a second AppContainer, `chook.run.…`, opened only to what commands need: the project folder (read, change and run programs), a temporary folder of the session (also the commands' `USERPROFILE`, `APPDATA` and `TEMP`), the usual toolchain folders in your user folder (`.cargo\bin`, `.rustup`, `.cargo\registry` read only, ...) and `.gitconfig`. Windows' own folders and `C:\Program Files` (Git for Windows, Visual Studio's tools) are readable and runnable for every AppContainer program anyway. chook's data folder, which the session's AppContainer may use, is out of the runner's reach, and so are the rest of your user folder, your keys and the Credential Manager. Each command runs with `cmd.exe /d /s /c` (`[run] shell = "powershell"` for PowerShell) in a job object of its own, nested in the runner's job (which keeps the limits for all of them: no breaking away, at most 512 processes, no changing the display or logging off; Windows does not nest a job with such UI limits of its own): when the command ends, times out or is stopped, the job ends everything it started, and when the session ends the runner's job ends all of it; nothing can break away. With `[run] network = "none"` (the default) the runner's AppContainer gets no network capability: no internet, no local network. With `"provider"` or `"any"` it gets the whole network, as the session does. The startup line says `commands: AppContainer chook.run.…, no network`.

Opening the toolchain folders takes time like opening the project does (`~/.rustup` holds tens of thousands of files), at the start and the end of the session; the startup line says how long when it took more than a second. Commands in the runner's AppContainer could open the runner process itself (they share its AppContainer) and end it, which ends their own commands too; they cannot reach the session or anything outside the runner's job.

Details:

- **Your settings and keys.** On Windows chook's config file and key folder lie in its data folder (`%APPDATA%\chook`). So that the sandbox can neither read nor change them, chook makes them stop inheriting access from that folder (they keep exactly the access they had); the same goes for `CHOOK.md`, the `themes` folder, the `projects` folder (your project definitions, readable but not writable for the sandbox, so that a session cannot widen its own next start) and the `sandbox` folder. If one of them does not exist yet, chook creates it (an empty `config.toml` or `CHOOK.md`), so that the sandboxed chook cannot create it instead. `chook --init-config` still fills an empty `config.toml`.
- **How the access is given.** chook adds an entry for the session's AppContainer to the access list of each folder above, which Windows passes on to every file inside, and removes it again when the session ends. This takes about a second per 20 000 files, at the start and at the end. The startup line mentions it when it took longer than a second. Starting chook in your whole home folder or a whole drive is refused for this reason (the session then runs without the sandbox, and says so).
- **Folders added while chook runs.** `/add-dir`, `/remove-dir` and the desktop app's folder list start the session again with the new set: the outer chook takes the old grants back and gives the new ones, and the conversation goes on (see [projects.md](projects.md#why-chook-starts-again-and-what-happens-to-the-conversation)).
- **One AppContainer per session.** Each session and each helper gets its own AppContainer profile (`chook.session.…`, `chook.engine.…`, `chook.helper.…`), so sessions and helpers cannot reach each other's folders. chook deletes the profile when the session ends.
- **After a crash.** chook writes down what it opened before it opens anything, in the `sandbox` folder next to the config file. When chook is killed or the computer crashes, the next chook that starts removes what is left over. Closing the terminal window is handled right away.
- **Temporary files.** The sandboxed chook keeps them in a folder of its own in `%APPDATA%\chook\tmp\`, inside the data folder it may use, never in your `%TEMP%`. It removes the folder when it ends; the chook outside removes what a crashed or killed copy left there, and so does the next chook that starts (see [architecture.md](architecture.md#temporary-files)).
- **Under ssh.** Over an ssh login the sandboxed chook also needs to use the window station and desktop of that login; chook allows it for the session and removes it again.

## What is not confined

- **The network.** The AppContainer may use the whole network (the internet and the local network). `network = "provider"`, which on Linux limits connections to the provider's port, cannot be enforced: Windows offers AppContainers the network only as a whole, and limiting it further would need firewall rules, which need administrator rights.
- **A provider on this computer.** Windows does not let AppContainer programs connect to this computer (`localhost`, `127.0.0.1`, or the computer's own address). With such a provider (Ollama on the same computer, for example) or a proxy there, chook runs without the sandbox and the startup line says why: `AppContainer not enforced (127.0.0.1 is this computer, and Windows does not let programs in an AppContainer connect to it; chook's path checks still apply)`. An administrator could exempt one AppContainer from this rule, but chook uses a new one for every session.
- **The supervisor**, which runs git, your editor and the helpers, is not confined on any system; it accepts only a fixed set of checked requests ([subagents.md](subagents.md#why-a-supervisor)).
- **MCP servers.** The chook outside starts the MCP host before it starts the sandboxed chook and hands it over, as it does with the supervisor, so [MCP servers](mcp.md) work in a sandboxed session. The servers themselves run without a sandbox on Windows (with a small environment of their own and no console window); `/mcp` says `not confined (MCP servers are sandboxed on Linux only)`. An AppContainer for each server would need access entries on the folders of every runtime and cache it uses (Node, Python, npm, uv), which chook does not change. Since the host runs outside the AppContainer, an MCP server on this computer (`http://localhost:...`) can be reached.
- **Hard links** inside the project to files elsewhere share those files' access list, so such a file is opened to the sandbox too, as it is on Linux.
- **Files that do not inherit access** (inheritance switched off by hand) inside the project stay out of reach of the sandbox.

When the sandbox cannot be set up (an old Windows, a policy that forbids AppContainers, a drive without access lists such as FAT), chook says so on the startup line (`AppContainer not enforced (…)`) and runs with its own path checks, as before. It never runs without the sandbox silently.

To switch the sandbox off, set this in your config file, or start chook with `--no-lockdown`:

```toml
[sandbox]
appcontainer = false
```

A project's `.chook/config.toml` cannot switch it off. Without the sandbox, chook's own checks still apply: every path a tool uses is resolved (links included) and must lie inside the project folder or an extra folder of your settings; chook's own settings, keys and data stay out of reach; modes, rules, approvals and the audit log work exactly as on Linux.

Without the sandbox (`appcontainer = false`, `--no-lockdown`, or when it cannot be set up), the model's commands run as you, and so each one asks first, whatever the mode and the rules say. The question says `runs without the sandbox: chook asks for every such command` and offers only `y` (this once), `n`, `d` and `q`, since no rule could let such a command through ([permissions.md](permissions.md#approving-a-call)).

## Files

| What | Where |
|---|---|
| Settings | `%APPDATA%\chook\config.toml` |
| Keys kept in a file | `%APPDATA%\chook\keys\<provider>` |
| Conversations, audit log, input history | `%APPDATA%\chook\` |
| Memory | `%APPDATA%\chook\memory\` |
| Helper workspaces | `%APPDATA%\chook\workspaces\` (setting `workspaces_dir`) |
| Your own themes | `%APPDATA%\chook\themes\` |
| Records of what the sandbox may open, until it ends | `%APPDATA%\chook\sandbox\` |
| The daily look for a new version, downloaded updates until they are installed | `%APPDATA%\chook\update-check.json`, `%APPDATA%\chook\updates\` |
| The mark of running chook processes (see [updates.md](updates.md)) | `%APPDATA%\chook\running.lock` |
| chook's temporary files (the text Ctrl+G opens in your editor, for example), one folder per running chook, removed when it ends | `%APPDATA%\chook\tmp\` |
| The temporary folder Windows gives the sandbox, while it runs (chook does not use it) | `%LOCALAPPDATA%\Packages\chook.…\` |

`CHOOK_CONFIG` and `CHOOK_DATA_DIR` move them, as on Linux.

## The editor (Ctrl+G)

chook opens `%VISUAL%`, else `%EDITOR%`, else Notepad. A program in a folder with spaces needs quotes around its path, and options may follow:

```bat
set EDITOR="C:\Program Files\Notepad++\notepad++.exe" -multiInst -nosession
```

An editor that hands the file to an already open window and returns at once must be told to wait (`code --wait`), otherwise chook reads the file back before you have changed it.

## Keys in the Credential Manager

`/login` and `chook --login` keep keys in the Windows Credential Manager (service `chook`, the provider's name as the account). Windows does not offer the Credential Manager to every kind of login: after an ssh login with a key, in a service, or in a scheduled task that runs without a saved password it cannot be reached. With `key_store = "auto"` (the default) chook then keeps the key in a file of its own in `%APPDATA%\chook\keys\` and finds it there later; `/login` says so when it saves. With `key_store = "keyring"` chook refuses instead and says why.

The sandboxed chook never reads the Credential Manager, the key file or the config file itself: the chook outside reads them (and runs a `key_cmd`) and hands the result in, as chook on Linux reads them before the lock goes on; it also hands in which provider it chose, so a provider whose key only the chook outside can see is used without being the default. `/login` saves through the supervisor.

chook 0.2.9 and earlier did not hand in the provider: with no `default` in the config file, the sandboxed chook looked for a key itself, found none, and stopped with "no provider is set up", although `chook --providers` showed the provider with its key (see [providers.md](providers.md#no-provider-is-set-up)).

## The desktop app

The installer puts the desktop app, `chook-gui.exe`, next to `chook.exe` and adds a **chook desktop** entry to the Start menu that opens it without a console window; the zip `chook-gui-<version>-x86_64-windows.zip` has both programs. The app starts the `chook.exe` next to it and draws with Direct3D 12 or Vulkan. It has the same protection as chook itself on Windows, as described above: the app never touches your files, and the chook behind it runs in an AppContainer that holds it in the project folder. The installer test (`scripts/test-msi.ps1`, also tried on Windows 11) installs, upgrades and removes the app and runs `chook-gui --version`; the window itself has only been tried on Linux so far, not yet on Windows.

## Updates

Installed with the MSI just for you (the default) or from the zip, chook updates itself: it downloads a new version in the background, checks its signature, and installs it the next time it starts while no other chook of yours runs (another session, the desktop app, a helper), or right away with `chook update`. Windows does not let a running program be deleted, but it can be renamed: chook moves its own `chook.exe` and `chook-gui.exe` aside first and then runs the new MSI silently into the same folder (or unpacks the new zip there), so nothing has to be stopped and the `PATH` and Start menu entries stay. The old files are deleted at a later start. The update runs in the chook outside the sandbox, before the AppContainer is set up. Installed for all users (`ALLUSERS=1`), chook never asks for administrator rights: it says that a new version is out, and the administrator or the deployment tool installs it. Details: [updates.md](updates.md).

## Known limits

- The network is not limited to the provider, and a provider on the same computer means no sandbox, as described above.
- The size `/workspaces` shows for a workspace counts files that git shares with your project through hard links in full.
- When git is set to convert line endings (`core.autocrlf = true`, the default of Git for Windows), a merged helper's files get Windows line endings in your project, as with any other git merge there.
- Projects with very many files (a large `node_modules` or build folder) take longer to start and to end, as described above.
