# Effort and model tiers

Many current models can think for longer before they answer. chook calls this the *effort* level: `low`, `medium`, `high`, `xhigh` or `max`. More effort usually means better answers to hard questions, and more tokens (so more cost and a longer wait).

## Choosing the effort

```sh
chook --effort high "why does this deadlock?"   # for one run (also -e)
```

```toml
effort = "medium"          # in the config file, for every provider

[providers.work]
effort = "high"            # this provider's own level wins
```

In the chat, `/model` opens the model list. ↑ and ↓ pick the model, ← and → change its effort level (only through the levels that model offers), and Enter applies both. `/model gemini-pro high` does the same in one go, and Tab completes the level.

The status line shows the level as a small meter, coloured from lime to coral:

| Level | Meter |
|---|---|
| low | `▂ low` |
| medium | `▂▄ medium` |
| high | `▂▄▆ high` |
| xhigh | `▂▄▆█ xhigh` |
| max | `▂▄▆█ max` (bold) |

When a model does not offer the level you asked for, chook uses the nearest level below it (or the lowest one the model has), and says so. A model without an effort setting gets nothing: chook sends no effort and shows no meter. With no level set anywhere, chook sends none and the provider decides.

Over the OpenAI interface, chook sends the level as `reasoning_effort`; providers that do not understand it ignore it. To Claude through its own interface (`protocol = "anthropic"`, the built-in `anthropic` service), it goes as `output_config.effort`.

## Model tiers

The `/model` list shows what chook knows about each model:

```
 ╭─ Select a model ──────────────────────────────────────────╮
 │ > type to filter models                                   │
 │     claude-haiku-5-5  light     ▂▄ medium   $0.10/$0.50   │
 │     claude-opus-5-5   frontier  ▂▄ medium   $4/$20        │
 │ ❯ ● gemini-pro        frontier  ▂▄▆ high                  │
 │     gpt-oss           std       ▂▄ medium                 │
 │     llama             std       –                         │
 ╰─ ↑↓ model · ←→ effort · Enter select · Esc cancel ────────╯
```

The `●` marks the model in use.

- the **tier**: `light` (small and quick), `std` (standard) or `frontier` (the most capable, usually the most expensive);
- the **effort** the model would use, or `–` when it has no effort setting;
- the **price** in dollars per million input and output tokens, only where it is certain (Anthropic's own prices for Claude; resellers and gateways charge differently, so other models show none).

Built in are the current Claude models, Gemini (`flash`, `flash-lite`, `pro`), GPT-5 and the o-series, gpt-oss, Llama, Mistral and Magistral. The name may carry a vendor prefix such as `anthropic/` or `openai/`.

## Teaching chook about a model

A `[models]` section in the config file adds a model or corrects what chook knows. The name is matched against the model name your provider uses, exactly or with `*` as a wildcard; an exact name wins over a wildcard. Leave out what you do not want to change.

```toml
[models."my-frontier"]
tier = "frontier"
effort = ["low", "medium", "high", "xhigh"]
price = { input = 5.0, output = 25.0 }

[models."llama*"]
effort = ["low", "high"]     # your server accepts reasoning_effort for these

[models."gemini-pro"]
effort = []                  # never send an effort to this one
```
