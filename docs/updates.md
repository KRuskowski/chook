# Updates

How chook finds out about new versions and installs them, what it checks before it installs anything, and what it sends. For maintainers: the one-time setup of the signing keys, and, at the end, why chook has an updater of its own instead of [Velopack](https://velopack.io).

## The daily look for a new version

Once a day, when you start a chat in the terminal, chook asks GitHub whether a newer release is out. If there is one, a line under the banner says so:

```
chook 0.2.0 is out (you have 0.1.0): https://github.com/KRuskowski/chook/releases/tag/v0.2.0
```

A second line says what happens next: the new version is downloaded already and will be installed the next time you start chook, or what to do for your kind of installation (below). The desktop app shows the same as a small notice.

**When it asks.** At most once every 24 hours, counted from the last attempt, whether GitHub answered or not (so a computer without a network connection does not try at every start). The answer is kept in `update-check.json` in chook's data folder (`~/.local/share/chook` on Linux, `%APPDATA%\chook` on Windows), so the line also appears on later starts without asking again. The look runs in the background: the chat starts at once, and chook gives up after two seconds when GitHub does not answer. A failed look is silent.

**When it does not ask:**

- `check = false` under `[updates]` in the config file:

  ```toml
  [updates]
  check = false
  ```

- the environment variable `CHOOK_NO_UPDATE_CHECK=1` (any value except empty, `0` or `false`);
- in CI (the `CI` variable is set, as in GitHub Actions, GitLab CI and most others);
- when chook does not run in a terminal: a question on the command line (`chook "question"`), piped input or output, scripts;
- in helper agents;
- in `chook serve`, unless the program that drives it asks for it (the desktop app does; see [protocol.md](protocol.md)).

**What is sent.** One HTTPS request to `api.github.com`, for `/repos/KRuskowski/chook/releases/latest`, and nothing else. It carries only what HTTP needs: the header `User-Agent: chook` (GitHub refuses requests without one), `Accept`, and after the first time the `ETag` GitHub sent with its last answer (the same for everybody; it lets GitHub answer "unchanged" without counting the request against its limit of 60 requests an hour per address). No version number, no identifier, no cookie, no key. GitHub sees your IP address, as with any visit to a web page. A proxy set in `HTTPS_PROXY` is used, as for all of chook's connections.

**In the sandbox.** A chat with the file tools is locked into the project folder, and on Linux its network may be limited to the provider's port. The look (and the download of a new version, below) is then made by chook's supervisor, the small helper process outside the lock that already writes your config and starts your editor; it takes no input for this, so it can only ever ask GitHub that one question and fetch that one release. A chat without file tools does it itself.

GitHub's `releases/latest` never names a draft or a pre-release, so you hear about releases only once they are published.

## Installing a new version

| Installed as | `chook update` | At the next start |
|---|---|---|
| AppImage (Linux) | downloads, checks and installs it | installed by itself (downloaded in the background before) |
| Windows installer, just for you (the default) | downloads, checks and installs it | installed by itself |
| Windows zip | downloads, checks and installs it | installed by itself |
| Debian package, with chook's apt repository | says to run `sudo apt update && sudo apt upgrade` | apt does it, like every package |
| Debian package, without the repository | downloads and checks it, then shows the `sudo apt install ./…` line to run | nothing (it needs administrator rights) |
| Windows installer for all users (`ALLUSERS=1`) | says: installed for all users, ask your administrator or run the new MSI as administrator | nothing: chook never asks for administrator rights |
| `tar.gz` archive, `cargo install`, a build of your own | says where to download it | nothing |

`chook update --check` only says what is out and what `chook update` would do. `chook version --check` asks the same way and shows the answer with the rest of the version details; the desktop app's **Check for updates** button (Settings › About) runs it.

**At the next start.** When the daily look finds a new version, chook downloads it in the background and checks it. The next time you start chook in a terminal (or open the desktop app), it installs it first, says so in one line, and then runs the new version with what you asked for. This happens:

- never in the middle of a session: only when chook starts, before anything else;
- never while another chook of yours runs: another terminal session, `chook serve`, the desktop app or a helper. chook then leaves the update for a later start;
- never for scripts, pipes, CI or helpers, nor for `chook --version` and `chook --help`;
- not with `apply = false` under `[updates]` (the download in the background is then skipped too; `chook update` still works), nor with `CHOOK_NO_UPDATE_CHECK=1`.

```toml
[updates]
check = true   # the daily look
apply = true   # download in the background, install at the next start
```

**What "another chook runs" means.** Every chook process (sessions, `chook serve`, the supervisor and through it the helpers, and the desktop app) holds a shared lock on `running.lock` in chook's data folder for as long as it runs. An update is installed only by a process that gets that lock exclusively, which the system grants only when no other process holds it. The system lets go of a process's lock when the process ends, however it ends, so a crash leaves nothing behind. The lock is in your own data folder: on a computer shared by several people, each person's chook sees only their own chook processes. That is enough because chook only updates installations that belong to the person using them (a per-user MSI, a zip in your folder, your AppImage); installations for all users are left to the administrator.

**How each installation is updated:**

- **AppImage.** The new AppImage is written next to the old one (as `.chook.AppImage.new`, in the same folder) and renamed over it in one step; a chook that is still running from the old file is not disturbed. The old file is kept (`.<name>.previous`) until the new one has started once; if it does not start, the old one is put back.
- **Windows installer, just for you.** chook renames its own running `chook.exe` and `chook-gui.exe` aside (Windows allows renaming a running program, not deleting it) and runs the new MSI silently into the same folder: `msiexec /i … /qn INSTALLDIR=<the folder>`. Your `PATH` entry and Start menu entries stay. If the installer fails, the old programs are renamed back. The renamed files are deleted at a later start, once nothing runs them.
- **Windows zip.** The new `chook.exe` (and `chook-gui.exe` from the desktop app's zip) are unpacked with Windows' own `tar.exe`, the old ones renamed aside and the new ones put in their place; if the new chook does not start, the old programs are put back.
- **Debian package.** Only apt installs packages (it needs administrator rights). With the apt repository set up (see the [install guide](install.md#debian-and-ubuntu)), apt updates chook with everything else; without it, `chook update` downloads and checks the package and prints the line to install it.

If installing a version fails, chook says why, goes on with the old version, and does not try that version again at every start; `chook update` tries again.

**What is checked.** Every release has a `SHA256SUMS` file signed with chook's release key: `SHA256SUMS.minisig`, a [minisign](https://jedisct1.github.io/minisign/) (Ed25519) signature. The public key is built into chook; the secret key exists only as a secret of the release workflow on GitHub. Before chook installs anything it checks, in this order:

1. the signature of `SHA256SUMS` with the built-in key;
2. that the signature is for exactly this version (its trusted comment is `chook <version>`), so the signed files of an older release cannot be passed off as a newer one;
3. that the version is newer than the running one (chook never goes back to an older version);
4. that the file it needs (by its name, which contains the architecture) is in the signed list, and its SHA-256 matches;
5. for programs (the AppImage, the programs in the zip), that they are for this computer's CPU.

A download that fails any of this is thrown away. The downloaded files are kept in `updates/<version>/` in chook's data folder until they are installed, and checked again from scratch right before that, so a file changed there in the meantime is refused too.

A chook built without the release key (a build of your own) cannot check updates, and `chook update` says so instead of installing anything.

**What the download sends.** The files come from `github.com/KRuskowski/chook/releases/download/…` (GitHub redirects to its file servers), with `User-Agent: chook` and nothing else about you, like the daily look.

**Mirrors and tests.** `CHOOK_UPDATE_FEED=<url>` makes chook ask `<url>/latest.json` (GitHub's format) and download from `<url>/v<version>/` instead of GitHub, for a company mirror or a test server. The files must be signed with chook's release key all the same.

### How it is tested

- `crates/chook-core/src/updates/` (unit tests): signatures (a signature made by the minisign program itself, tampered, unsigned, foreign key, another version's signature), file names and checksums, the CPU of program files, the download and the check of kept downloads, the AppImage replacement and its rollback, the lock, which installation chook is.
- `crates/chook/tests/update.rs`: `chook update` end to end as an AppImage would run it, against a local server with a throwaway key that only debug builds accept (`CHOOK_UPDATE_TEST_KEY`): installs a signed release; refuses a tampered, a foreign, an unsigned and a wrong-CPU one; never goes back to an older version; waits while another chook runs; throws away a download changed in the data folder; leaves a download alone with `apply = false`.
- `scripts/test-appimage.sh` (release workflow): the AppImages in containers of several distributions; `scripts/test-apt-repo.sh`: the apt repository with a throwaway key, installing from it and refusing a changed package list and a foreign key.
- By hand, before the first release with the updater: a real AppImage started twice on a terminal (download, then the update at the start, running the new file in the same terminal); on Windows 11, the per-user MSI updated while another session ran (left alone, then installed at the next start on a terminal, `PATH` and Start menu kept, old files deleted later), and the zip, including the rollback of a release whose `chook.exe` does not run.
- Not tested: an installation for all users on Windows (it is only told about new versions, which a unit test covers), and the release and publish workflows themselves, which run only on GitHub.

## Setting up the keys (for the maintainer)

The release signing key exists: its public half is `packaging/chook-release.pub`, its secret half is only in the GitHub secrets. The apt repository key and the winget token are not set up yet (see the end of this section for what happens without them). The tests make throwaway keys at test time. A tag build without the release key fails; it never publishes unsigned files.

### 1. The release signing key (minisign)

1. On a trusted computer with [minisign](https://jedisct1.github.io/minisign/) installed, create the key pair with a strong password:

   ```sh
   minisign -G -p chook-release.pub -s chook-release.key
   ```

2. Put the public key into the repository, where the build picks it up and compiles it into chook (`crates/chook-core/build.rs`), and commit it:

   ```sh
   cp chook-release.pub packaging/chook-release.pub
   git add packaging/chook-release.pub && git commit -m "The release signing key"
   ```

   Anyone can check a download with it by hand: `minisign -Vm SHA256SUMS -p packaging/chook-release.pub`.

3. Store the secret key and its password as GitHub Actions secrets (the commands read them from the file and from the terminal, so they appear in no shell history):

   ```sh
   gh secret set CHOOK_SIGNING_KEY --repo KRuskowski/chook < chook-release.key
   gh secret set CHOOK_SIGNING_PASSWORD --repo KRuskowski/chook
   ```

   The release workflow passes the password to minisign on its standard input. Should that ever not work, create the key with `minisign -G -W` (without a password), leave `CHOOK_SIGNING_PASSWORD` unset, and let the GitHub secret protect the key.

4. Keep a backup of `chook-release.key` and its password offline (a password manager, an encrypted USB stick), then delete the file from the computer. A lost key means a new key, and chooks built with the old public key can then no longer update by themselves: their users install the next version by hand once.

### 2. The apt repository key (OpenPGP)

1. Create a signing key with GnuPG (here valid for 5 years; extend it with `gpg --quick-set-expire` before it runs out), in a throwaway GnuPG home:

   ```sh
   export GNUPGHOME="$(mktemp -d)"
   gpg --quick-gen-key "chook apt repository <REPLACE-WITH-AN-ADDRESS>" ed25519 sign 5y
   gpg --armor --export-secret-keys > chook-apt.key
   gpg --armor --export > chook-apt.pub
   ```

2. Store it as secrets:

   ```sh
   gh secret set CHOOK_APT_KEY --repo KRuskowski/chook < chook-apt.key
   gh secret set CHOOK_APT_KEY_PASSWORD --repo KRuskowski/chook
   ```

3. Back up `chook-apt.key` offline like the release key, then delete it and the temporary GnuPG home. The public key is published with the repository (`chook.gpg`), users download it once.

4. Switch GitHub Pages on for the repository with GitHub Actions as the source (Settings → Pages → Build and deployment → Source: GitHub Actions). The apt repository is then at `https://kruskowski.github.io/chook/apt`, updated by `.github/workflows/publish.yml` each time a release is published.

### 3. winget (optional)

The publish workflow writes the winget manifests for every release and keeps them as the `winget` artefact of the run. To submit them to `microsoft/winget-pkgs` automatically, create a classic personal access token with the `public_repo` scope (fine-grained tokens cannot open pull requests in other people's repositories), on the account that should open the pull requests, and store it:

```sh
gh secret set WINGET_TOKEN --repo KRuskowski/chook
```

Without the token the submission is skipped with a notice on the run, and the manifests are only kept as the artefact. The first submission of a new package is reviewed by the winget maintainers by hand; the token is used for later versions as well.

### Secrets at a glance

| Secret | What | Used by |
|---|---|---|
| `CHOOK_SIGNING_KEY` | minisign secret key (the file's contents) | release.yml, signs `SHA256SUMS` |
| `CHOOK_SIGNING_PASSWORD` | its password (unset for a key without one) | release.yml |
| `CHOOK_APT_KEY` | OpenPGP secret key, ASCII-armoured | publish.yml, signs the apt repository |
| `CHOOK_APT_KEY_PASSWORD` | its passphrase (unset for a key without one) | publish.yml |
| `WINGET_TOKEN` | classic token with `public_repo` (optional) | publish.yml, submits to winget-pkgs |

And one file in the repository: `packaging/chook-release.pub`.

Only the release key is required: a tag build without `CHOOK_SIGNING_KEY` fails, so nothing is ever published unsigned. The apt repository and winget can be set up later: until `CHOOK_APT_KEY` is set, publish.yml skips the apt repository (and GitHub Pages) with a notice, and until `WINGET_TOKEN` is set it skips the winget submission the same way.

## Why not Velopack (the evaluation, November 2026)

Before building the updater, [Velopack](https://velopack.io) (an installer and update framework with a Rust crate) was evaluated with a real prototype (branch `chook-updates-velopack-proto`, not merged). The result led to chook's own updater above.

### Velopack in brief

Velopack is an installer and update framework (MIT licence, successor of Squirrel). The `vpk` tool (a .NET program) packs a folder into a release: on Windows a `Setup.exe` installer, a portable zip and a "full" package (`.nupkg`, a zip) plus "delta" packages that contain only the changes from the previous version; on Linux an AppImage. A feed file (`releases.<channel>.json`) lists the packages with their size and SHA256. The app links the `velopack` Rust crate, calls `VelopackApp::build().run()` at the very start of `main` (it handles the install and uninstall hooks), and uses `UpdateManager` to check a feed (a folder, an HTTP server, or GitHub Releases), download, and hand over to a separate updater program (`Update.exe`, `UpdateNix`) that swaps the files and can restart the app.

### The prototype

Branch `chook-updates-velopack-proto` (not for merging): chook with the `velopack` crate 1.2.161, `vp.rs` with the hooks, `chook __vp check <feed>` (check and download) and apply-at-start; packages built with `vpk` 1.2.161 installed as a local .NET tool, everything on a Linux machine.

| Test | Result |
|---|---|
| `velopack` crate with Rust 1.91 | builds (it declares Rust 1.75); x86_64 and aarch64 musl and x86_64-pc-windows-gnu with cargo-zigbuild, no changes needed |
| Size of chook | x86_64 Linux (static) 18.31 → 19.75 MB (+1.44 MB, +7.9 %); aarch64 Linux 15.41 → 16.59 MB (+1.19 MB); Windows 15.53 → 17.03 MB (+1.50 MB) |
| New crates in Cargo.lock | 29 (ureq, ureq-proto, webpki-roots, zip, zopfli, xml, sha1, sha2, uuid, windows 0.62, …) |
| `vpk pack` for Linux (AppImage) on Linux | works, about 2 s |
| `vpk [win] pack` for Windows on Linux | works: `Setup.exe` (25.9 MB with chook and the desktop app), portable zip, full and delta packages |
| `vpk` MSI | only on Windows (it runs WiX, a Windows program); not available on the Linux release machine |
| Linux: AppImage 0.0.1, local HTTP feed with 0.0.2, `chook __vp check`, then start chook | the update was put in place at the start, in the same terminal, and the new version ran with the same arguments |
| Linux: Landlock and helpers inside the AppImage | `Landlock fully enforced (ABI 7)`, network limited as usual, helpers available |
| Linux: AppImage start time | +58 ms per start (FUSE mount), 175 ms without FUSE (`APPIMAGE_EXTRACT_AND_RUN=1`); the bare binary starts in under 1 ms |
| Linux: AppImage without FUSE (stock Debian container) | does not start (`Cannot mount AppImage, please check your FUSE setup`); runs with `APPIMAGE_EXTRACT_AND_RUN=1` |
| Linux: aarch64 AppImage | builds (Velopack ships the arm64 AppImage runtime); runs (tested under qemu, extract mode) |
| Windows 11: `Setup.exe --silent --installto <test folder>` | installed per user in 2.4 s, uninstall entry in Settings → Apps, one Start menu entry; our install hook added the folder to the user `PATH` and a second Start menu entry for the desktop app |
| Windows: check against a folder feed, delta download | 0.0.1 → 0.0.2 with the 20 KB delta package |
| Windows: apply while another chook session runs | **Update.exe killed the other session** (its engine and supervisor), see below |
| Windows: Velopack's own restart after the update | the new chook started in another, invisible console, in the install folder instead of the user's folder; the terminal that started it got nothing |
| Windows: uninstall | removed the files, the uninstall entry and both Start menu entries; our uninstall hook removed the `PATH` entry; registry and `PATH` checked identical to before |

### What Velopack does well

- Installing on Windows without administrator rights, with an uninstall entry, in seconds.
- Delta packages: for an unchanged program a delta is 15–20 KB. For a real code change it saved little: from main to the prototype (a change of +1.4 MB of code), the Linux delta was 8.7 MB against 13.5 MB for the full package, because the AppImage is compressed as a whole. chook's whole download is about 9 MB, so deltas would rarely matter.
- GitHub Releases as the feed, with `vpk upload github` in the release workflow.
- Windows packages can be built on Linux.
- The Linux update itself is simple and safe: the new AppImage replaces the old file by a rename, which does not disturb a chook that is running from it.

### Where Velopack does not fit chook

1. **It kills running sessions on Windows.** Before swapping the program folder, `Update.exe` stops every process that runs from it ("we try _REALLY HARD_ to stop the package", in its source). On the Windows 11 test machine it killed a running chook session and its supervisor (`[WARN] Killing process: …\current\chook.exe`). That would hit other terminal sessions, helpers, the desktop app's engines and their AppContainer clean-up. "Never while helpers run" cannot be had without a launcher of our own that keeps the folder free of running programs.
2. **It is made for window programs, not for a terminal program.** The update is applied after the app exits, and Velopack's restart starts the new version from `Update.exe`, a window program: the new chook gets a new console, in the install folder (chook would open the install folder as its project), and the terminal the user typed in gets nothing back. Its launcher (`chook.exe` "stub") starts the app through `Update.exe` and returns at once, so it cannot be on the `PATH` either. On Linux this can be worked around (the prototype does: wait for `UpdateNix`, then run the new AppImage in the same terminal), on Windows only with a console launcher of our own.
3. **It does not check signatures.** Velopack checks the SHA1/SHA256 that the feed lists, and the feed comes from the same place as the packages. On Windows it can Authenticode-sign files when packing, but `Update.exe` does not check a signature before applying. A signature check of our own would have to come before Velopack's download and again before every apply, because:
4. **It trusts whatever is in its packages folder.** At startup it applies the newest `*-full.nupkg` it finds there, without checking it against anything. On Linux that folder is `/var/tmp/velopack/<app>/packages`, the same for every user and every architecture. In the prototype the arm64 AppImage, started after the x86_64 one had downloaded an update, applied the x86_64 package and replaced itself with an x86_64 program. On a computer with several users the folder belongs to whoever created it first, and the others cannot update. Its log goes to `/tmp/velopack_<app>.log`, with the same problem. All of this can be changed with options, but it shows the defaults were not made for this.
5. **It covers neither the `.deb` nor our MSI.** The `.deb` needs apt either way. Velopack's MSI option builds an MSI that wraps its own installer, only on a Windows machine, and an installation made with it is not an upgrade of the chook MSI that exists today (its fixed `UpgradeCode`): a user who switches would have two chooks, two `PATH` entries and two Start menu entries until removing one by hand. Our MSI also does things Velopack's installer does not: the per-machine install (`ALLUSERS=1`) for deployment tools, the `PATH` entry, the terminal Start menu entry that opens in the user's profile folder, the second entry for the desktop app. With Velopack we would write all of that as install hooks (the prototype did it with PowerShell).
6. **Weight.** A second HTTP client and TLS setup (ureq with its own bundled root certificates instead of the system's, which matters behind company proxies that inspect TLS), 29 more crates, +1.4 MB, and a .NET tool in the release workflow.
7. **Privacy.** With an HTTP feed it sends the installed version and a random identifier that stays the same for the installation (`stagingId`, for staged roll-outs). With GitHub as the feed it does not, but then every check is a call to GitHub's API that lists the last 10 releases.

### The AppImage, with or without Velopack

The question was whether an AppImage works for chook as a terminal program.

- **FUSE.** An AppImage mounts itself with FUSE. Desktop installations have it (`fuse3` and `/dev/fuse`), minimal servers and containers often do not: there it fails to start until `fuse3` is installed or `APPIMAGE_EXTRACT_AND_RUN=1` is set (which unpacks it to `/tmp` at every start, 175 ms). For servers and containers, the `.deb` or the static archive is the better choice.
- **Start time.** 58 ms more per start. Noticeable for `chook "question"` in a loop, not for a chat.
- **The sandbox.** Works unchanged: Landlock fully enforced, the supervisor and helpers start from the mounted program (they run while the first chook keeps the mount alive, and the first chook always outlives them).
- **The command name.** An AppImage is one file; installing it means saving it as `~/.local/bin/chook` and making it executable. The update replaces that file. There is no menu entry and no man page or shell completion unless chook adds them itself (for example `chook --install-desktop-entry`), or the user has a tool like AppImageLauncher or Gear Lever.
- **aarch64.** Works the same; it needs its own channel (`linux-arm64`), otherwise the two architectures overwrite each other's feed on GitHub.
- **The desktop app.** chook-gui is not static: it needs glibc 2.31 or newer and loads the system's Wayland, X11, Vulkan or OpenGL libraries at run time. Inside an AppImage that stays the same (the AppImage brings files, it does not replace the system's libraries), so one AppImage can carry both programs: chook (runs anywhere) and chook-gui (runs where the tarball runs today, x86_64 only). It has a single entry point, so it would start chook-gui when called as `chook-gui` (a link to the same file) or with an option, and the app's menu entry would have to be written by chook. Two separate AppImages are simpler but update separately.

None of this needs Velopack: an AppImage is a small static runtime (from the AppImage project, MIT) followed by a squashfs image, which `mksquashfs` builds in a second. Replacing it with a newer one is a rename.

### The MSI while chook runs

Tried on the same Windows 11 machine with today's MSI (per user, in a test folder):

| Test | Result |
|---|---|
| Silent upgrade 0.0.1 → 0.0.2 while a chook session runs from the install folder | fails after about 60 s (`msiexec` exit 1601; the log says `chook.exe is being held in use`); 0.0.1 stays installed and the session keeps running. The same with the Restart Manager switched off |
| The running `chook.exe` renamed to `chook.exe.old` first, then the same silent upgrade | succeeds in 2 s, the session keeps running untouched, `chook --version` runs the new file, `PATH` and both Start menu entries stay; `chook.exe.old` could be deleted once the session ended |
| Uninstall afterwards | removes everything, including the `PATH` entry, the Start menu entries and `HKCU\Software\chook` |
| zip: delete a running `chook.exe` / rename it | delete refused, rename works; the new file then runs next to the old one |

So the per-user MSI can be updated without stopping anything, as long as chook first moves its own program files aside, which Windows allows for running programs.

### Comparison

| | Velopack | Our own updater |
|---|---|---|
| Linux AppImage | works; packages folder and log shared in `/var/tmp`, `/tmp` | rename, as Velopack does |
| Linux `.deb` | not covered | apt repository (needs its own key) or `sudo apt install ./…` |
| Windows | its own installer, alongside our MSI; kills running sessions when applying; restart opens a new console | the existing MSI, silently, after moving the running files aside (tested: running sessions keep going); zip by rename; winget |
| Per machine | its MSI, built only on Windows | the existing MSI (`ALLUSERS=1`) through the deployment tool or winget |
| Signature check | none (hashes from the feed only); ours would wrap it | built in, before anything is kept |
| Delta downloads | yes, saving little for chook (8.7 of 13.5 MB) | no (about 9 MB per update) |
| Release workflow | `vpk` (.NET 8) in addition, AppImage and Setup.exe from it | sign `SHA256SUMS` in a step; AppImage with `mksquashfs` and the AppImage runtime |
| Binary size | +1.4 MB, 29 crates | a few KB, one crate |
| Risk | behaviour inside a large framework made for window programs (kills, restarts, shared folders) that we would have to work around | our own code for file replacement, the part where care is needed |

### The decision

Do not build on Velopack. Write the small updater of our own, keep the MSI, add the AppImage built without Velopack, and an apt repository for the `.deb`; one AppImage with both programs; winget manifests per release; per-machine installs are left to the administrator; minisign over `SHA256SUMS`.

Velopack would give us an installer we already have (the MSI does more) and delta downloads that hardly save anything for a 9 MB program, and in return it would kill running chook sessions on Windows, restart chook into the wrong console and folder, apply unsigned packages it finds in a shared folder, and still need our own signature check, launcher and hooks around it. Its strengths serve window programs with large installs; chook is a terminal program with a single file per platform.

The signature check is needed in both cases and is the most important part; the rest is a few hundred lines of careful file handling, which we can test on every system we release for.
