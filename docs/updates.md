# Updates

How chook finds out about new versions, and the plan for installing them. The first part describes what chook does today. The second part is the evaluation behind the plan: whether to build updates on [Velopack](https://velopack.io) or to write a small updater of our own. It ends with a recommendation and the decisions that are still open.

## The daily look for a new version

Once a day, when you start a chat in the terminal, chook asks GitHub whether a newer release is out. If there is one, a line under the banner says so:

```
chook 0.2.0 is out (you have 0.1.0): https://github.com/KRuskowski/chook/releases/tag/v0.2.0
```

The desktop app shows the same as a small notice. chook does not install anything by itself yet; see the second part of this page for what is planned.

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

**In the sandbox.** A chat with the file tools is locked into the project folder, and on Linux its network may be limited to the provider's port. The look is then made by chook's supervisor, the small helper process outside the lock that already writes your config and starts your editor; it takes no input for this, so it can only ever ask GitHub that one question. A chat without file tools asks itself.

GitHub's `releases/latest` never names a draft or a pre-release, so you hear about releases only once they are published.

## Updating: the evaluation

What is decided:

- chook says when there is a new version (done, above), `chook update` installs it on demand, and by default a downloaded update is put in place the next time chook starts. Never in the middle of a session, never while helpers run. A setting turns the automatic part off.
- Every update is checked cryptographically before it is used: a signature made with a key that only GitHub Actions holds, checked against a public key built into chook. HTTPS and `SHA256SUMS` from the same place are not enough: whoever can change the release (a stolen GitHub token, a compromised workflow) could change both.
- On Linux there are exactly two ways to install chook: an AppImage (Velopack's way, updating itself) or the `.deb` (updated through apt). The plain archive (`tar.gz`) may stay as a download for scripts and servers, but needs no updater.
- Velopack was to be evaluated seriously first.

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

### Our own updater

The alternative is a small `chook update` of our own, built on the daily look that exists now:

1. **Find.** The release from `releases/latest` (done), and the file for this installation in its assets.
2. **Download** that file and `SHA256SUMS` and `SHA256SUMS.minisig`.
3. **Check** the signature of `SHA256SUMS` with the public key built into chook (minisign, Ed25519), then the file's SHA256 against the signed list. Nothing that fails is kept.
4. **Put in place**, the next time chook starts (or right away with `chook update`), only when no other chook from that installation runs:

| Installation | How it updates | Admin rights | Notes |
|---|---|---|---|
| AppImage | the new AppImage replaces the old file by a rename | no | as Velopack does, without its packages folder |
| `.deb` | an apt repository on GitHub Pages, signed with its own key: `sudo apt upgrade` updates chook like everything else | yes, through apt | apt checks the repository signature itself; until that exists, `chook update` downloads and checks the `.deb` and tells the user to run `sudo apt install ./chook_….deb` |
| MSI, per user | renames the running `chook.exe` (and `chook-gui.exe`) aside, then runs the new MSI silently: `msiexec /i chook-….msi /qn` | no | the existing MSI upgrades in place (same `UpgradeCode`), keeps `PATH` and Start menu; the old file is deleted at a later start |
| MSI, per machine | says so and leaves it to the administrator, or to winget / the deployment tool | yes | |
| zip | the running `chook.exe` is renamed aside (Windows allows that), the new one takes its place | no | |
| winget | `winget upgrade chook` | per scope | one manifest per release in winget-pkgs, submitted by the release workflow |
| static tar.gz | no updater: for scripts and servers | | the notice still says that a new version is out |

Tried on the same Windows 11 machine with today's MSI (per user, in a test folder):

| Test | Result |
|---|---|
| Silent upgrade 0.0.1 → 0.0.2 while a chook session runs from the install folder | fails after about 60 s (`msiexec` exit 1601; the log says `chook.exe is being held in use`); 0.0.1 stays installed and the session keeps running. The same with the Restart Manager switched off |
| The running `chook.exe` renamed to `chook.exe.old` first, then the same silent upgrade | succeeds in 2 s, the session keeps running untouched, `chook --version` runs the new file, `PATH` and both Start menu entries stay; `chook.exe.old` could be deleted once the session ended |
| Uninstall afterwards | removes everything, including the `PATH` entry, the Start menu entries and `HKCU\Software\chook` |
| zip: delete a running `chook.exe` / rename it | delete refused, rename works; the new file then runs next to the old one |

So the per-user MSI can be updated without stopping anything, as long as chook first moves its own program files aside, which Windows allows for running programs.

Size and dependencies: the check exists already (reqwest, which chook has); signature checking with `minisign-verify` (MIT, no dependencies, its own Ed25519) adds a few kilobytes; the rest is file handling. Estimated 600–900 lines with tests, against a Velopack integration that would need about as many lines of hooks, launchers and a signature check around it.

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

### Recommendation

**Do not build on Velopack. Write the small updater of our own, keep the MSI, add the AppImage built without Velopack, and an apt repository for the `.deb`.**

Velopack would give us an installer we already have (the MSI does more) and delta downloads that hardly save anything for a 9 MB program, and in return it would kill running chook sessions on Windows, restart chook into the wrong console and folder, apply unsigned packages it finds in a shared folder, and still need our own signature check, launcher and hooks around it. Its strengths serve window programs with large installs; chook is a terminal program with a single file per platform.

The signature check is needed in both cases and is the most important part; the rest is a few hundred lines of careful file handling, which we can test on every system we release for.

## Open decisions

1. **Velopack or our own updater.** Recommendation above: our own.
2. **The AppImage: one with both programs, or two?** One AppImage for chook and chook-gui (x86_64; chook-gui needs glibc 2.31 and the system's graphics libraries), or separate ones. And: should chook write the app menu entry for the AppImage on first start?
3. **The apt repository.** On GitHub Pages of the chook repository (or a separate one), signed with its own GPG key, also held in GitHub Actions. Until it exists, `chook update` for `.deb` users downloads the package, checks it, and prints the `sudo apt install` line.
4. **winget.** Submit chook to winget-pkgs (a manifest per release, by the release workflow with a token that may open pull requests there).
5. **Per-machine installs.** `chook update` leaves them alone and says so (the administrator or the deployment tool updates them), or it starts an elevated MSI install after asking.
6. **The default for applying at the next start** (decided: on by default, with a setting `[updates] apply = false` to turn it off) and what counts as "no other chook runs" on a shared computer (only the user's own sessions).
7. **Signature format.** minisign (Ed25519, one small file per signature, `minisign-verify` crate) is proposed; the alternative is a bare Ed25519 signature or Sigstore (needs online verification, much heavier).

## Setting up the signing key (for the operator)

Nothing of this has been done; no key exists yet. The prototype and the tests use throwaway keys made on the spot.

1. On a trusted computer, with [minisign](https://jedisct1.github.io/minisign/) installed, create the key pair with a strong password:

   ```sh
   minisign -G -p chook-release.pub -s chook-release.key
   ```

2. Store the secret key and its password in the repository's GitHub Actions secrets (the commands read them from the file and the terminal, so they appear in no shell history):

   ```sh
   gh secret set CHOOK_SIGNING_KEY --repo KRuskowski/chook < chook-release.key
   gh secret set CHOOK_SIGNING_PASSWORD --repo KRuskowski/chook
   ```

   Better still, put them into a GitHub environment (for example `release`) that only the release workflow may use, with the maintainer as required reviewer: `gh secret set … --env release`.

3. Keep a backup of `chook-release.key` and the password offline (a password manager or an encrypted USB stick), then delete the file from the computer. A lost key means a new key, and only a chook built with the new public key can update.
4. Send the contents of `chook-release.pub` (two lines: a comment and the key) to whoever implements `chook update`: the second line is compiled into chook, and the file is published in the repository as `packaging/chook-release.pub` and in the README, so users can check downloads by hand:

   ```sh
   minisign -Vm SHA256SUMS -p chook-release.pub
   ```

5. The release workflow then signs `SHA256SUMS` in the `release` job, after `sha256sum --check`:

   ```sh
   minisign -S -s key-file -m dist/SHA256SUMS -t "chook ${VERSION}"
   ```

   with the key written from the secret to a temporary file (deleted afterwards) and the password from `CHOOK_SIGNING_PASSWORD` piped to minisign's standard input, and uploads `SHA256SUMS.minisig` with the other files. Try this once with a throwaway key in a test repository before the first real release. If the password cannot be passed that way, create the key with `minisign -G -W` (no password) instead and let the GitHub secret protect it; the offline backup should then be encrypted. The trusted comment carries the version, and chook will refuse a signature whose version does not match the release it downloads, so a signature of an older release cannot be passed off as a newer one.
