# Workspaces

Every [helper agent](subagents.md) works in a *workspace*: a folder of its own with a git clone of your project, on a branch of its own. chook keeps a record of every workspace, also after the session that made it has ended, and `/workspaces` in the chat is the place to look after them: see what each one holds, merge it, give its helper another task, open a shell in it, or clean up.

A project can also consist of several git repositories, for example an `api` and a `web` repository that change together. A helper then gets a clone of each, all on the same branch, and its changes are reviewed together and merged into each repository in turn.

## The workspace manager: `/workspaces`

`/workspaces` opens a list in the chat's footer, like `/model`, `/permissions` and `/memory`:

```
╭─ Workspaces · 4 · 2.9 MB · web, api ─────────────────────────────────────────────────────────╮
│ > type to filter workspaces                                                                  │
│ ❯ ● price   done          web, api  shop-price   ↑2 ↓0  +12 -3 (4 files)  1.2 MB  20m        │
│   ● login   running       web       shop-login   ↑0 ↓0  –                 640 KB  2m         │
│   ● docs    merged        web, api  shop-docs    ↑1 ↓3  +40 -2 (2 files)  1.1 MB  2d         │
│   ● cache   done · stale  api       shop-cache   ↑1 ↓9  +8 -1 (1 file)    –       19d        │
│     prune        delete 1 merged                                                             │
│     prune stale  delete 1 stale (unmerged work, unchanged for 14 days or more)               │
│     prune all    delete all 3 (unmerged work of 2 kept as a copy for 14 days)                │
╰─ Enter: look at it, act on it · Esc closes ──────────────────────────────────────────────────╯
```

Each row shows, after a dot in the colour of its state:

| Column | What it is |
|---|---|
| name | the helper's short name, else the workspace name |
| state | `queued`, `running`, `done`, `failed`, `timeout`, `stopped` (interrupted), `merged` or `dropped`; `· stale` after a finished one whose work was never merged and that did not change for `stale_days` (see [subagents.md](subagents.md#cleaning-up)) |
| repositories | the repositories it has a clone of |
| branch | the branch of its clones (the workspace name) |
| ↑ ↓ | commits the workspace has made since it started, and commits your repositories got since then |
| changes | lines added and removed, and how many files |
| size | what its folder takes on disk (the clones share most of git's data with your repositories through hard links; those count fully here). Sizes are measured in the background and kept, so the list never waits for a large workspace; `…` means it is still being measured |
| age | when it last changed |

Type to filter (the filter also looks at the task). Enter on a workspace prints it in full (its task, per repository the commit it started from, the branch a merge goes into, the commits ahead and behind, and every changed file with its lines) and offers what can be done with it:

| Action | What it does |
|---|---|
| watch | a running helper of this session: its view, where you watch it work and talk to it (as Alt+1) |
| merge | review all of its changes (every repository, one question) and merge them, as `/merge` |
| resume | give a finished helper another task: it continues its own conversation in the same workspace, and is a helper of this session from then on |
| rename | a new short name |
| open | your shell in the workspace's folder, right in this terminal; `exit` brings you back (see below) |
| path | print the folder |
| drop | delete the folder and the memory notes the helper kept there, after asking, as `/drop` |

The title says what all workspaces take together. The row `prune` appears when there are merged, unchanged or dropped workspaces: after one question it deletes the folders (and memory notes) of all workspaces that hold nothing unmerged (merged ones, finished ones without changes, and those whose changes chook finds in the project already) and forgets the dropped ones. The row `prune stale` appears when there are stale workspaces: it lists them and, after one question, deletes them with their unmerged work. The row `prune all` appears when some workspace keeps unmerged work: it lists every workspace whose helper is not at work and, after one question, deletes them all, keeping a copy of the unmerged work for 14 days (see [subagents.md](subagents.md#cleaning-up)). `/prune`, `/prune stale` and `/prune all` in the chat do the same. Most of the time there is little left to prune: chook deletes workspaces that hold nothing unmerged by itself.

Esc goes back, and closes the list at the top. Without the input box (`chook < script`), `/workspaces` prints the rows.

`open` starts your own shell (`$SHELL`, else `/bin/sh`; `%COMSPEC%` on Windows) in the terminal chook runs in, never a new window. Because chook itself is locked in with Landlock, the supervisor starts it, so it has to be allowed in your config:

```toml
[sandbox]
exec = ["editor", "shell"]
```

Without `"shell"` the action is not offered; `path` always is. `exec` rules decide as for the editor: `ask = ["exec:shell"]` asks each time, `deny = ["exec:shell"]` switches it off.

## Workspaces outlive the session

Each workspace has a record in `<workspaces_dir>/.registry/<name>.json`, which the supervisor writes: its name and short name, the conversation that started it, its repositories with the commit each started from, its branch, its state, when it was created and last changed, its task (and the last task it was resumed with), its model and its helper's final answer. A copy is kept as `workspace.json` in the workspace's folder for other tools; chook itself trusts only the record, which no helper can reach.

So a later chook session in the same project lists the workspaces of earlier sessions in `/workspaces` (and `/agents`, `chook --workspaces`), and can merge, resume, rename and drop them. A helper that was still running when its session ended is marked *interrupted* (`stopped`); whatever it changed until then is committed in its workspace.

Dropping a workspace deletes its folder but keeps its record, as `dropped`, until you prune; its name is not given to a new workspace before that. A merged workspace is dropped right after the merge, unless `[helpers] keep_merged = true`; one that holds nothing unmerged (its helper changed nothing, or its changes reached the project another way) is dropped at the end of the answer, or at the next start for one of an earlier session. A workspace with unmerged work outlives the session until it is merged or dropped, and the next start names it ([subagents.md](subagents.md#cleaning-up)).

Workspaces made by an older chook have only `workspace.json`. The first session after the update takes them in (they are marked "from an older chook"): every field is checked (names, commit ids, the project), and where its repositories are comes from your project, never from the file. A workspace folder without a usable `workspace.json` is taken in when it holds clones of your repositories; its changes are then counted from where its clones started.

Records are written so that a crash of chook never leaves half a record. Only the user's own decisions (merged, also in part, and dropped) are also flushed to the disk before chook goes on; the rest (created, queued, running, finished, a new name) is chook's bookkeeping and is not, because each flush can take a second on a busy disk and a new helper's record changes four times while it starts. After a power loss such a record may be an older one or empty. An empty or unreadable record counts as missing, and the next session takes the folder in again as above, from its `workspace.json` or its clones; the helper's work itself is in its clone and its conversation, which are flushed.

## Projects with several repositories

There are three ways to make a project of several repositories. The third, a saved project of several folders (`chook -P NAME`, or folders added with `--add-dir`), is described in [projects.md](projects.md#helpers): every folder that is a git repository becomes a repository of the workspaces, named after the folder and merged in the project's `order`; folders without git are left out. The other two:

**A folder that holds them.** Start chook in a folder that is not a git repository itself but contains some:

```
~/src/shop/          start chook here
  api/               a git repository
  web/               a git repository
  notes/             not a repository: left out
```

Every folder directly in it that is a git repository is part of the project.

**A repository with its siblings.** In a repository, name the others in its `.chook/config.toml`:

```toml
[workspace]
# Folders in the project ("libs/core") or next to it ("../web").
repos = ["../web"]
# Merge these first, in this order (dependencies first); the rest follow.
order = ["api"]
```

The repository itself is always part of the project. `repos` takes `.` (the project), folders below it, and folders directly next to it (`../web`); each must be the top of a git repository. In a folder of repositories, `repos` replaces the automatic list. `order` names repositories by their folder name (lower case, as in a workspace); the others follow in the order above (the project first, then `repos` as listed, or by name).

Mind that a sibling named in a project's config file is copied into the helpers' workspaces, where the model can read it. chook names the repositories in its start line (`helpers: orchestrator, up to 3 at once · repositories api, web · …`); check them when you start chook in a repository you do not know.

### What a helper gets

```
<workspaces_dir>/shop-price/
  CHOOK.md           which repositories are where, and the merge order
  api/               a clone of api, on the branch shop-price
  web/               a clone of web, on the branch shop-price
  .chook/            the helper's own chook data
```

A helper of such a project is locked into its workspace folder (Landlock on Linux; path checks everywhere), and it sees its repositories as folders: `api/src/lib.rs`, `web/index.html`. It reads `CHOOK.md` like an instruction file of the project; it is told there that the repositories may have their own instructions. Your repositories themselves stay out of its reach: the supervisor makes the clones before the helper starts.

The model can give a helper only some of the repositories: `spawn_agent` then takes `repos`, a list of their names (by default all of them). A helper with only `web` gets only a clone of `web`.

**Repositories only to be read are not copied.** A repository in a read-only folder of the project (`--add-dir-read-only`, `access = "read"` in a saved project), and one the model names in `spawn_agent`'s `read_only` (a reference the task only looks at), gets no clone in the workspace. The helper reads your repository itself instead, under the same name (`sdk/include/api.h`), read-only: its file tools, its commands and the kernel sandbox (Landlock, the AppContainer) refuse every change there. Nothing of it is copied, so a large reference repository costs no disk space and no time per helper. Such a helper is locked into its clones and these folders, not into the workspace folder, so the text of `CHOOK.md` comes in front of its task instead. `/workspaces` and `workspaces/get` mark the repository as shared; it has no changes and is never merged. A helper still gets at least one repository it may change.

### Merging

`request_merge`, `/merge` and `merge` in `/workspaces` show the changes of all repositories in one diff, grouped by repository, and ask once:

```
 ● merge helper shop-price
   ⎿ Merge helper shop-price into web (main), api (main) (2 files, +2 -2)
     # repository web (1 file, +1 -1)
     diff --git a/web/index.html b/web/index.html
     ...
     # repository api (1 file, +1 -1)
     diff --git a/api/lib.rs b/api/lib.rs
     ...
   merge? [y/s/p/n/d/q]
```

On a yes, each repository with changes gets its own `Merge chook helper <name>` merge commit on its current branch, in the merge order, with your own git settings (your signature, your hooks), exactly as for one repository ([subagents.md](subagents.md#merging)).

Before anything is merged, every repository is checked: no merge in progress, no uncommitted changes to files the merge touches, and no conflict (`git merge-tree`, git 2.38 or later). If one of them is not ready, nothing is merged and you are told which repository and why. Should a merge still fail later (a signature that cannot be made, a hook that refuses), that merge is aborted, the repositories after it are left alone, and chook says which ones were merged; merging the workspace again later merges the rest.

## Permissions

`spawn` and `merge` rules work as before ([permissions.md](permissions.md#classes)), and for a helper with several repositories they can also name a repository, as `<helper>@<repository>`:

```toml
[permissions]
allow = ["merge"]                   # merge without asking ...
ask = ["merge:*@api"]               # ... except when api would change
deny = ["spawn:*@billing"]          # no helper gets a copy of billing
```

A rule with `@` matches a helper's repositories; a rule without one matches its name, as always. All rules that match the helper or one of its repositories are weighed together: a deny for one repository refuses the whole merge (or the start), an ask for one makes chook ask. A project's `.chook/config.toml` may add such `ask` and `deny` rules, never `allow` ones.

## For programs

A desktop app or a script drives all of this through `chook serve`: `workspaces/list` (with each workspace's size and whether it is stale, and the total), `workspaces/get`, `workspaces/merge`, `workspaces/drop`, `workspaces/rename`, `workspaces/resume` and `workspaces/prune` (`{"stale": true}` for the stale ones, `{"all": true}` for all of them, with a copy of unmerged work kept) ([protocol.md](protocol.md#workspaces)); the status carries the same numbers in `workspaces`. `helpers/*` keep working on the helpers of the session.
