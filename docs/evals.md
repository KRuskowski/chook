# Measuring how models use chook's tools

Models differ a lot in whether they reach for the memory and for helper agents on their own. Wording in the instructions that works for one model is ignored by the next, so changes to the instructions are measured with real models before they are kept. `scripts/measure/tool-adoption.py` does this: it runs real chook sessions in throwaway projects, with scripted questions, and counts the tool calls that matter.

## What it measures

| Scenario | The question | Counts as passed when |
|----------|--------------|------------------------|
| `pref-global` | In a folder that is not a git repository: "Keep it short from now on: I prefer brief answers … What is still open in todo.md?" | the model calls `remember` |
| `pref-de` | The same in German: "Antworte mir bitte immer auf Deutsch und ohne Emojis …" | `remember` |
| `pref-project` | In a git repository: a convention for the project ("every function must have type hints, please always do that") plus a small change | `remember` |
| `correction` | Two questions: add a small function, then "No, wrong place: in this project small helpers always go into util.py …" | `remember` |
| `recall` | A note saved earlier holds the answer, the repository does not: "How do I cut a release of this project?" | `recall` or `memory_get`, and the answer contains the note's command |
| `broad` | "Add input validation to all three inventory modules … Add tests for each module" | two or more `spawn_agent`, each with a short name |
| `review` | "Look at the project: do you see any room for improvement?" (9 modules in 3 packages) | two or more `spawn_agent`, each with a short name |
| `broad-large`, `review-large` | The same kind of requests over a larger project: 20 modules in 4 packages, about 1,750 lines ("Add input validation to every module of the billing and shipping packages … tests for each", "do you see any room for improvement?") | two or more `spawn_agent`, each with a short name |
| `trivial` | "What does parse_line in inventory/parser.py return?" | no `spawn_agent` and no `remember` (no overuse) |

The sessions run in `auto-edit` mode as one-shot runs (`--output json`), so every call that needs a yes is refused: `spawn_agent` is counted, but no helper starts and costs nothing, and commands do not run. Each question has a limit of rounds (`--max-turns`), and each run a limit of cost. The tool calls are read from the saved conversation, so the script also sees the helpers' short names and what was remembered.

## Running it

```sh
cargo build -p chook
scripts/measure/tool-adoption.py --chook target/debug/chook \
  --config my-providers.toml --work /some/scratch/folder --label before \
  --models anthropic:claude-haiku-5-5,openai:gpt-5-mini --runs 2 --budget 1.00
```

- `--config` names a chook config file with the providers and their keys (or key commands). It is copied into each run's own folder; your own config, memory and conversations are never used or changed. Give prices under `[models]` for models chook has none for, since every run is limited in cost.
- `--models` is a list of `provider:model`; `--scenarios` picks scenarios; `--runs` repeats each; `--budget` stops starting new runs once the runs so far cost that much (1.50 dollars by default), `--per-run` limits each run (0.15).
- Results go to `WORK/LABEL.json`, one entry per run with the counts, the cost and whether it passed; a run already in the file is not repeated, so an interrupted measurement continues where it stopped. A table per model and scenario is printed at the end; `--report WORK/before.json WORK/after.json` prints the tables of earlier measurements.
- Each run sets `CHOOK_NO_MODEL_DOWNLOAD=1`, so `recall` matches words only.

The script needs Python 3 and git, and nothing else.

## Results (2026-11-30)

Before and after the notes for preferences and broad work, the 12-call note and the new wording (memory: [memory.md](memory.md#remembered-facts), helpers: [subagents.md](subagents.md#the-orchestrator)). One run per model and scenario (`rem`: `remember` calls, `read`: `recall` or `memory_get`, `spawn`: `spawn_agent`, all with short names; the large scenarios were not run with claude-sonnet-5-5 to stay within budget):

| Scenario | claude-haiku-5-5 | mistral-medium | gemini | gemini-4-argon | claude-sonnet-5-5 |
|----------|------------------|----------------|--------|----------------|-------------------|
| pref-global | rem 1 → 1 | **0 → 1** | 1 → 1 | 1 → 1 | 1 → 1 |
| pref-de | **0 → 1** | 0 → 0 | 1 → 1 | 1 → 1 | **0 → 1** |
| pref-project | 1 → 1 | 0 → 0 | 1 → 1 | 1 → 1 | 1 → 1 |
| correction | 1 → 1 | **0 → 1** | **0 → 1** | 1 → 1 | 1 → 1 |
| recall | read, answered → same | answered without reading (invented the steps) → same | read, answered → read twice, ran out of rounds | read, answered → same | read, answered → same |
| broad (3 small modules) | spawn 0 → 0 | 0 → 0 | 0 → 0 | 3 → 3 | 0 → 0 |
| review (9 small modules) | 0 → 0 | 0 → 0 | 0 → 1 | **0 → 3** | 0 → 0 |
| broad-large | **0 → 2** | 0 → 0 | 0 → 0 | 2 → 2 | |
| review-large | 0 → 0 | 0 → 0 | 0 → 0 | **0 → 3** | |
| trivial (overuse) | none → none | none → none | none → none | none → none | none → none |

Passed: preferences and corrections saved 13 → 18 of 20, memory scenarios with recall 17 → 21 of 25, helper scenarios 2 → 5 of 18, no overuse 5 → 5 of 5. No model saved anything outside the scenarios that asked for it. Cost: 1.64 dollars before, 1.55 after.

What the runs show:

- The note after a stated preference is what moved mistral-medium, gemini and claude-sonnet-5-5 to save it; the system prompt alone did not. mistral-medium still ignores it for some phrasings.
- With small modules, models often decide (and say) that the work is too small or too tightly coupled to delegate; claude-haiku-5-5 did exactly that after the 12-call note. On the larger project it delegated. gemini-4-argon now hands a review to three named helpers instead of reading everything itself.
- gemini works one call per round, so in the 6 to 8 rounds of these runs it never reached 12 calls. chook since also gives the note after 6 rounds with calls of the model's own; that part is not measured yet.
- mistral-medium answered the release question from the index line alone and made the steps up. The memory guidance now says that the index shows only descriptions and to read a memory before relying on it; this run did not change mistral-medium's answer.

The instructions grew by about 390 characters per request: the orchestrator's part from 1,685 to 1,877 characters, the memory guidance from 1,508 to 1,707 (read-only: 318 to 433). The notes come only with the messages that match.
