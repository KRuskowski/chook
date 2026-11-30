# Installing chook

Every way to install chook and its desktop app, and how to build it yourself.

Every version on the [releases page](https://github.com/KRuskowski/chook/releases) comes with:

| File | For |
|---|---|
| `chook_<version>-1_amd64.deb`, `chook_<version>-1_arm64.deb` | Debian, Ubuntu and their derivatives (x86_64, ARM64) |
| `chook-<version>-x86_64.msi` | Windows 10 and 11, installer |
| `chook-<version>-x86_64-windows.zip` | Windows 10 and 11, without installing |
| `chook-<version>-x86_64.AppImage` | any Linux distribution (x86_64): chook and the desktop app in one file that updates itself |
| `chook-<version>-aarch64.AppImage` | any Linux distribution (ARM64): chook, without the desktop app |
| `chook-<version>-x86_64-linux.tar.gz`, `chook-<version>-aarch64-linux.tar.gz` | scripts and servers (fully static binary, no updates) |
| `chook-gui_<version>-1_amd64.deb` | the desktop app for Debian 12, Ubuntu 22.04 and newer (x86_64) |
| `chook-gui-<version>-x86_64-windows.zip` | the desktop app for Windows, without installing (the `.msi` already includes it) |
| `chook-gui-<version>-x86_64-linux.tar.gz` | the desktop app for other Linux distributions (x86_64, glibc 2.31 or newer), without updates; the AppImage has it too |
| `SHA256SUMS`, `SHA256SUMS.minisig` | checksums of all of the above, and their signature |

## New versions

Once a day, chook asks GitHub whether a newer release is out and says so under the banner (the desktop app shows a notice). It sends nothing about you. The AppImage, the Windows installer (for you alone) and the Windows zip then update themselves: chook downloads the new version in the background, checks its signature, and installs it the next time it starts while no other chook runs; `chook update` does it right away. The Debian package is updated by apt (see below). [updates.md](updates.md) has the details: what is sent, what is checked, and how to switch it off.

## Check the download

Download `SHA256SUMS` next to the file and compare the checksum. On Linux:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

`SHA256SUMS.minisig` is the signature of `SHA256SUMS` with chook's release key, which chook checks itself before it installs an update. To check it by hand, with [minisign](https://jedisct1.github.io/minisign/) and the key from the repository (`packaging/chook-release.pub`):

```sh
minisign -Vm SHA256SUMS -p chook-release.pub
```

In PowerShell on Windows (prints `True` if the file is intact):

```powershell
$file = 'chook-0.1.0-x86_64.msi'
$line = Select-String -Path SHA256SUMS -SimpleMatch "  $file" | Select-Object -First 1
(Get-FileHash $file -Algorithm SHA256).Hash -eq $line.Line.Split(' ')[0]
```

## Debian and Ubuntu

```sh
sudo apt install ./chook_0.1.0-1_amd64.deb
```

The `./` tells apt to install the file instead of looking the name up online. The package puts `chook` into `/usr/bin`, installs the man page (`man chook`) and tab completion for bash, zsh and fish, adds chook to your desktop's app menu (it opens in a terminal), and works on every Debian and Ubuntu release, old or new, because the program inside is a static binary. On Ubuntu 23.10 and later (and other systems with AppArmor 4) it also installs and loads a small AppArmor profile, `/etc/apparmor.d/chook`, that lets chook use user namespaces, which its sandbox for commands needs to keep the repositories' `.git` read only ([docs/commands.md](commands.md#ubuntu-and-apparmor)); it gives chook no other rights. To remove chook: `sudo apt remove chook` (the profile goes with it).

**Updates through apt.** chook has an apt repository; set it up once, and `sudo apt upgrade` keeps chook (and the desktop app) up to date with the rest of the system:

```sh
sudo install -d -m 755 /etc/apt/keyrings
curl -fsSL https://kruskowski.github.io/chook/apt/chook.gpg | sudo tee /etc/apt/keyrings/chook.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/chook.gpg] https://kruskowski.github.io/chook/apt stable main" | sudo tee /etc/apt/sources.list.d/chook.list
sudo apt update
sudo apt install chook          # and chook-gui for the desktop app
```

The repository is signed with its own key, which apt checks; `signed-by` makes apt trust that key for this repository only. Without the repository, `chook update` downloads the newer package, checks its signature and prints the `sudo apt install ./…` line to install it.

For the desktop app, install its package together with chook's (x86_64 only):

```sh
sudo apt install ./chook_0.1.0-1_amd64.deb ./chook-gui_0.1.0-1_amd64.deb
```

It adds chook-gui to the app menu, with the graphics and keyboard libraries it needs. `sudo apt remove chook-gui` removes it again.

## Windows installer (MSI)

Double-click the `.msi`, or run it from a terminal:

```powershell
msiexec /i chook-0.1.0-x86_64.msi
```

- **Just for you (default):** no administrator rights needed. chook goes into `%LOCALAPPDATA%\Programs\chook` and that folder is added to your own `PATH`. Open a new terminal afterwards and run `chook --version`.
- **Start menu:** the installer adds a **chook** entry. It opens a terminal window in your profile folder with chook running; the window stays open after chook ends, so you can read its messages or start it again. A second entry, **chook desktop**, opens the [desktop app](../README.md#the-desktop-app).
- **For everyone on the computer:** from an administrator terminal, `msiexec /i chook-0.1.0-x86_64.msi ALLUSERS=1`. chook goes into `C:\Program Files\chook` and onto the system `PATH`.
- **Silent install** (scripts, Intune, SCCM and other deployment tools): `msiexec /i chook-0.1.0-x86_64.msi /qn`, plus `ALLUSERS=1` for a per-machine install. Deployment tools that run as SYSTEM need `ALLUSERS=1`, otherwise chook is installed for the SYSTEM account only.
- **Updates:** installed just for you, chook updates itself (see [updates.md](updates.md)): it downloads the new MSI in the background, checks its signature and installs it silently the next time it starts while no other chook runs, or right away with `chook update`. Installed for everyone, chook only says that a new version is out; the administrator installs it. Installing a newer `.msi` by hand replaces the older version in the same scope as well; there is no need to uninstall first.
- **Uninstall:** *Settings → Apps → Installed apps → chook*, or `msiexec /x chook-0.1.0-x86_64.msi /qn`. This also takes the folder off the `PATH` again.
- **PowerShell tab completion:** the installer puts the completion script next to `chook.exe`. To enable it, add this line to your PowerShell profile (`notepad $PROFILE`):

  ```powershell
  . "$env:LOCALAPPDATA\Programs\chook\completions\_chook.ps1"
  ```

  For a per-machine install use `"$env:ProgramFiles\chook\completions\_chook.ps1"`.

**"Windows protected your PC":** chook is not signed with a code-signing certificate, so Microsoft Defender SmartScreen may warn about an unrecognised app when you open the installer or `chook.exe`. Check the download against `SHA256SUMS` as shown above, then click **More info** and **Run anyway**. Your browser may ask you to confirm the download for the same reason.

## Windows without installing (zip)

1. Unzip `chook-<version>-x86_64-windows.zip`, for example to `%LOCALAPPDATA%\Programs\chook`.
2. Add that folder to your user `PATH`. In PowerShell:

   ```powershell
   $dir = "$env:LOCALAPPDATA\Programs\chook"
   $path = [Environment]::GetEnvironmentVariable('Path', 'User')
   [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'User')
   ```

   Or use *Settings → System → About → Advanced system settings → Environment Variables*. Avoid `setx PATH "%PATH%;..."`: it copies the system PATH into your user PATH and cuts it off at 1024 characters.
3. Open a new terminal and run `chook --version`.

Windows 10 and 11 are supported. Use Windows Terminal (the default on Windows 11) for the best rendering. What works there and what differs from Linux: [docs/windows.md](windows.md).

## Linux: the AppImage

One file with chook and, on x86_64, the desktop app. It runs on any distribution and updates itself.

```sh
chmod +x chook-*-x86_64.AppImage
./chook-*-x86_64.AppImage
```

The first time it runs in a terminal, chook offers to add itself to your app menu (chook in a terminal, and the desktop app) and to put `chook` and `chook-gui` links into `~/.local/bin`; it asks only once. Keep the AppImage where it is afterwards (for example in `~/Applications`): updates replace that file, and the links point to it.

- `chook.AppImage` in a terminal runs chook; `chook.AppImage --gui`, the `chook-gui` link, the menu entry, or a double click in the file manager start the desktop app.
- **FUSE.** An AppImage mounts itself with FUSE, which desktop installations have. On a minimal system or in a container without it, it stops with `Cannot mount AppImage, please check your FUSE setup`; install `fuse3`, or set `APPIMAGE_EXTRACT_AND_RUN=1`, which unpacks it to `/tmp` at every start instead (a little slower). For servers, the Debian package or the archive below fit better.
- **Updates** need the AppImage's folder to be yours (it is replaced there). chook keeps the old file until the new one has started once.
- The ARM64 AppImage has chook only; the desktop app is not built for ARM64 yet.
- **Ubuntu 23.10 and later**: AppArmor gives the AppImage no user namespaces, so the model's commands can change the repositories' `.git` (the startup line says `.git is not protected`); everything else in their sandbox holds. The Debian package or the tar.gz with an AppArmor profile protect `.git` too ([docs/commands.md](commands.md#ubuntu-and-apparmor)).

## Linux without a package (tar.gz)

For scripts, servers and containers: a single static binary, without updates (chook still says when a new version is out).

```sh
tar xzf chook-*-x86_64-linux.tar.gz
cd chook-*-x86_64-linux
install -Dm755 chook ~/.local/bin/chook
install -Dm644 chook.1 ~/.local/share/man/man1/chook.1
```

Use the `aarch64-linux` archive on ARM64 machines. Make sure `~/.local/bin` is on your `PATH` (most distributions add it automatically once the directory exists).

On Ubuntu 23.10 and later, chook needs an AppArmor profile for the path you installed it to, so that the model's commands cannot change the repositories' `.git`; without it the startup line says `.git is not protected`. [docs/commands.md](commands.md#ubuntu-and-apparmor) has the one command that writes and loads it.

## With Cargo

On any platform with Rust 1.91 or newer, including macOS:

```sh
cargo install --git https://github.com/KRuskowski/chook chook
```

## Building from source

```sh
cargo build --release              # binary in target/release/chook
cargo install --path crates/chook  # or build and install it
cargo test --workspace
```

The repository is a Cargo workspace of three crates:

- `crates/chook-protocol`: the types of the engine protocol (JSON-RPC over stdio), the only crate a program that drives chook needs;
- `crates/chook-core`: the engine (providers, the chat and agent loop, file tools, permissions, sandbox, helper agents);
- `crates/chook`: the `chook` program (command line, terminal UI, `chook serve`).

[docs/architecture.md](architecture.md) shows how they fit together.

The desktop app is in `gui/`, a Cargo workspace of its own so that building chook never pulls in its graphics libraries: `cd gui && cargo build --release` (see [gui/README.md](../gui/README.md)).

`scripts/release.sh` builds all release files (Linux and Windows archives, packages and the installer, for chook and the desktop app) from a Linux machine; the comment at the top of the script lists what it needs.
