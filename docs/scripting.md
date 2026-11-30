# Scripts and CI

chook answers one question and exits when you give it one: `chook "why does the build fail?"`. For scripts, CI jobs and other programs it can also say what happened in JSON, take several messages on stdin, stop at a limit, and tell by its exit code how it went.

```sh
chook --output json "summarise the changes in CHANGELOG.md"
chook --output stream-json "fix the failing test" | jq -c 'select(.type == "tool_finished")'
printf '%s\n' '{"text": "read the README"}' '{"text": "now shorten it"}' \
  | chook --input stream-json --output json --yes
chook --output json --max-turns 10 --max-cost 0.50 --yes "update the snapshots"
```

(Claude Code's `-p "prompt"` is chook's plain question argument: in chook, `-p` chooses the provider.)

## `--output json`

Prints exactly one JSON object on stdout when the run is over, whatever happened, also when chook could not start (then with `outcome` `error` and the reason). Notices go to stderr as lines (`warning: …`).

```json
{
  "type": "result",
  "outcome": "answer",
  "exit_code": 0,
  "answer": "The test failed because …",
  "session_id": "2026-11-30-1412-3f9a",
  "model": "claude-haiku-5-5",
  "provider": "anthropic",
  "turns": 1,
  "requests": 3,
  "tool_calls": [
    {"tool": "read_file", "title": "read tests/parse.rs", "outcome": "done", "detail": "120 lines"},
    {"tool": "run_command", "title": "run `cargo test -p parser`", "outcome": "done", "detail": "$ cargo test -p parser"}
  ],
  "usage": {"prompt_tokens": 18230, "completion_tokens": 812, "cache_read": 12000, "cache_write": 0, "cost": 0.0041, "elapsed_ms": 9120},
  "cost": 0.0041,
  "refused": [],
  "error": null,
  "duration_ms": 9874
}
```

| Field | |
|-------|---|
| `outcome` | `answer`, `refused` (a call needed a yes nobody could give, or a hook refused the question), `max_turns`, `max_cost`, `rounds` (`[agent] max_rounds`, 200 by default), `loop` (the model kept making the same calls), `max_turn_cost`, `stopped`, `quit` or `error` |
| `exit_code` | what chook exits with (below) |
| `answer` | the model's last answer, Markdown |
| `session_id` | the saved conversation: `chook --resume ID "…"` or `-c` goes on with it |
| `turns`, `requests` | questions sent, and requests to the model over all of them |
| `tool_calls` | every tool call of the run: the tool, the line the terminal shows, `done`, `failed` or `skipped` (refused, declined, not run), and what came of it |
| `usage`, `cost` | tokens and time of all requests; dollars as the provider says, else from the model's price when chook knows it |
| `refused` | the calls that needed your yes (their titles) |
| `error` | what went wrong |

The schema is [protocol/run-result.json](protocol/run-result.json).

## `--output stream-json`

Prints every event of the run as it happens, one JSON object per line, and the same result object as the last line. The events are those of `chook serve` ([protocol.md](protocol.md#events)), with the same schema ([protocol/event.json](protocol/event.json)): `session_started`, `user_message`, `request_started`, `assistant_delta` (pieces of the answer), `tool_started` and `tool_finished`, `command_output`, `approval_requested` (answered at once, see below), `hook_finished`, `notice`, `usage_updated` (tokens and cost after each request to the model, with the question's totals so far and what the session cost), `turn_finished`, … A script that reads it line by line sees progress as it comes; one that only wants the end takes the last line.

```sh
chook --output stream-json "rename parse to parse_line everywhere" --yes \
  | while read -r line; do
      case "$(jq -r .type <<<"$line")" in
        tool_finished) jq -r '"\(.title) → \(.detail)"' <<<"$line" ;;
        result) jq -r '"done: \(.outcome)"' <<<"$line" ;;
      esac
    done
```

## `--input stream-json`

Reads messages from stdin, one JSON object per line, and sends them one after the other in the same conversation, each after the answer to the one before. Each line is the params of `chook serve`'s `turn/send` ([protocol/send-params.json](protocol/send-params.json)):

```json
{"text": "read src/parse.rs"}
{"text": "what does this show?", "attachments": [{"path": "docs/plot.png"}]}
{"text": "", "command": {"name": "review", "arguments": "src/parse.rs"}}
```

A question on the command line goes first. Empty lines are skipped. A line that is not such an object ends the run with `error` (`line 2 of stdin is not a message: …`), and so does the first message whose turn does not end with an answer. Text that starts with `/` and names a [custom command](custom-commands.md) runs it, as it does on the command line.

## Approvals

Nobody can be asked in these runs (nor in a plain `chook "…"` without a terminal): every call that needs a yes is refused, the model is told so, and the run ends with `outcome` `refused` and exit code 3 even if the model answered something. To let calls through, say beforehand what is allowed:

```sh
chook --yes …                                  # everything (deny rules and the sandbox still hold)
chook --mode auto-edit --allow 'run:cargo test*' …   # edits, and the tests
chook --mode plan …                            # read-only: nothing needs a yes
```

Rules from your config and the project's `.chook/config.toml` count as always ([permissions.md](permissions.md)). Hooks run as always ([hooks.md](hooks.md)); a project's hooks only when you approved them in a chat before.

## Limits

| Option | Stops |
|--------|-------|
| `--max-turns N` | after N rounds of tool calls for a question; `outcome` `max_turns`, exit code 4 |
| `--max-cost DOLLARS` | before the next request once the session's requests cost this much; `outcome` `max_cost`, exit code 4. The cost is the provider's, else the model's price times the tokens; chook refuses to start when it knows no price for the model (set one under `[models]`, see [providers.md](providers.md)). The check comes after each request, so the last one can go a little over. |

Both also work for a plain one-shot question.

The limits of the config file ([agent.md](agent.md#limits-and-loops)) apply too, and in a script they end the run instead of asking: `[agent] max_rounds` (200 rounds by default) with `outcome` `rounds`; a model that keeps making the same call after chook told it so with `outcome` `loop`; `[agent] max_turn_cost` with `outcome` `max_turn_cost`. All three exit with code 4, without a further request for a summary. `[agent] max_rounds = 0` and no `--max-turns` leave only the loop check.

## Exit codes

| Code | |
|------|---|
| 0 | the model answered |
| 1 | an error: the provider, the network, the config, a bad stdin line |
| 2 | a mistake on the command line |
| 3 | refused: a call needed a yes nobody could give, or a hook refused the question |
| 4 | a limit: `--max-turns`, `--max-cost`, or one of `[agent]`: `max_rounds`, a loop, `max_turn_cost` |
| 130 | stopped (Ctrl+C) |

## In CI

```yaml
# .github/workflows/review.yml (part of it)
- name: Review the change
  env:
    ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}
  run: |
    git diff origin/main... > change.diff
    chook --mode plan --output json -p anthropic -m claude-haiku-5-5 \
      --max-cost 0.20 "review this change; list real problems only" < change.diff > review.json
    jq -r .answer review.json >> "$GITHUB_STEP_SUMMARY"
```

- Piped text is added to the question, as always ([usage.md](usage.md)); with `--input stream-json`, stdin holds the messages instead.
- In CI there is no keyring: give the key in the provider's variable (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, …; with `--url`, `CHOOK_API_KEY`), see [providers.md](providers.md).
- `CHOOK_NO_MODEL_DOWNLOAD=1` keeps chook from downloading the local model for meaning search in the memory.
- The conversation is saved as usual; `--resume` with the `session_id` continues it in a later step.
