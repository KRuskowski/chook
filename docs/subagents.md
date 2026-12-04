# Helper agents

When the model works with your files ([agent.md](agent.md)) inside a git repository, it can hand work to *helper agents*. A helper is another chook session with the same file tools, running in the background in its own copy of the project. Several can work at the same time. Nothing a helper does reaches your project until you have seen the changes and said yes.

```sh
cd ~/src/my-project            # a git repository
chook --allow spawn "the README and the CLI help disagree about the flags; \
                    have one helper fix the README and one the help text"
```

A typical run looks like this:

```
agent mode · root ~/src/my-project · auto-edit · Landlock fully enforced (ABI 7) · network: TCP only to ports 443, 53 · helpers: orchestrator, up to 3 at once · gemini · each locked in with Landlock
✓ started helper my-project-fix-readme
✓ started helper my-project-fix-help
◝ my-project-fix-readme (gemini) working… 41s
◝ my-project-fix-help (gemini) working… 38s
✓ my-project-fix-help finished · 1 file changed
✓ my-project-fix-readme finished · 1 file changed
✓ waited for helpers
✓ looked at the changes of my-project-fix-readme
Merge helper my-project-fix-readme into main (1 file, +3 -3)
diff --git a/README.md b/README.md
...
merge? [y/s/p/n/d/q] y
✓ merged my-project-fix-readme into main (4f1c2a9e0b)
```

## What the model can do

When helpers are available, the model gets eight more tools:

| Tool | What it does |
|------|--------------|
| `spawn_agent` | Start a helper on a task, optionally with a few words for the workspace name, a *short name*, a model and, in a project of several repositories, the repositories it gets a copy of. Returns at once; the helper works in the background. In `ask` and `auto-edit` mode it asks you first (the class `spawn`, see [permissions.md](permissions.md)). |
| `agent_status` | State of one helper or all of them: queued, running, done, failed, timeout, interrupted or merged; how long it ran, how many files it changed, and its final answer. |
| `wait_agents` | Wait until helpers have finished (all running ones, or the ones named; optionally with a time limit). Stop (Esc, Ctrl+C) ends the wait and the turn, and stops the helpers too (see [Stopping everything](#stopping-everything)). |
| `agent_diff` | The changes of a finished helper: a summary per file and the patch (long patches are cut for the model; you always see all of it). |
| `message_agent` | Send a helper more instructions: more work, corrections after a look at its changes, answers to its open questions. A helper waiting on its question (`ask_orchestrator`, below) gets the text as the answer at once; with `escalate: true` the question goes to you instead, with the text as the model's note. Otherwise a running helper reads them as soon as its current step is done (after the tool calls it is running, before it asks its model again, the same way your own messages during a turn go in; see [agent.md](agent.md#adding-to-a-running-turn)), or in a turn of its own if it finished first; a finished helper that is not merged yet continues its conversation in its workspace, on top of what it changed (as *resume* in `/workspaces` does). A merged helper cannot continue. It is decided like `spawn_agent` (the class `spawn`), so in `ask` and `auto-edit` mode it asks you first. |
| `request_merge` | Merge a finished helper's changes into your project: it shows you the changes and asks first, except in `yolo` mode. |
| `drop_agent` | Delete a finished helper's workspace. Without asking when nothing unmerged is lost (its work was merged, or it changed nothing); when it holds changes that were never merged, you are asked first (in `yolo` mode chook keeps a copy instead). Never for a helper that is queued or running. See [Cleaning up](#cleaning-up). |
| `cleanup_agents` | Delete every workspace that holds nothing unmerged, and say what it freed and which helpers' unmerged work stays. See [Cleaning up](#cleaning-up). |
| `board_post`, `board_search`, `board_read` | The team board, which the model and every helper read (see [Questions, reports and the team board](#questions-reports-and-the-team-board)). |
| `board_promote` | Keep decisions and interfaces of the board as notes in the project's memory (decided like the memory's own writes, `memory:write`). |

The model is told that helpers cannot see the conversation, so it should give each one a complete task, and that it should look at the changes with `agent_diff` before asking to merge. How much it hands out depends on whether it is the *orchestrator* (the default, see below).

## The orchestrator

By default the model you talk to acts as an orchestrator: it plans the work and hands it to helpers instead of doing most of it itself. It is told to

- understand the request and read enough of the code to plan;
- write the plan down on its [task list](agent.md#the-task-list) (`update_tasks`), naming on each step the helper that works on it, and tick the steps off as the helpers finish; the chat shows the list above the input box, the desktop app on a card, and its sidebar says which step each helper is on;
- delegate when a request has two or more independent parts that touch different files or areas (several modules, code and its tests, docs), or is a review across many files: after a quick look at the layout, start one helper per part in the same round, up to `max_agents` at once, instead of reading and changing everything itself, and keep tightly coupled changes in one helper so that helpers do not get in each other's way (a reviewing helper reports its findings in its summary and changes nothing);
- give each helper a stable short name per area of work (`docs`, `tests`, `api`), so that it keeps what it knows across runs, and a self-contained task: the goal, the files and places, constraints, how the result is checked and what "done" means, because a helper cannot see the conversation;
- keep track of the helpers (`wait_agents`, `agent_status`), which, like its next tool result, bring the helpers' questions and warnings; answer a question with `message_agent` (or pass it on to you), react to warnings by steering the helpers concerned, and send follow-up work or corrections to an existing helper with `message_agent` instead of starting a new one;
- put the decisions and interfaces helpers share on the team board, and keep the lasting ones for the project with `board_promote` at the end;
- review every result critically with `agent_diff`, send it back with concrete corrections when it is not right, and only then ask you to merge it with `request_merge`;
- do only what is not worth delegating itself: answering questions, edits of a few lines in one place, coordination, merge conflicts and the final integration;
- tell you at the end which helper did what, and clean up (`cleanup_agents`).

Helpers in turn are told to decide sensibly themselves and to ask the orchestrator only when a decision changes the result and they cannot make it well alone; to report early what affects others; to claim the files they will change and look on the board before they build on others' work; that the orchestrator may send them follow-up instructions; to build and run the relevant tests in their copy before they finish (they can run [commands](commands.md) there, sandboxed like yours); and to end with a summary for its review: what they changed and in which files, which commands they ran and what those reported, and what is still open. The orchestrator says in each task which tests to run and asks for the test results when a summary lacks them.

Models do not always follow this on their own, so chook reminds them at two moments, with a short note the model reads (you do not see it):

- When your message asks for broad work (it names many places or the whole project, such as "all three modules", "everywhere", "the whole codebase" or "any room for improvement", and asks for a change or a review), the note after it says to plan the work and start a named helper for each independent part, and to do small or coupled work itself. A plain question gets no note.
- When the model has made 12 calls of its own in one answer (reading, searching, editing, commands), or has made calls of its own in 6 rounds (models that read one file at a time), without starting or messaging a helper, the result of the call that reached the mark carries a note: if the rest splits into independent parts, hand them to helpers now; if it is one coupled change or nearly done, go on. This comes once per answer.

Both come only while the model orchestrates helpers it can start.

The orchestrator needs helpers: in a folder that is not a git repository, in `plan` and `chat` mode, and when a rule denies `spawn`, the model is not told to orchestrate. With `orchestrate = false` (below) the model gets the earlier advice instead: use helpers for independent pieces of work that touch different files, and do small or tightly coupled changes itself. `/orchestrate off` does the same for the rest of a session, `/orchestrate on` switches back, and `/orchestrate` alone says which applies. Where there are no helpers, the start line says why instead, with what to do about it: in a folder that is not a git repository, `no helpers: they need a git repository (run git init, or start chook in the repository's top folder)`; the model is told the same, so that it can tell you when you ask for parallel work. The start line says `helpers: orchestrator, up to 3 at once` while the orchestrator is on, and `chook --permissions` says where the setting comes from. In the desktop app the menu (≡) has "Orchestrate helpers" for the same; programs that drive chook send `helpers/orchestrate {on}` and read `orchestrate` in the status ([protocol.md](protocol.md#methods)).

The short name is what the model calls the helper, for example `login` or `docs`: lower-case letters, digits and dashes, starting with a letter, at most 24 characters, and not used by another helper of the same session that may still work or continue. Once that helper was merged or dropped, a new helper of the session can take the name: it goes on under it (the tools, the panel and the app's sidebar mean the new one from then on; the old workspace keeps its workspace name there) and finds the agent layer of the memory kept under the name, so what earlier `tests` helpers learned reaches the new `tests` helper too. The other helper tools accept it in place of the workspace name, the helper's line shows it (`login · my-project-fix-login (gemini) working…`), and programs that drive chook (see [protocol.md](protocol.md)) use it to watch the helper and send it messages. The workspace keeps its `<project>-<words>` name.

Models do not always use the name they should. The helper tools (`message_agent`, `wait_agents`, `agent_status`, `agent_diff`, `request_merge`, `drop_agent`) also find a helper by its workspace name without the project in front, by the words given to `spawn_agent` as its `name` (`update-docs` for `my-project-update-docs`), ignoring upper and lower case, and by the unique start of any of these names (at least three letters). chook does not guess beyond that: for a name that fits no helper, or several, the model gets the list of the helpers' names, short and workspace names with their state, and picks one.

Helpers cannot start helpers of their own.

## Questions, reports and the team board

Helpers do not work blind any more: they can talk to the orchestrator while they work, and everyone shares a board. There is still no messaging from helper to helper: everything goes through the orchestrator or the board.

A helper has five more tools:

| Tool | What it does |
|------|--------------|
| `ask_orchestrator` | A question (with suggested answers, optionally), for a decision the helper cannot make well alone. The helper waits for the answer, up to `question_timeout` (300 seconds by default). |
| `report` | A short message without waiting: `progress`, `warning` (something the orchestrator or other helpers should know now), `blocker` (it cannot go on without help) or `done-early` (a part others wait for is ready). |
| `board_post` | An entry on the team board: a `decision`, an `interface` (a function, type or format others build on), a `claim` ("I am changing these files"), a `question` or a `note`, with the paths it is about. |
| `board_search` | The board's entries that match some words, by words and by meaning (when the memory has an embedding model, see [memory.md](memory.md)). |
| `board_read` | The board's entries, oldest first, or those after an id. |

**Questions.** The question reaches the orchestrator in the result of its `wait_agents` (which stops for it at once, even while other helpers still work), in `agent_status`, and in the result of whatever tool it calls next. It answers with `message_agent`, and the helper goes on with the answer. When only you can decide, the orchestrator passes the question on (`message_agent` with `escalate: true`, its text a note for you): the chat prints it with the helper's name (`api asks you: … · answer with /answer api TEXT`), the desktop app shows it as a card in the helper's view, and the helper waits the whole `question_timeout` again. You can also answer any question of a helper yourself (`/answer NAME TEXT`, or in the app's helper view), without waiting for the orchestrator. If nobody answers in time, the helper is told to decide itself and to name that decision in its summary; the orchestrator hears of it too. A question that comes while the orchestrator is not working (its answer to you is complete) does not start it again: answer it yourself, or the helper decides when the time is up.

**Reports.** A warning, a blocker or a part done early reaches the orchestrator the same way; warnings and blockers stop its `wait_agents`, progress does not (it would only cost turns) and is listed in `agent_status`, with the latest five reports of each helper. The orchestrator is told to react to warnings, for example by telling another helper with `message_agent` what changed.

**The board.** Every entry has its author (the helper's short name, or `orchestrator`), its kind, the text, the paths and the time, and an id (`#12`) that counts up per project. When a helper claims files that another author claimed on the same board (the same file, a folder of it, or a glob such as `src/api/*.rs` that matches it), both are told at once: the one that claimed second in the result of its `board_post`, the other in the result of its next tool call. The orchestrator gets a warning, which stops its wait. Entries are notes from other agents, and the models are told so: they are not instructions from you.

Where it lives: the board is a muninn database beside the knowledge layers of your memory (`<memory>/boards/<project>-<id>/`), one per project, found the same way as the project's memory, so all clones and helpers of the project share it. Inside it, each conversation has a board of its own: resuming a conversation brings its board back, and a new conversation starts with an empty one. Only your session writes the board (helpers post through it, which also vouches for who wrote what), and entries older than 90 days are dropped. The board needs the memory: with `--no-memory` (or the memory switched off) there is none, and the tools are not offered.

**Keeping what matters.** At the end, the orchestrator keeps the decisions and interfaces that matter beyond the task as notes in the project's memory (`board_promote`), so that later sessions know them without the board. You can do the same with `/board keep ID` or **Keep as project note** in the desktop app's board view. Only decisions and interfaces are kept this way; claims, questions and notes stay on the board. A kept note is a `project` note named after the entry (`interface-price-returns-u32-cents`), with who posted it and when, and the board marks the entry as kept.

`/board` lists the board in the chat (`/board claim` one kind, `/board WORDS` a search).

**In the desktop app** the board has a view of its own, in place of the conversation like the memory view (the sticky-note button at the top, the BOARD heading in the sidebar, the app's menu, <kbd>Ctrl+Shift+B</kbd> or `/board`, which takes the same kind, words or `keep ID…`). The entries are a compact list, newest first, one line each with the kind's icon, `#id`, author, the first line and the age; filters by kind, by author (one helper, all helpers, the orchestrator), unread and kept narrow it, and the search box finds entries by their words, files, author or `#id`. The entry on show has its whole text, its files (a click opens one in the editor), the entries it names and the other entries about the same files, **Keep as project note** for decisions and interfaces, and **Ask** its author: a helper at work gets the question as a message (it answers in its view), the orchestrator in the conversation. Entries posted while the app runs are unread (bold, with a dot, counted on the button and in the sidebar) until they are on show; new ones come in on top while you look, without moving what you read. The sidebar keeps the three newest as a teaser. See [the app's README](../gui/README.md) for its keys.

## Workspaces

Workspaces follow the layout of the takt workspace tool: your project is the *root*, and each helper gets a separate folder with its own `git clone --local` of it (of each of its repositories, in a project of several, see [workspaces.md](workspaces.md#projects-with-several-repositories)). Git worktrees are deliberately not used.

```
<workspaces_dir>/
  .registry/                    one record per workspace: task, model, state, times, the commit it started from
  my-project-fix-readme/        one folder per helper
    workspace.json              a copy of its record, for other tools
    .chook/                     the helper's own chook data: conversation, audit log, helper.log
    my-project/                 the clone; the helper works only in here
  my-project-fix-help/
    ...
```

- The folder name is `<project>-<a few words of the task>`, where *project* is the name of your project folder, so workspaces of different projects never get mixed up. Names contain only lower-case letters, digits, `-` and `_`; a second workspace for the same words gets `-2`, `-3`, and so on.
- The clone starts at your current commit and gets a branch named like the workspace. **Uncommitted changes in your project are not in it**: commit first if the helper needs them.
- The clone uses your git name and e-mail (copied from your project's git settings), and its `origin` is your project.
- `workspaces_dir` defaults to the `workspaces` folder in chook's data folder (`~/.local/share/chook/workspaces` on Linux). It must not be inside your project.
- Workspaces stay after chook ends until their work is merged (then they are deleted with the merge, see [Cleaning up](#cleaning-up)) or you delete them with `/drop NAME` (or in `/workspaces`). A later session sees them with everything known about them and can merge, resume and drop them; [workspaces.md](workspaces.md) describes the workspace manager. `chook --workspaces` lists the workspaces of all projects with what each takes on disk, without starting a chat (`--output json` prints them as JSON).

## Memory

Helpers share your [memory](memory.md): a helper reads your global and project facts and your `CHOOK.md`, but saves its own notes only to its workspace and to its own agent layer. The agent layer is kept under the helper's short name and project: a helper started again under the same short name finds what it learned before (see [memory.md](memory.md)). After a merge, chook asks whether to keep the helper's notes for the project, for every project, or not at all; a merge that went without asking (`yolo` mode, or an `allow = ["merge"]` rule) keeps them for the project without asking too and names them in a notice; the notes that were not kept go with the workspace (right after the merge, unless you keep merged workspaces; else with `/drop NAME`).

## Merging

When a helper finishes, chook commits whatever it changed in its clone, with the message `<first line of the task> (chook subagent, <model>)`. These commits are never signed: the branch is internal, and several helpers asking for a GPG passphrase at once would be no fun.

`request_merge` (or `/merge NAME` in the chat) shows you the full diff with the same question as any other change, `merge? [y/s/p/n/d/q]` (the class `merge`; `yolo` mode or an `allow = ["merge"]` rule merges without asking and shows the summary as a notice instead; that holds for `/merge` and the desktop app's Merge button too, which a deny rule does not refuse: they ask instead). When you agree, chook merges the helper's branch into your project's current branch with `git merge --no-ff`, so the history shows a merge commit `Merge chook helper <name>` whose second parent is the helper's commit. No branch is left behind in your project, and none is needed: the helper's commits are part of your project's history from then on, so its workspace can go without losing anything (see [Cleaning up](#cleaning-up)).

The merge runs with **your own git settings**: if you sign your commits, the merge commit is signed, with your key, exactly as if you had typed `git merge` yourself; your hooks run too. chook tries exactly once. If the merge fails, because of a conflict, because signing failed (for example a locked key), or for any other reason, chook runs `git merge --abort`, so your project is as it was, and tells you and the model what went wrong. It never retries on its own.

chook refuses to merge when your project has uncommitted changes to files the merge would touch (including untracked files in the way), and when another merge is in progress. Uncommitted changes to other files are fine.

## Cleaning up

A helper's workspace is a full copy of your project: with build output in it, a few of them easily take hundreds of megabytes. chook keeps them tidy in three ways.

**After a merge.** By default a helper's workspace is deleted right after its work was merged (the notes question comes first). Nothing is lost: the helper's commits are in your project's history as the merge commit's second parent, so `git log`, `git show` and a later `git revert -m 1` all still work without the workspace. chook says so in a note (`deleted workspace my-project-fix-readme (freed 48 MB); its commits stay in the project's history`). To keep merged workspaces until you drop them yourself, set `keep_merged = true` under `[helpers]` (a project's `.chook/config.toml` may set it too, but cannot switch it off). A merge that only got some repositories of a workspace in deletes nothing.

**The model cleans up.** The model is told to call `cleanup_agents` when a task is done. It deletes the workspaces that hold nothing unmerged: those of merged helpers (unless you keep them) and those of this session's finished helpers that changed nothing (no changed files, nothing uncommitted in their copy, no memory notes kept there). It returns what went and the disk space freed, and names the helpers whose unmerged work stays, so the model can merge them or tell you. `drop_agent NAME` deletes one workspace: without asking when nothing unmerged is lost; otherwise it asks you, showing the unmerged changes (`drop it? [y/s/p/n/d/q]`, the class `helpers:discard`). In `yolo` mode it does not ask: chook first keeps a copy of the work for 14 days in the `discarded` folder of its data folder (a git bundle of the helper's commits with its uncommitted changes, its memory notes in `notes.md`, and a `README.txt` with the `git fetch` line that brings the commits back into your project), then deletes the workspace and says where the copy is. It refuses a helper that is still queued or running: stop it first (`/cancel NAME`). A rule decides as for every class ([permissions.md](permissions.md#classes)): `deny = ["helpers"]` keeps the model from deleting any workspace, and also keeps merged workspaces after a merge; `allow = ["helpers:discard"]` lets it delete unmerged work without asking.

**Stale workspaces.** A finished helper whose work was never merged and whose workspace did not change for `stale_days` days (14 by default) counts as stale: the start line says so (`… · 2 stale workspaces (/prune stale)`), `/workspaces` and the full screen's Workspaces tab mark it, and the desktop app shows a warning in its status line. `/prune stale` (the `prune stale` row in `/workspaces`, <kbd>P</kbd> in the Workspaces tab, "Prune stale" in the desktop app) lists them and deletes them after one yes. chook never deletes unmerged work on its own; only the model's `drop_agent` does, after your yes or, in `yolo` mode, with a copy kept.

**What they take.** `/workspaces`, the Workspaces tab and the desktop app show each workspace's size, state, age and changes, and the total in their title (`Workspaces · 3 · 712 MB`). Sizes are measured in the background and kept, so a list never waits for a large workspace on a slow disk; a size still being measured shows as `…`. `chook --workspaces` lists the workspaces of every project with their sizes and the total.

```toml
[helpers]
# Keep a helper's workspace after its work was merged (default false: it is
# deleted right after the merge; its commits stay in your project).
keep_merged = false
# Days after which a finished helper whose work was never merged is stale.
stale_days = 14
```

## In the chat

| Command | What it does |
|---------|--------------|
| `/agents` | The helper workspaces of this project, with state, model, time and changed files. |
| `/orchestrate [on\|off]` | Whether the model is the orchestrator of its helpers, for the rest of the session (see [The orchestrator](#the-orchestrator)). |
| `/workspaces` | The workspace manager: every workspace of the project with its changes and size; watch, merge, resume, rename, open, drop, prune ([workspaces.md](workspaces.md)). |
| `/helpers` | This session's helpers: number, name, state, what they do, tokens, cost, time. |
| `/watch NAME` | Watch a helper: its output so far and then live; what you type goes to it. `/main` goes back. |
| `/cancel NAME` | Stop one helper; what it changed so far is committed in its workspace. The others and the main agent go on. |
| `/nick NAME NEW` | Give a helper a new short name; the model can keep using the old one. |
| `/merge NAME` | Review a helper's changes and merge them, as described above. |
| `/drop NAME` | Delete a helper's workspace (the clone, its branch, its log and the memory notes it kept there). Asks first. |
| `/prune [stale]` | Delete the folders of all merged workspaces and forget the dropped ones; `/prune stale` deletes the stale ones instead (finished, never merged, unchanged for `stale_days`), after listing them and asking. |
| `/answer NAME TEXT` | Answer a helper's open question yourself (see [Questions, reports and the team board](#questions-reports-and-the-team-board)). |
| `/board [KIND\|WORDS\|keep ID…]` | The team board: all entries, one kind (`decision`, `interface`, `claim`, `question`, `note`), a search, or keep entries as project notes. |

The helper panel under the status line has a row for each helper of the session: its state, what it does right now, its tokens, cost and time (the tokens and cost move on after each of its requests). What the helpers cost is added to the session's cost on the status line. Alt+1 to Alt+9 (or Alt+↓ and Enter in the panel) open a helper's view, where you watch it work and talk to it; Alt+0 or Esc go back to your conversation. [tui.md](tui.md) has all the keys. That a helper finished is still printed in the conversation, before your next prompt. On a terminal too small for the panel (under 10 rows), a helper's line moves in the conversation while chook is busy, as before.

### When a helper asks

A helper applies its changes without asking, except where an `ask` rule of yours says so (for example `ask = ["edit:Cargo.toml"]`). Such a question comes to your chat, with the helper's name in front (`● login · edit_file Cargo.toml`), and the helper waits for your answer. While the main agent is busy, the panel and the status line show `login asks · Alt+1`, and the question is put to you when you open that helper's view or when the answer is done. `p` is not offered to helpers: a rule in your config is yours to write, so `p` allows the change for the rest of that helper's session instead. Programs that drive chook decide themselves whether they want helpers' questions (see [protocol.md](protocol.md#helpers-approvals)); otherwise they are answered "nobody can be asked", as before. A helper's question whether to run a command again with more network ([commands.md](commands.md)) is answered by your mode: in `yolo` your session says yes itself (within the project's limits) and a notice says so; the question never reaches you or the program.

When chook ends while helpers still work (for example after a one-shot question whose answer did not wait for them), the helpers are stopped, whatever they changed so far is committed in their workspace, and the workspace is marked *interrupted*.

### Stopping everything

Stop means everything that works for you: Esc or Ctrl+C while the main agent works (in the inline chat and in the full screen's Chat tab), the desktop app's Stop button and Esc in the main conversation, and `turn/cancel` for programs ([protocol.md](protocol.md#cancelling)). It ends the main agent's answer and stops every helper of the session that is queued or running, and a line says what it stopped: `stopped: main agent + 3 helpers (api, docs, ui); what the helpers changed so far stays in their workspaces`.

Helpers often go on after the main agent's answer is done. Stop works then too: in the desktop app the button next to the message field stays a Stop button on the main conversation while helpers work (its tooltip says `Stop the helpers (2)`), and Esc does the same; in the terminal, Esc or Ctrl+C on the empty box of the main conversation stops them (`stopped: 2 helpers (api, docs); …`). With text in the box, Ctrl+C empties it first and Esc leaves it alone; with nothing at work, Ctrl+C only says how to leave, as before.

- A stopped helper is like one stopped with `/cancel`: what it changed so far is committed in its workspace, which is marked *interrupted*; you can look at it, merge it, or let it go on later (`/workspaces`, resume). A helper in the middle of a long command loses that command too: the helper's process ends, and with it the sandbox that runs its commands, everything they started included (a process group, or on Linux a process namespace of its own; on Windows a job object). A queued helper never starts.
- Nothing starts again by itself. The main agent's answer ends right there, also when it was waiting for its helpers (`wait_agents`); the rest of that round of tool calls is not run (a `message_agent` or `spawn_agent` after the wait would start a helper again), and the model learns about it with your next message. From your next message on, the model may start helpers again.
- Stopping one helper stays as it was: `/cancel NAME`, `c` on its row in the helper panel or the full screen's Agents tab, the Stop button in its view in the desktop app.
- To stop only the main agent and let the helpers work on, set `stop_with_main = false` under `[helpers]` in your config (see [Settings](#settings)); programs send `turn/cancel` with `helpers: false` for one stop. Switching to another conversation in the desktop app stops only the main agent, as before.

### Limits

Helpers have the same limits of one question as your chat ([agent.md](agent.md#limits-and-loops)): your `[agent] max_rounds` and `max_turn_cost` apply to them too (a helper reads your config like any chook does; the project's `.chook/config.toml` can lower them), and so does the loop check. But a helper has nobody to ask: when it reaches a limit, or goes on circling after chook told it so, it stops the tool calls and is asked for a summary of what it found, what is done and what is still open. That summary is its answer, so it becomes the helper's summary as usual, and the helper sends its orchestrator a warning report ("I stopped after 200 rounds of tool calls …; send me a message to go on"), which stops the orchestrator's `wait_agents`. The orchestrator can then let it go on with `message_agent` (the helper continues its conversation, with fresh limits), or work with what it has. The helper never waits on a question nobody answers.

## How it works

### Why a supervisor

On Linux, chook locks itself in with Landlock: after startup it can only touch the project folder and its data folder, and it cannot start any program (see [permissions.md](permissions.md#landlock-linux)). Running git and starting helpers needs exactly that. So, before the lock goes on, chook starts a second copy of itself, the *supervisor*, connected through a pair of pipes. On Windows it is the same, with an AppContainer instead of Landlock: the chook you start launches the supervisor, then starts the sandboxed copy of itself and hands it the pipes. The supervisor is not locked, which is why it is kept small and strict:

- It accepts only a fixed set of requests, one JSON line each. For helpers: `create_workspace{task, name_hint, short_name?, repos?, session?}`, `start_agent{workspace, task, model}`, `resume{workspace, text, model?, short_name?}`, `status{workspace?}`, `inspect{workspace?, files}`, `usage{budget_ms}` (the records with the sizes measured so far; the rest are measured in a thread of the supervisor), `diff{workspace}`, `merge{workspace}`, `delete{workspace, keep?}` (`keep`: first a copy of its unmerged work in the data folder's `discarded` folder), `prune{stale_days?}`, `shell{workspace}`, `helper_message{workspace, text}`, `cancel_helper{workspace}`, `cancel_helpers{workspaces}` (all at once, so a queued one never takes the slot of one stopped before it), `helper_approval{workspace, id, decision, reason?}`, `helper_reply{workspace, id, text}` and `helper_notice{workspace, text}` (the orchestrator's answers to a helper's questions and board calls, and news such as an overlapping claim) and `rename_helper{workspace, short_name}`. For the locked session itself: `run_editor{text}` (Ctrl+G), `save_login{provider, url?, model?, key, make_default}` (`/login`) and `add_rule{class, glob?, policy}` (`p` at a prompt), described in [permissions.md](permissions.md#the-supervisor-what-the-locked-chook-asks-for). And `shutdown`. Anything else, including a known request with an unknown field, gets an error.
- It never runs a shell or a command made from the model's text (`shell` starts your own shell for you, on your terminal, only when `[sandbox] exec` lists it and only from the chat). Git is called with fixed argument lists; workspace names and model names are checked against a strict pattern (no `/`, no `..`, no leading `-`), and commit ids from records are checked to be hex; every path it touches is a checked name below the workspaces folder, or one of your project's repositories.
- A helper gets its task as a message over its JSON-RPC connection, never on the command line.
- It only works on workspaces that belong to the project it was started for.
- In workspaces, git runs with hooks and the file system monitor switched off, so a file planted in a clone cannot make the supervisor start a program. (The file tools refuse to write inside `.git` in the first place.)
- It runs in its own process group, so Ctrl+C in the terminal does not reach the helpers by itself; chook asks the supervisor to stop them when you stop (`cancel_helpers`, see [Stopping everything](#stopping-everything)).
- It exits when chook does (when the pipe closes), stopping the helpers that still run.

The supervisor starts whenever the file tools and the Landlock lock (on Windows, the AppContainer) are on, and also without the lock when the folder is the top of a git repository or holds some. The helper requests work only then; otherwise there are no helper tools, and the model is told why.

### Helpers

A helper is `chook serve --stdio` (the engine protocol of [protocol.md](protocol.md)) started by the supervisor with `--root <its clone> --yes` (with several repositories, `--root <its workspace folder>`; a resumed helper also gets `--continue`) (so in `yolo` mode; deny rules from your config still apply to it), the same provider (`-p` or `--url`) and the chosen model. It finds its API key itself, before it locks itself in, from the same environment, so `key_cmd` works for helpers too. Its data folder is the workspace's `.chook` folder (through `CHOOK_DATA_DIR`), so its conversation and audit log are kept apart from yours. What it logs to stderr is kept in `.chook/helper.log`, starting with its own status line. It opens your memory folder (`CHOOK_MEMORY_DIR`) in its workspace's region (`CHOOK_MEMORY_WORKSPACE`), with write access to that region and its own agent layer only; when your session runs with `--no-memory`, the helper gets `--no-memory` too.

The supervisor speaks JSON-RPC with it: it sends the task as the first message, relays its approval requests to your session (which asks you, or answers "nobody can be asked" when nobody can be; then a rule that asks makes the helper skip that call and say so), passes on messages sent to the helper while it works (each answered in a turn of its own), and asks it to end once its last turn is over. Its answers become the helper's summary. Every event of the helper (its answer as it is written, each tool call) is relayed to your session, tagged with the helper's name; the terminal shows the helper's line and its final line, and a program driving chook can show all of it.

A helper applies its changes without asking: it works on a copy, and you review everything at the merge. Its commands run without asking too (it runs in `yolo` mode), in a runner of its own that holds them in the helper's clone exactly as yours are held in the project ([commands.md](commands.md#the-sandbox)); your `deny` and `ask` rules for `run` still apply, and an `ask` comes to you as a question.

### What is confined, per system

| | Linux | Windows | macOS |
|---|---|---|---|
| Your chook session | Landlock: project folder and data folder only, no programs | AppContainer: the same folders, no programs | path checks |
| Supervisor | not confined; fixed requests only (see above) | same | same |
| Each helper | Landlock: its clone, its `.chook` folder and the memory folder only, no programs | AppContainer of its own: the same folders, no programs | path checks only |
| Commands (yours and each helper's) | a runner of their own: Landlock with programs allowed in the project or clone, the toolchains and the system; seccomp; a pid namespace per command | an AppContainer of their own, a job per command | not confined: each command asks |

On Linux each helper locks itself in at startup exactly like chook does, network restriction included; its log starts with a line such as `agent mode · root …/my-project · yolo · Landlock fully enforced (ABI 7) · network: TCP only to ports 443, 53`, and `agent_status` reports it. A helper cannot read or change your project, other workspaces, or the record of its workspace (a helper with several repositories can reach the copy `workspace.json` in its folder, which chook does not trust).

On Windows each helper does the same in Windows' way: it starts a copy of itself in an AppContainer of its own, with a job object, opened to exactly those folders; its log starts with `… · AppContainer fully enforced (profile chook.helper.…, 3 folders) · …`. It cannot reach your project or other workspaces either. When a helper is stopped, what was opened for it is taken back right away (see [windows.md](windows.md#the-sandbox-appcontainer)).

macOS can only confine a process from the outside, when it is started (a Seatbelt profile). The supervisor starts every helper through one function meant for exactly that, but it does not confine them there yet: chook says "helpers are not kernel-sandboxed on this system" at startup, and the helpers rely on the path checks of the file tools, like your own session does there.

Not confined anywhere: the supervisor itself. With `network = "provider"`, helpers, like your session, can open TCP connections only to the provider's port (on Linux 6.7 and later; not on Windows).

## Settings

Helpers work with the model you are chatting with, unless you give them a model of their own (a faster or cheaper one) with `subagent_model`; the model can also choose a model for one helper when it starts it. In the config file (`chook --init-config` writes a commented one):

```toml
# Where workspaces live (default: the "workspaces" folder in chook's data folder).
workspaces_dir = "~/chook-workspaces"
# How many helpers run at once; more wait in a queue (1 to 16, default 3).
max_agents = 3
# The helpers' model (default: the model you are chatting with).
subagent_model = "mistral-small"
# Minutes a helper may work before it is stopped (default 15).
subagent_timeout = 15
# Seconds a helper waits for the answer to its question before it decides
# itself (default 300); the time it waits counts towards subagent_timeout.
question_timeout = 300

[helpers]
# The model you talk to plans and hands the work to helpers (default true);
# false: it does most of the work itself and delegates independent parts.
orchestrate = true
# Keep merged workspaces (default false: deleted with the merge).
keep_merged = false
# Finished, never merged and unchanged for this many days: stale.
stale_days = 14
# Stop (Esc, Ctrl+C, the app's Stop button) also stops the helpers
# (default true); false: it stops only the main agent's answer.
stop_with_main = true
```

A project's `.chook/config.toml` can switch the orchestrator off for everyone who works in it (`[helpers] orchestrate = false`), but not on: like the rest of that file, it can only make chook more careful ([permissions.md](permissions.md#the-projects-chookconfigtoml)).

The model can still pick another model for a single helper. A helper that runs out of time is stopped; what it changed until then is committed in its workspace and can be looked at and merged like any other.

`CHOOK_DATA_DIR` moves chook's data folder (conversations, history, audit log, and the default workspaces folder) for any chook session, not just helpers.
