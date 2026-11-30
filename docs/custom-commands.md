# Custom commands and skills

A **custom command** is a prompt you use often, kept in a Markdown file: `/review src/parse.rs` sends the text of `review.md` with the file name filled in. A **skill** is a set of instructions for one kind of task that the model loads by itself when the task comes up.

```
~/.config/chook/commands/review.md          /review, yours, in every project
<project>/.chook/commands/release-notes.md  /release-notes, the project's
<project>/.claude/commands/fix-issue.md     /fix-issue, Claude Code's, read too
<project>/.chook/skills/migrations/SKILL.md the skill `migrations`
```

## Custom commands

```markdown
---
description: Review a file for bugs and unclear names
argument-hint: FILE [FOCUS]
---
Review $1 carefully. Look for bugs first, then for names that do not say
what they mean. $ARGUMENTS
```

Type `/review src/parse.rs error handling` and the model gets:

```
Review src/parse.rs carefully. Look for bugs first, then for names that do not say
what they mean. src/parse.rs error handling
```

- **`$ARGUMENTS`** is everything after the name, **`$1` … `$9`** its words (quotes keep words together: `/move "old name" new` gives `$1` = `old name`). A file that uses neither gets the arguments appended after an empty line.
- **The name** is the file's name without `.md`; a file in a subfolder is `folder:name` (`frontend/component.md` is `/frontend:component`). Letters, digits, `-`, `_` and `.`.
- **The text** is sent as it is. Claude Code's `` !`git status` `` lines (which run a command there) and `@file` references stay plain text in chook: a command file never runs anything.
- In the chat, `/help` lists the custom commands with their descriptions, `/skills` lists them with where they come from and what their front matter sets, and Tab completes their names (the list under the box shows each one's argument hint and description). `//text` still sends a message that starts with `/`.
- `chook "/review src/parse.rs"` runs one as a single question, also with `--output json` ([scripting.md](scripting.md)).

### Front matter

All optional, between `---` lines at the top:

| Key | Meaning |
|-----|---------|
| `description` | Shown in `/help`, completion and the desktop app's list. Without one, the first line of the text. |
| `argument-hint` | What the arguments are: `FILE [FOCUS]`. |
| `allowed-tools` | The only tools this one answer may use, as a list: `Read, Grep, Bash(git diff:*)`. See below. |
| `model` | The model for this one answer; the next question goes back to the session's. |
| `effort` | The effort level for this one answer (`low` … `max`), fitted to the model. |

### `allowed-tools`

A list (`a, b` or `[a, b]` or one `- a` per line) of what the answer may use; everything else is not offered to the model and is refused if it calls it anyway. It only ever narrows: the mode and your rules still decide every call that is allowed, so `allowed-tools: Write` in plan mode writes nothing.

| Entry | Allows |
|-------|--------|
| `read`, `write`, `edit`, `delete`, `run`, `spawn`, `merge`, `helpers`, `memory`, `mcp`, `web` | that permission class's tools (`edit` includes `move_file`) |
| `read_file`, `list_files`, `search`, `write_file`, `edit_file`, `multi_edit`, `delete_file`, `run_command`, `web_fetch`, `mcp__github__*` … | those tools (globs for MCP) |
| `Read`, `Write`, `Edit`, `MultiEdit`, `Grep`, `Glob`, `LS`, `Task`, `WebFetch`, `WebSearch`, `TodoWrite` | Claude Code's names for chook's tools (`Edit` and `MultiEdit` are `edit_file` and `multi_edit`, `TodoWrite` is `update_tasks`) |
| `Bash` | `run_command` (and `command_output`, `stop_command`) |
| `Bash(git diff:*)` | `run_command` only for command lines starting with `git diff`; with several such entries, each command of a line must fit one of them |

Entries chook has no tool for (`NotebookEdit`, …) are left out with a warning. Loading a skill, searching the conversation and earlier conversations, and keeping the task list (`update_tasks`) are always allowed.

### Where they come from, and which one wins

| Folder | Origin | |
|--------|--------|---|
| `commands/` in chook's config folder (`~/.config/chook/commands/`, `%APPDATA%\chook\commands\`) | `user` | yours |
| `~/.claude/commands/` | `claude-user` | only with `claude_user = true` (below) |
| `.chook/commands/` in each folder of the project | `project` | |
| `.claude/commands/` in each folder of the project | `claude-project` | unless `claude = false` |

When two have the same name, the first in this order counts and the others are named in `/skills`: your own commands win over a project's (a repository cannot change what your `/review` does), and chook's folder over Claude Code's. Built-in commands (`/help`, `/model`, `/clear`, …) always win; a file named like one is reported and not used.

Your own commands are read when chook starts (the sandbox keeps chook out of the config folder after that); a project's are read again whenever they are listed or used, so a new file there counts at once.

**A project's commands are the repository's text.** They can put words in your message, nothing more: they run nothing, `allowed-tools` only narrows, and every call the answer makes is decided by your mode and rules as always. A project's command can name a model and an effort for its answer; `/skills` shows that before you use it.

### Settings

```toml
[custom_commands]
enabled = true       # false: no custom commands and no skills
claude = true        # read .claude/commands and .claude/skills in projects
claude_user = false  # read ~/.claude/commands and ~/.claude/skills
skills = true        # offer skills to the model
```

## Skills

```markdown
---
name: migrations
description: How to write and test a database migration in this project
---
1. Create the file with `make migration NAME=...` ...
2. Run `make test-migrations` before you finish.
```

A skill is a folder with a `SKILL.md`: `skills/NAME/SKILL.md` in chook's config folder (yours), `.chook/skills/NAME/` and `.claude/skills/NAME/` in the project (and `~/.claude/skills/` with `claude_user = true`). Its front matter needs a `description`; `name` defaults to the folder's name.

- The model sees every skill's name and description in its instructions, and a tool `use_skill` that returns a skill's text. When a task fits a description, it loads the skill first and follows it. Only the descriptions cost room in the context window until a skill is used.
- The result also lists the other files in the skill's folder; the model can read those of a project's skill with `read_file` (they are in the project). A skill of yours lives outside the project, so the model gets its `SKILL.md` and nothing else of the folder.
- `use_skill` needs no permission: it reads instructions, like `CHOOK.md`. It is not offered in `chat` mode. `/skills` lists the skills.
- The same precedence as for commands: yours, then Claude Code's of yours, then the project's.

## For programs that drive chook

`custom_commands/list` lists the commands and skills, `custom_commands/expand` fills in a command's arguments, and `turn/send` takes `{"command": {"name": "review", "arguments": "src/parse.rs"}}` to send one with its tools, model and effort ([protocol.md](protocol.md#custom-commands-and-skills)). The desktop app shows the matching commands above the message field as soon as you type `/` ([gui/README.md](../gui/README.md)).
