# Commands

The model can run commands: build the project, run its tests, linters, git and scripts, and look at what they print, so that it can check its own work instead of guessing. Every command runs in a sandbox that holds it in the project folder, with the internet over HTTPS (as chook itself has it) unless you switch it off, and nothing it starts outlives it.

```
 ● ran `cargo test -p parser`
   ⎿ exit 101 · 4.2 s · 38 lines
     test tokens::empty ... FAILED
     failures:
         tokens::empty
     test result: FAILED. 11 passed; 1 failed
     … 34 more lines · Ctrl+O shows all
```

## What the model gets

| Tool | What it does |
|------|--------------|
| `run_command` | Runs a command line (`command`) in the project folder, or in a folder of it (`cwd`; in a project of several folders a path starting with a folder's name, `web/client`, and by default the first folder), and returns the exit code, how long it took and its output: stdout and stderr together, in the order they came. Stopped after 120 seconds unless the call asks for another limit (`timeout`, at most 600). With `background: true` it returns right away and the command keeps running: a dev server, a watcher. |
| `command_output` | The output of a command (a background one, mostly) since the model last looked, or from a byte offset (`since`), and whether it still runs. |
| `stop_command` | Stops a command and everything it started. |

The model is told that it runs in a sandbox, what it can reach, what network it has (and that SSH does not work), to prefer short and focused commands, not to run destructive commands unless you ask, and to run the build or the tests after a change and report what they said. In a [helper's](subagents.md) copy of the project, commands run in that copy: the natural place for builds and tests while the helper works. Helpers are told to test before they finish and to say in their summary which commands they ran and with what result; the orchestrator asks for that when it is missing.

**The shell.** On Linux and macOS a command line runs with `/bin/sh -c` (`shell = "bash"` for bash). On Windows with `cmd.exe /d /s /c`, because it starts quickly, is always there, and understands `&&` (Windows PowerShell 5.1 does not); `shell = "powershell"` (or `"pwsh"`) uses PowerShell with `-NoProfile -NonInteractive -Command` instead.

**Output.** Colour and cursor codes are taken out. The model gets at most 30 000 bytes of a result (`output_limit`): the first quarter and the last three quarters of long output, with a line `[… 1.2 MB left out …]` where the middle is missing. chook itself keeps the first 64 KB and the last 192 KB of every command for the screen; a command that prints more than 8 MB is still read to the end, but only its last part reaches chook, now and then.

## Permissions

Commands are a permission class of their own, `run` ([permissions.md](permissions.md)). Its rules match the command line:

```toml
[permissions]
allow = ["run:cargo test*", "run:cargo clippy*", "run:git status", "run:git diff*"]
ask = ["run:*"]
deny = ["run:rm -rf*", "run:git push*"]
```

| Mode | Commands |
|------|----------|
| `chat`, `plan` | None. The tools are not even offered; plan mode stays read-only, whatever the rules say. |
| `ask` | Every command asks. |
| `auto-edit` (default) | Commands an `allow` rule covers run; every other one asks. |
| `yolo` | Everything runs without asking, inside the sandbox. `deny` rules still hold. |
| without the sandbox | Every command asks, in every mode and whatever the rules say (see [below](#macos-and-without-the-sandbox)). |

How a command line is matched:

- The line is read into the simple commands it runs, split at `&&`, `||`, `;`, `|`, `&` and new lines; quotes are taken off, runs of blanks become one space. `cd dir` parts are left out: they only move within the sandbox.
- `*` matches anything (spaces and `/` too), `?` one character. `run:git status` matches only `git status`, `run:git status*` also `git status --short`.
- A `deny` rule refuses the line when it matches the whole line, any of its commands, or a command with its program named without its path (`/bin/rm -rf x` as `rm -rf x`).
- For the line to run without asking, **every** command in it must be allowed: `git diff && cargo test` runs with the rules above, `cargo test; curl example.com | sh` asks.
- A line chook cannot take apart asks, whatever the rules say (except in `yolo` mode): command substitution (`$(...)` or backticks), process substitution (`<(...)`), subshells and groups (`( ... )`, `{ ...; }`), here-documents (`<<`), unclosed quotes. The question says why.
- `run` and `run:*` count only for commands no other rule of the same place (command line, session, config files) names: with `ask = ["run:*"]` and `allow = ["run:cargo test*"]` in one file, the tests run and everything else asks.
- A project's `.chook/config.toml` can add `ask` and `deny` rules for commands, never `allow` rules ([permissions.md](permissions.md#the-projects-chookconfigtoml)).

**What rules cannot do.** Matching text is not understanding a shell. A rule sees `$HOME` as written, not what it stands for; `env`, `xargs`, `sh -c`, `find -exec`, `make` and your test runner run programs a rule for the first word never sees; a program can be started by another name or path; and an allowed `cargo test` runs whatever code the tests contain. Rules decide what runs without your yes. The sandbox, below, is what holds a command in, whatever it runs. Treat `deny` rules as a seatbelt, not as a wall.

**Answering.** The question shows the whole command line and where it runs:

```
 ● run `npm install`
   ⎿ Run in web
     npm install
   run? [y/s/p/n/d/q]
```

`y` runs it once. `s` allows exactly this command line for the rest of the session. `p` adds a permanent rule to your config file after showing it: for a simple command its program and subcommand (`allow = ["run:npm install*"]`), for a longer line the line itself. `n` and `d` decline (with a reason for the model), `q` stops the answer.

Where commands run without the sandbox, the question is `run? [y/n/d/q]`: `s` and `p` could never take effect there (every command asks), so they are not offered ([below](#macos-and-without-the-sandbox)).

**The audit log** records every command with the decision, your answer, the folder, the exit code and how long it ran:

```json
{"time":"2026-11-29T10:02:11.402Z","tool":"run_command","paths":[],"outcome":"approved","bytes":2210,"decision":"allow","rule":"allow run:cargo test*","source":"user /home/me/.config/chook/config.toml:4","command":"cargo test -p parser","cwd":".","id":3,"exit":101,"ended":"exit 101","duration_ms":4210}
```

## The sandbox

The session itself cannot start programs: on Linux its Landlock lock forbids it, on Windows its job allows one process. So before the lock goes on, chook starts a third copy of itself, the *runner*, which confines itself with rules made for commands, and from then on only starts, watches and ends commands. The model's text never reaches the [supervisor](subagents.md#why-a-supervisor), which stays as strict as before.

What a command can reach:

| | |
|---|---|
| The project folder, and every folder of a [project of several](projects.md) (and the extra folders of `[sandbox] extra_write`) | read, change, run programs; a read-only folder only read and run |
| The repository's `.git` folder (and that of each repository in the project) | read and change (commit, branch, stash, check out), except its hooks and settings, which stay read only on Linux (see below) |
| A temporary folder of the session, in chook's own temporary folder ([architecture.md](architecture.md#temporary-files)), which is also the commands' home folder (`HOME`, `TMPDIR`) | read, change; emptied when the session ends, removed with the session's temporary folder |
| The system's programs and libraries (`/usr`, `/bin`, `/lib*`, `/opt`, `/nix`; on Windows `C:\Windows` and `C:\Program Files`) | read, run |
| Toolchains in your home folder, where they exist: `~/.cargo/bin`, `~/.rustup`, `~/.local/bin`, `~/.local/lib`, `~/.nvm`, `~/.volta`, `~/.bun`, `~/.deno`, `~/.pyenv`, `~/.rbenv`, `~/.sdkman/candidates`, `~/go/bin`, `~/.dotnet`, `~/.elan`, `~/.ghcup/bin`, and the folders of `[run] read` | read, run |
| Package caches and the git config: `~/.cargo/registry`, `~/.cargo/git`, `~/.cargo/config.toml`, `~/go/pkg/mod`, `~/.gitconfig`, `~/.config/git/config` | read only (cargo's lock files in `~/.cargo` can be written) |
| `/etc`, except its secrets (`shadow`, `sudoers`, `ssh`, network and VPN credentials, ...); `/proc`; the CPU and cgroup files in `/sys`; `/dev/null`, `/dev/zero`, `/dev/random`, `/dev/urandom` | read only (the devices read and write) |
| Everything else of your home folder: `~/.ssh`, `~/.gnupg`, cloud credentials, `~/.cargo/credentials.toml`, `~/.npmrc`, your documents | nothing |
| chook's own config, keys, conversations, audit log and memory, even inside the project | nothing |

Because a package cache is shared with everything you build yourself, commands may read it but never change it: a command that could plant code in `~/.cargo/registry` would run that code outside the sandbox the next time you build. That holds with the network on too. So cargo and Go build with what is downloaded already, and a build that needs a crate or module that is not in the cache yet fails (`cargo fetch` and `go mod download` fail the same way): run that one download yourself in your own shell (`cargo fetch` in the project), and the commands find it from then on. npm and pip keep their caches in the commands' own home folder, so `npm install` and `pip install` download (with the network on) into the project and a cache that is emptied with the session. Without network chook sets `CARGO_NET_OFFLINE=true`, so cargo says plainly that it is offline.

**Network.** `[run] network`:

- `"provider"` (the default): HTTPS. TCP only to port 443, DNS (53), and your provider's and a configured proxy's ports: the same reach as chook itself. Note that port 443 is all of HTTPS, any site. `git clone https://...`, `npm install`, `pip install` and `curl https://...` work; SSH (port 22) does not, nor a server on another port. On Windows this means the whole network, as for the session (an AppContainer gets the network as a whole or not at all).
- `"none"`: no network at all, except for the commands of `network_commands` (below). On Linux no TCP (Landlock) and no Internet sockets of any kind, UDP included (a seccomp filter); on Windows the commands' AppContainer has no network capability, so not even `localhost` can be reached. Tests that open local ports need `"any"`.
- `"any"`: not restricted.

**Network for some commands.** `[run] network_commands` lists commands that get HTTPS (as with `"provider"`) even when `network = "none"`. Each entry is matched like a `run` rule ([Permissions](#permissions)): against the command with its words joined by one space, `*` for anything. For a line of several commands, **every** command in it must match one entry (`git clone URL && cargo build` stays offline unless `cargo build` is listed too); pipes into programs that only pass text along (`head`, `tail`, `grep`, `wc`, `cat`, `cut`, `tr`, `echo`, `true`) do not count, so `git clone URL 2>&1 | tail -5` matches `git clone*`. A line chook cannot take apart (`$(...)`, subshells) never gets the network this way, nor a program named by its path (`/usr/bin/git clone`). The default list is git's commands that read from a server:

```toml
[run]
network = "none"
network_commands = ["git clone*", "git fetch*", "git pull*", "git ls-remote*", "git submodule update*"]
```

`git push` is not in it: what goes out is yours to send. Add `"git push*"` if you want the model to push. More examples: `"npm install*"`, `"npm ci"`, `"pip install*"`, `"cargo fetch"` (which still cannot write the shared cache, see above), `"curl https://*"`. On Linux each command gets its own network: the runner holds the most a command may get, and each command enters a sandbox of its own with its share. On Windows one AppContainer runs all of the commands, and it has the network or not: there `network_commands` cannot give single commands the network; set `network` instead.

**When a command needs the internet.** When a command fails without the network it needed (a host name that did not resolve, a connection the sandbox refused, cargo told to stay offline; chook reads that from the command's output), chook asks:

```
 ● network for `git clone https://github.com/KRuskowski/chook`
   ⎿ This command needs the internet (HTTPS and DNS): it failed with no network (fatal: unable to access 'https://github.com/KRuskowski/chook/': Could not resolve host: github.com). Run it again with network: TCP only to ports 443, 53?
   run again with the network? [y/s/p/n/q]
```

`y` runs it again with the network, once. `s` gives it (its program and subcommand, `git clone*`) the network for the rest of the session. `p` adds it to `network_commands` in your config file, so later sessions give it the network too. `n` keeps it offline and tells the model so; `q` stops the answer. The desktop app asks with the same card and keys as for other approvals. A command that had HTTPS and still could not connect (SSH on port 22, a local server on another port) can be run once more with every port, after a second question (`y`, `s` or `n`; that is never written to the config). Nobody to ask (a script, `chook -q` without a terminal) means no: the command stays offline and the model is told why. Where single commands cannot get the network (Windows, macOS), the model is told that the command seems to have needed it.

In `yolo` mode chook does not ask: it runs the command again with HTTPS at once and, when that was not enough either, once more with every port, and says so in a notice, for example: "`git ls-remote …` failed for want of the network (…); ran it again with network: TCP only to ports 443, 53 without asking (yolo mode)". That is at most once per step, never beyond what the project's `.chook/config.toml` allows (with its `network = "none"` the command stays offline and the model is told why), never for SSH, and never written to your config file. The same holds for the commands of [helpers](subagents.md): a helper asks, and your session answers by your mode.

**No SSH.** Commands cannot use SSH: port 22 is closed unless you allow every port, and they have neither your SSH agent nor your keys (`~/.ssh` is out of reach). Clone over HTTPS instead (`git clone https://github.com/owner/repo`); for a private repository, clone it yourself or use a token you put in `[run] env` deliberately.

**The environment** is built anew for commands, from a list: `PATH`, the locale (`LANG`, `LC_*`), `TZ`, `USER`, compiler settings (`CC`, `CFLAGS`, `RUSTFLAGS`, `PKG_CONFIG_PATH`, ...), `JAVA_HOME`, `GOROOT`, `VIRTUAL_ENV`, certificate settings, the proxy variables when the network is on, and on Windows the system's own variables. Toolchains keep finding their homes (`CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`, `NVM_DIR`, `PYENV_ROOT`, `GIT_CONFIG_GLOBAL`). Nothing whose name looks like a key, token, password or session, none of chook's own variables, no agent sockets (`SSH_AUTH_SOCK`), no session bus. `[run] env` adds variables: `"RUST_LOG"` takes yours, `"RUST_LOG=debug"` sets one. Only list a secret there if you want every command the model runs to have it.

**Process trees.** A command runs with all it starts in a tree of its own, which cannot outlive it: when the command's shell ends, everything it left behind (a background job, a daemon that detached itself) is killed; so is everything on a timeout, on `stop_command`, `/stop`, the desktop app's Stop button, Ctrl+C (Esc in the desktop app), and when the session ends or dies. Use `background: true` for programs that should keep running; they end with the session.

### Linux

- **Landlock** with execution allowed only in the folders above (ABI 1, Linux 5.13; moving files between folders needs ABI 2, Linux 5.19). TCP per the network setting (ABI 4, Linux 6.7). From ABI 6 (Linux 6.12), signals and abstract Unix sockets are scoped: a command cannot signal or talk to your other programs, not even to the runner.
- **A seccomp filter** against what Landlock does not hold on today's kernels: Unix sockets (no session bus, so no way to have systemd start something outside; no SSH or GnuPG agent; no container daemon), Internet sockets when the network is off, new user namespaces, io_uring, kernel keyrings, BPF and perf events, and system calls of other architectures.
- **The hooks and settings of `.git` read only**, through a mount namespace of the runner's own, where the system allows unprivileged user namespaces (see below; on Ubuntu 23.10 and later, an AppArmor profile must allow them, see [Ubuntu and AppArmor](#ubuntu-and-apparmor)).
- **A pid namespace per command** where the system allows unprivileged user namespaces (most do): the command's first process is its namespace's init, and when it ends the kernel kills everything left in it. Elsewhere, its own session and process group, and the runner as the *child subreaper* takes back whatever detaches itself and kills it.
- Each command runs in a Landlock domain nested in the runner's, so it cannot signal or trace the runner, read its memory, or reach the session's environment (where the API key may be).

### Ubuntu and AppArmor

Ubuntu 23.10 and later (24.04 LTS included) give a program user namespaces only when an AppArmor profile allows it (`kernel.apparmor_restrict_unprivileged_userns = 1`); Chrome, Firefox and other programs with a sandbox of their own come with such a profile. Without one, chook's runner gets no user namespace: commands can change the repositories' `.git`, and what a command detaches from itself is caught through its process group instead of a pid namespace. Landlock, the seccomp filter and everything else above still hold. The startup line then says so:

```
commands: Landlock ABI 4, no network, .git is not protected: AppArmor blocks user namespaces for chook (see "Ubuntu and AppArmor" in chook's docs/commands.md)
```

How to allow them, depending on how chook is installed:

- **The Debian package** does it for you: it installs the profile `/etc/apparmor.d/chook` for `/usr/bin/chook` and loads it, on systems with AppArmor 4 (Ubuntu 23.10 and later, Debian 13). `sudo apt remove chook` unloads and removes it again. If you install AppArmor after chook, `sudo apt install --reinstall chook` adds the profile.
- **The tar.gz, Cargo, or a build of your own**: a profile for the path where chook is. This writes and loads one (run it again when you move chook):

  ```sh
  printf 'abi <abi/4.0>,\ninclude <tunables/global>\nprofile chook %s flags=(unconfined) {\n  userns,\n}\n' "$(readlink -f "$(command -v chook)")" | sudo tee /etc/apparmor.d/chook && sudo apparmor_parser -r /etc/apparmor.d/chook
  ```

  It is the profile the Debian package installs ([packaging/linux/apparmor/chook](../packaging/linux/apparmor/chook)) with your path: it confines chook in no way and only allows it user namespaces. `sudo apparmor_parser -R /etc/apparmor.d/chook && sudo rm /etc/apparmor.d/chook` takes it away.
- **The AppImage** runs chook from a different folder each time (where it mounts itself), which a profile cannot name safely. Use the Debian package or the tar.gz where `.git` must be protected.
- **For every program at once**, `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` (until the next restart; a file in `/etc/sysctl.d/` keeps it). That undoes a protection Ubuntu switched on deliberately, so a profile for chook is the better choice.

### Windows

The chook outside the sandbox (the *warden*) starts the runner in an AppContainer of its own, `chook.run.<pid>.<random>`, opened exactly to the folders above, in a job object that kills everything in it when the session ends, allows no breaking away and at most 512 processes. The session's AppContainer and the runner's are different, so commands cannot reach chook's data folder, which the session can. Each command runs in a job of its own, nested in the runner's; ending that job ends the command's whole tree. Opening the toolchain folders costs time like the project folder does (about a second per 20 000 files) when the session starts and ends, which `~/.rustup` can make noticeable; the startup line says so when it takes longer than a second.

### macOS, and without the sandbox

macOS has no sandbox for chook yet, and `--no-lockdown` (or `landlock = false`, `appcontainer = false`) switches it off everywhere. Commands then run as you, with your rights, and so **every command asks**, whatever the mode and the rules say (helpers' commands come to you as questions too). The startup line says `commands: not confined … (each one asks)`, and the question before each command says `runs without the sandbox: chook asks for every such command`. It offers only `y` (run it this once), `n`, `d` and `q`: no `s` for the session and no `p` for a rule in your config, since no rule lets such a command run without asking. The same holds for the desktop app's buttons and for programs that drive chook (the request carries `unconfined: true`; a `session` or `permanent` answer is refused). A command still gets the scrubbed environment and its own process group, which is killed when it ends.

### What it does not cover

- **The project itself.** A command can change any file in the project; code it wrote runs unconfined when you run it yourself (a build script, a test, a `Makefile`). Review what changed, as you would after any tool that edits files.
- **Protecting `.git`; on Windows, and on Linux without user namespaces, it is not.** On Linux, chook keeps what git runs programs from or takes settings from read only for commands (bind mounts in a mount namespace of the runner's own), so that a command cannot leave a git hook or a git setting that git would run later outside the sandbox, when you, or chook's merge of a helper, run git:
  - `.git/hooks/`;
  - `.git/config` (and `config.worktree`): `core.hooksPath`, `core.fsmonitor`, `core.sshCommand`, aliases, credential helpers, `include.path`, and the filter, diff and merge drivers that `.gitattributes` may name. A `.gitattributes` in the project can only name a driver; what it runs is defined in a config, which stays read only (as do `~/.gitconfig` and `/etc/gitconfig`);
  - `.git/info/` (`info/attributes`, which names drivers like `.gitattributes`, and `info/exclude`);
  - the same in the repositories of submodules (`.git/modules/*`) and of linked worktrees (`.git/worktrees/*`, with their `commondir`);
  - a `commondir` a command creates in `.git` (it would make git read the settings and hooks of another folder) is removed by chook when the command ends, and the command's output says so.

  Everything else of `.git` can be changed: commands can `git add`, commit, branch, check out, stash, merge, rebase, fetch and pull. What needs a change of `.git/config` fails: `git remote add`, `git config`, a new branch that tracks a remote (`git checkout -b x origin/x`), `git submodule init`, `git push -u`; so do `git sparse-checkout` (it writes `.git/info`) and installing hooks (`git lfs install`, `pre-commit install`). Do those yourself. `chook` creates `.git/hooks` and `.git/info` (empty) when a repository has none, as `git init` does, so that they can be made read only. A repository a command creates or clones (`git clone` into the project, a new submodule) is the command's own: its hooks and settings are not protected, so look at them before you run git in it. Where that cannot be done (Windows, a system without unprivileged user namespaces, Ubuntu without [chook's AppArmor profile](#ubuntu-and-apparmor)) a command could plant such a hook; the startup line then says `.git is not protected` and why (on Windows: `Windows cannot make it read only for commands`): look at `.git/hooks` and `.git/config` after work you did not watch. `protect_git = false` lets commands change `.git` everywhere.
- **What you run later.** Code a command wrote (a build script, a test) runs unconfined when you run it yourself.
- **Other processes' command lines** in `/proc` (Linux): a command can see what other programs were started with, not their environment or memory.
- **`/dev/shm` and `/tmp`** are not shared with commands; programs that insist on `/tmp` itself fail.
- **Kernels without Landlock** (before 5.13, or Landlock switched off): commands are not confined and each one asks.
- **`NUL` on Windows.** Windows lets everyone open the null device `NUL`, but "everyone" does not include programs in an AppContainer, so on most systems a command's `>nul` or `2>nul` fails with "Access is denied" and cmd does not run that command (some systems open `NUL` to AppContainers too; there it works). chook tells the model when this is so, and it then sends unwanted output to a file in `%TEMP%` instead or leaves it alone. Programs that open `NUL` themselves (git and Python do, now and then) get the same error. PowerShell's `$null` and `Out-Null` are not affected.
- **Commands that read the terminal**: there is none; stdin is empty. A command that waits for input waits until its time limit.

## In the chat

- A running command shows its last three lines under its line; when it is done, its last four lines stay under the result, with how many more there are.
- **Ctrl+O** (or `/output`) shows the whole output of the last command; `/output ID` of another one.
- `/commands` lists the commands of the session, running ones first: number, state, time, lines.
- `/stop ID` stops a command, a background one too. Ctrl+C (Esc in the desktop app) stops the command that runs in the foreground, and with it the answer.
- When a background command ends, a line says so, before your next prompt.

The desktop app shows each command as a card: the command, a coloured chip with how it ended, the output in a fixed-width font as it comes (its last twelve lines, or all of it with **Show all**), and a **Stop** button while it runs ([gui/README.md](../gui/README.md)).

## Settings

```toml
[run]
# Offer the command tools at all (default true).
enabled = true
# "provider" (HTTPS and DNS, the default), "none" or "any".
network = "provider"
# Commands that get HTTPS even with network = "none" (see above).
network_commands = ["git clone*", "git fetch*", "git pull*", "git ls-remote*", "git submodule update*"]
# Seconds before a command is stopped, and the most a call may ask for.
timeout = 120
max_timeout = 600
# Most commands in the background at once.
background = 4
# Bytes of output the model gets per result.
output_limit = 30000
# More folders commands may read and run programs from, and more they
# may change.
read = ["~/opt/toolchains"]
write = ["~/scratch"]
# Environment variables: taken from yours, or set.
env = ["RUST_LOG", "RUST_BACKTRACE=1"]
# "sh" (default on Unix), "bash", "cmd" (default on Windows),
# "powershell" or "pwsh".
shell = "sh"
# The hooks and settings of the repositories' .git stay read only for
# commands (Linux).
protect_git = true
```

A project's `.chook/config.toml` may only make this stricter: `enabled = false`, a stricter `network` (its own `network_commands` are ignored), a shorter `timeout` or `max_timeout`, fewer `background` commands, a smaller `output_limit`, `protect_git = true`. Its `read`, `write`, `env` and `shell` are ignored and named in the warning at the start. `chook --permissions` shows the class `run` with its rules.

The desktop app's **Settings › Commands** changes these too, each with a line on what it does: commands on or off, the network (off, only the listed commands, HTTPS, everything), the list of commands with HTTPS, protecting git's hooks and settings, the time limits and the number of background commands ([gui/README.md](../gui/README.md)).

### For the running session

The desktop app's sandbox popover (a click on `sandboxed` in the status line) changes the network, the list and the protection of `.git` for the running session only, and "Use for new sessions" writes them to your config file. Programs that drive chook do the same with `sandbox/set` ([protocol.md](protocol.md#the-sandbox)). What a change takes:

- **The network** is decided for each command, so on Linux a change holds from the next command on, also in the middle of an answer; the model is told the new network with its next request. On Windows one AppContainer runs all commands and has the network or not, so there chook starts again for it (the conversation goes on).
- **Protecting `.git`** is set up when the runner starts (a mount namespace of its own), so switching it starts chook again; on Windows it cannot be protected, and the switch is not offered.
- **A project's `.chook/config.toml`** still only tightens: when it sets `network = "none"` the session can turn the network off or keep it for the listed commands, never give commands HTTPS or everything; when it sets `protect_git = true` the protection stays on. The popover shows such a control greyed out with the file that holds it.
- What the session changed stays when chook starts again in the same session (another folder, say); new sessions and helpers start with the config file's settings.

The startup line says what commands get: `commands: Landlock ABI 7, network: TCP only to ports 443, 53` by default, `commands: Landlock ABI 7, no network (HTTPS for the listed commands: git clone*, git fetch*, ...)` with `network = "none"`.

Commands are not available when chook runs in your whole home folder or in `/` (they would reach all of it; the startup line says so), and in a plain chat (`--chat`).

## Hooks

[Hooks](hooks.md), commands of yours that run on events (after the model edited a file, before a call runs), go through the same runner and the same sandbox, with the same `[run] network` and shell. They are not the model's commands: they need no `run` permission, are not listed by `/commands`, and come as lines of their own.

## For programs that drive chook

`chook serve` reports commands as events (`command_started`, `command_output`, `command_finished`) and has `commands/list`, `commands/output` and `commands/stop` ([protocol.md](protocol.md#commands)).
