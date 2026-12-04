# Projects of several folders

chook normally works in one folder: the one you start it in (or `--root`). A *project* can be made of several folders instead, chosen freely, wherever they lie: a backend and a frontend in two repositories, a library next to the app that uses it, a folder of notes you want the model to read but never change. Each folder is a full member of the project: the model sees it under its own name, may read and (unless the folder is read-only) change it, its instruction files count, and its git repository joins the helpers' workspaces. The kernel sandbox (Landlock on Linux, an AppContainer on Windows) grants exactly these folders, nothing more.

There are two ways to get one:

- **A saved project**, defined once and opened by name: `chook -P shop`.
- **Folders added for one session**: `chook --add-dir ../web`, or `/add-dir` in the chat.

## Saved projects

```sh
chook project new shop ~/dev/api ~/dev/web        # a project of two folders
chook project add shop ~/notes --read-only        # one more, only to be read
chook project add shop ~/src/api --name api2      # a second folder called api
chook project rm shop web                         # by name or by path
chook project list                                # all projects and their folders
chook project list --json                         # the same for other programs
chook -P shop                                     # open it
chook -P shop "where is the price computed?"      # one question in it
```

A project is a small file in chook's config folder, `~/.config/chook/projects/<name>.toml` on Linux (next to the config file `$CHOOK_CONFIG` names, if set). It can also be written by hand:

```toml
folders = [
  { path = "~/dev/api", name = "api", access = "write" },
  { path = "~/dev/web" },                       # name: web, access: write
  { path = "~/notes", access = "read" },
]
model = "gpt-5"          # optional: the model of the project's sessions (-m wins)
mode = "ask"             # optional: their permission mode (a flag wins)
order = ["api", "web"]   # optional: the order helpers' work is merged in
```

- `path`: an absolute path or one starting with `~/`.
- `name`: what the model calls the folder, the first part of its paths. Letters, digits, `.`, `_` and `-`, starting with a letter or digit. Default: the folder's own name. Names are unique, also ignoring case.
- `access`: `write` (the default) or `read`. In a read-only folder the file tools refuse every change, and so does the kernel sandbox.

Projects live in your own config folder on purpose: a project widens what a session may reach, and only you may widen it. A folder's own `.chook/config.toml` can only tighten (see below), never add folders.

`chook project` commands keep comments and other settings in the file when they change the folders.

### What a folder may be

Every folder is checked when the project is saved and again whenever a session starts:

- it must exist and be a folder;
- it may be neither the whole file system nor your whole home folder;
- it may neither hold nor lie inside chook's config file, key folder or project definitions;
- folders may not overlap: none may lie inside another (a link to a folder counts as that folder). Giving one that does is no error, though; see the next section.

The folder chook is started in, the root of a session without a saved project, keeps the rules it always had (it only has to exist), so that `chook` in any folder works as before.

### Folders inside each other

A folder inside one of the session's or project's folders can be reached already, and a folder that holds some of them reaches them too. So when you add one, chook does what that means instead of refusing it. The same rules hold for `/add-dir` in the chat, `--add-dir` and `--add-dir-read-only` at the start, `chook project new` and `add`, and the desktop app's folder list:

| You add | chook |
| --- | --- |
| a folder inside a writable folder (`~/proj/docs` in a session in `~/proj`) | says "~/proj/docs is already inside ~/proj (`proj`), which chook can read and change" and changes nothing; nothing restarts |
| a folder inside a read-only folder, read-only | says that it is there already, as above |
| a folder inside a read-only folder, writable | refuses: a part of a read-only folder cannot be writable on its own. It says how to make the whole folder writable instead: `/add-dir ~/notes` (`--add-dir ~/notes` at the start, `chook project add NAME ~/notes` for a project), which works, see the next row |
| a folder that is already one of them | says so; asked writable where it is read-only, it becomes writable |
| a folder that holds some of them (`~/dev` in a project of `~/dev/api` and `~/notes`) | puts it in their place, where the first of them was, and says so for each: "~/dev/api (`api`) is inside ~/dev, which takes its place: its files are now at dev/api". A read-only folder inside it becomes writable along with it when you add it writable |
| a folder that holds some of them, read-only, while one of those is writable | refuses: read-only it would take away changing files there. It says how to add it writable instead |
| a folder that holds the folder chook was started in (without a saved project) | refuses: that folder stays the main one. It says how to start chook in the outer folder instead (`chook --root ~/dev`) |

What chook says at the start (`--add-dir`, a restart after `/add-dir`) is among the first lines of the chat.

## Folders for one session

```sh
chook --add-dir ../web --add-dir-read-only ~/notes
chook serve --stdio --add-dir /srv/shared
```

The folder chook starts in comes first, followed by the added ones, named after their folder (`web`, and `web-2` when the name is taken). With `-P`, the added folders join the project's for this session only.

In the chat:

| Command | What it does |
| --- | --- |
| `/folders` | the session's folders: name, `rw` or `ro`, path |
| `/add-dir PATH` | adds a folder (`--read-only` or `-r` before the path for a read-only one) |
| `/remove-dir NAME` | leaves a folder out; the folder chook was started in stays |

`/add-dir` and `/remove-dir` change this session only. To change a saved project, use `chook project add` or `rm` (the desktop app does that for you, see below).

### Why chook starts again, and what happens to the conversation

The kernel sandbox can only ever narrow what a running process may reach; it cannot be widened, and the locked process cannot even start a program. So a change of folders starts the session again, locked to the new set, and goes on with the same conversation:

- It is only possible while chook is idle: no answer running, no helper working. Otherwise chook says so and nothing changes. Helpers that are done keep their workspaces; after the restart they are under `/workspaces`, where they can be merged or resumed as usual.
- The conversation is saved first and opened again in the new session, with the model, effort and mode of the command line. A permission given with `s` for this session (session rules) does not carry over.
- The new folders are checked before the restart, as far as the running session can tell (on Linux all of it: a folder that is missing, or chook's own config, is refused right away), and again like at any start. If one cannot be used then, the session starts again with the folders it had and says why, as the first lines of the chat.

In the terminal, an interactive chook therefore runs under a small *launcher*: the process you started waits while the session runs in a child, and starts the child again when it asks for new folders. The launcher holds no key and is never locked; it only starts and waits. Ctrl+C goes to the session as before. `CHOOK_LAUNCHER=never` keeps everything in one process (then `/add-dir` tells you the command to start again with), `CHOOK_LAUNCHER=always` uses the launcher also without a terminal (for scripts and tests). A one-shot question (`chook "..."`) never needs it.

Programs that drive `chook serve` do the restart themselves: `folders/add` and `folders/remove` answer with the new folders and a value for the environment variable `CHOOK_RESTART`; the client starts `chook serve` again with it and shuts the old one down (see [protocol.md](protocol.md#folders)).

## How the model sees the folders

With one folder nothing changes: paths are relative to it, as always. A saved project of one folder behaves the same way.

With several folders, every path starts with a folder's name:

```
list_files               → api/  web/  notes/   [Read-only folders: notes]
read_file api/src/main.rs
search "price" in web
write_file notes/todo.md → refused: notes may only be read
```

- `.` (or no path) is the list of folders. `list_files` and `search` without a path cover all folders; each folder's own `.gitignore` applies to it.
- `..` moves between the folders by name (`api/../web/x` is `web/x`) but never above them: `api/../../x` is refused. The folders' real parent folders are not reachable through their names.
- A symbolic link from one folder into another is followed and counts as the folder it leads into: shown under that folder's name, with that folder's access (a link in `api` into a read-only `notes` cannot be used to write there). A link to anywhere else is refused, as before.
- A path whose first part is not a folder's name is refused, with the list of names. A folder called `src` is never confused with `api/src`.
- Absolute paths still work when they lead into a folder; the result is shown under the folder's name.
- The extra folders of `[sandbox] extra_read` and `extra_write` keep working and are still shown by their absolute path.
- The system prompt names the folders and their access, and the project's name.
- Attaching files works the same way: `@web/img/logo.png` in the terminal (Tab completes the folder names too; the current folder's own entries win over a folder name), and a relative `path` of an attachment over the protocol starts with the folder's name.

## Permissions

Rules name folders by their name, like `@repo` names a repository in helper rules:

```toml
[permissions]
allow = ["edit:api/**"]            # changes in api without asking (ask mode)
ask = ["write:web/**"]
deny = ["read:notes/private/**"]
```

Rules are matched against the path the model sees, so `edit:api/**` covers the folder named `api` wherever it lies, and nothing in a folder named `api2`. Absolute globs (`/srv/data/**`, `~/notes/**`) work too. A rule given with `s` at a prompt names the file under its folder's name (`edit:api/src/x.rs`); one saved with `p` goes into your user config, which applies to every project, and so names the absolute path, as before.

Each folder's own `.chook/config.toml` counts and may only tighten, as for a single folder, and its path rules apply to that folder only: in `api/.chook/config.toml`, `deny = ["write:secrets/**"]` means `write:api/secrets/**`, and a whole class (`deny = ["edit"]`) means that folder (`edit:api`). A stricter mode or `network = "provider"` from any folder applies to the session. A folder's `[workspace]` section is not used: in a project of several folders, the folders' repositories are the project's (see below). What a folder's file says that cannot apply is listed at the start ("ignored in the folders' project files ...", each entry with its folder).

`chook --permissions -P shop` (or with `--add-dir`) prints the folders and the rules that result.

## Commands

The model's [commands](commands.md) can reach every folder of the project as the file tools can: read and change the writable ones, only read (and run programs in) the read-only ones, which the kernel sandbox of the commands enforces too. A command starts in the first folder; `cwd` names another by its name (`web`, `web/client`). Each writable folder's `.git` stays read only for commands on Linux, as for a single folder.

## Instruction files

Each folder's instruction files are read for it: `CHOOK.md` and `.chook/instructions.md` at the top of every folder, the files of other tools that `[memory] instruction_files` names (`AGENTS.md`, `CLAUDE.md`, ...; see [memory.md](memory.md)), and those in the folders down to where chook was started when that lies inside a folder. In the system prompt each is named with its folder (`# Instructions from the repository (api/CHOOK.md)`), and like every repository file they count as written by whoever controls that folder, not by you. Your own `CHOOK.md` comes first, as always. `/instructions` and the desktop app's Instructions panel list them under the same names; the files of a read-only folder are shown but not edited.

## Helpers

Every folder that is the top of a git repository becomes a repository of the helpers' workspaces, named after the folder: a helper gets one clone of each (or of those the model names in `repos`), each in a folder of that name, so the helper's paths are the parent's (`api/src/...`). This holds also when only one folder is a repository. Changes are merged per repository, in the project's `order`, with one approval for all of them, exactly as for the multi-repository projects in [workspaces.md](workspaces.md). `merge:*@api` and `spawn:*@api` rules name the folders' repositories.

Folders that are no git repository are not cloned, and helpers get no access to them. A helper works on a snapshot of the last commit in its own clone and merges back through git; a folder without git has no commit to start from and no branch to merge back into, and giving a helper live access to it would let it see (and depend on) things its own copy does not have and that its merge cannot carry. If a helper needs something from such a folder, the main agent reads it and puts it into the task.

Workspaces are recorded under the first folder of the project. `/workspaces` works as before.

## Memory

The memory's project knowledge belongs to the project: a saved project keeps one project layer under its name (`project:shop`), whichever of its folders chook works in, and its helpers share it; the main agent's own notes for the project follow the same key. The layer is found by the name alone, never by a folder's path, so the first folder's own layer (from sessions there without the project) stays apart. A session with folders added ad hoc (`--add-dir`, `/add-dir`) keeps the region of the folder it was started in, as without the added folders.

## The terminal and the desktop app

- The header at the start of the chat names the project and its folders: `project: shop · folders: api (rw) · web (rw) · notes (ro)`.
- The status line shows the project (`▣ shop`), or `3 folders` for folders added ad hoc.
- The desktop app offers the saved projects on its start page next to the recent folders, and makes a new one from several folders: type a path (Tab completes it), add it to the new project, repeat, give the project a name, and create it; "Open without saving" opens the folders for this session only. In a session, the button with the folders in the header opens a list of them with their access and path, where folders are added (optionally read-only) and removed. In a saved project these changes are saved to the project. Either way the app restarts its chook and goes on with the conversation.

## Windows

The AppContainer gets a grant on each folder: read and write, or read only for a read-only folder, and takes them back when the session ends, as it does for the root. The project definitions lie in chook's data folder there; they are sealed like the config file and readable but not writable for the sandbox, so a locked session cannot widen its own next start. See [windows.md](windows.md).
