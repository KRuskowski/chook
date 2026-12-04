# Providers

chook talks to any server that speaks the OpenAI chat API (`/chat/completions`, optionally `/models`), and to the Claude API in its own protocol (see [Claude (native)](#claude-native)). A *provider* is such a server plus a key, the way the key is sent, and a default model.

```sh
chook --providers        # what is set up, which keys exist, what a plain `chook` would use
chook -p groq "hi"       # pick a provider for one call
chook -p groq -l         # list its models
```

## Which provider is used

1. `-p NAME` on the command line
2. else the environment variable `CHOOK_PROVIDER`
3. else, for a continued conversation (`-c`, `--resume`), the provider it was saved with
4. else the provider you chose last in a session (see [The provider and model you chose last](#the-provider-and-model-you-chose-last))
5. else `default = "NAME"` in the config file
6. else the first provider with a key (its key variable is set, a key was stored with `chook --login`, or its section names a `key_file` that is there or a `key_cmd`): the built-in ones in the order of the table below, then those of the config file by name
7. else the first provider of the config file that needs no key (`auth = "none"`, a local server)
8. else, when the config file has exactly one provider section, that one: chook then says exactly what its key lacks (that `chook --login NAME` stores one, or which key file it cannot read) instead of "no provider is set up"

`--url URL` (or `CHOOK_URL`) skips all of this and sends the key from `CHOOK_API_KEY` as a Bearer token. Handy for a quick test:

```sh
CHOOK_API_KEY=... chook --url https://llm.example.com/v1 -m some-model "hi"
```

`chook --providers` marks the provider in use with `*` and says which of these rules picked it (rules 1, 2 and 5 to 8; it does not look at conversations or at your last choice).

On Windows the sandboxed chook (see [windows.md](windows.md#the-sandbox-appcontainer)) cannot read the Credential Manager or key files. It uses the provider the chook outside chose with them, and the key that one handed over.

### "no provider is set up"

chook says this when none of the rules above found a provider. The message says which config file it read, or that there is none at the place it looked, and, when the file has providers, why each one cannot be used, for example:

```
error: no provider is set up. The config file ~\AppData\Roaming\chook\config.toml has providers, but none can be used here:
  home: key_file ~\keys\home not found
  work: no key; `chook --login work` stores one
Run `chook --login home` to store its key, or choose one with `chook config set default home`; `chook --providers` shows every provider
```

What to check:

- **The config file is not the one you edited.** The message and `chook --providers` (last line, `config:`) name the file chook reads: `CHOOK_CONFIG` if it is set, otherwise `~/.config/chook/config.toml` on Linux, `~/Library/Application Support/chook/config.toml` on macOS and `%APPDATA%\chook\config.toml` on Windows. The desktop app reads and writes the same file, through chook.
- **The key is somewhere chook does not look.** `chook --providers` shows for each provider where its key comes from, or why there is none (`✗ $WORK_KEY (not set)`, `✗ ~/keys/home (file not found)`). A variable set in one terminal is not set in another one, nor for the desktop app started from the Start menu or the desktop; `chook --login NAME` stores the key so that every chook finds it.
- **Several providers, none of them the default.** `chook config set default NAME` (or the circle next to the provider in the desktop app's Settings › Providers) makes one the default; it is then used, and if its key is missing the message says so for that provider.
- **chook 0.2.9 and earlier on Windows**: a provider set up with `chook --login` or the desktop app's Settings, without making it the default, gave this message although `chook --providers` showed it with a key: the sandboxed chook looked for a key itself and found none. Update chook, or make the provider the default (`chook config set default NAME`), or pass `-p NAME`.

### The provider and model you chose last

When you pick a model in a session (the model picker, `/model`, `/login`, or the desktop app's model list, also a model of another provider), chook remembers the provider, the model and, if you picked one, the effort level, and the next session starts with them: a new chat, `chook "question"`, `chook serve` and the desktop app alike. They are kept in `choice.json` in chook's data folder; the config file is not changed. What a session starts with, from the most binding to the least:

1. `-p`, `--url`, `CHOOK_PROVIDER` and `-m` on the command line (they are not remembered);
2. for a continued conversation, the provider and model it was saved with;
3. a project's `model` (see [projects.md](projects.md));
4. the provider and model you chose last (for `-p NAME`, the model you chose last with that provider);
5. `default` and the provider's `model` in the config file;
6. a model chosen from the provider's list (see [The model chook chooses](#the-model-chook-chooses)).

Your settings win again as soon as you change them: after `default` changes (by hand, `chook config set default NAME` or Settings in the desktop app) a new session starts with the new default, and after a provider's `model` changes, with that model. A provider you chose that is no longer in the settings (or has no key now) is passed over with a note, and so is a model the provider no longer lists: chook then uses the provider's model from the settings, or chooses one from its list, and says so. `chook config show` says what new sessions start with (`chosen last: ...`).

## Logging in

The quickest way to set up a key: let chook ask for it and keep it.

```sh
chook --login              # pick a provider from a list
chook --login mistral      # or name it
chook --logout mistral     # forget the stored key again
```

`chook --login` lists the built-in providers and those in your config file, plus "another OpenAI-compatible server", which asks for the server's base URL and a short name (letters, digits, `-` and `_`, starting with a letter or a digit, at most 40 characters; capital letters are fine, e.g. `work` or `OpenAI-Test`) and adds a `[providers.<name>]` section to the config file. A base URL without a path (`http://localhost:8080`) gets `/v1` when the server lists its models only there. Naming a provider chook does not know (`chook --login work`) offers the same.

The key is typed without being shown. It is never accepted on the command line, never logged, and never written into the config file. chook tries it right away with `GET <url>/models`, which costs nothing:

- the provider accepts it: the key is stored;
- the provider refuses it (HTTP 401 or 403): chook says so and offers to type it again;
- the provider has no model list (HTTP 404): the key is stored with a note, and the first question shows whether it works;
- the server cannot be reached, or answers with another error: chook explains and asks whether to store the key anyway.

For a provider without a default model, chook asks for one (Enter skips) and writes it to the config file. A provider left without one still works: an interactive session, `chook serve` and the desktop app choose a chat model from its list when they start and say which one (and how to keep it with `chook config set providers.NAME.model MODEL`); only a question on the command line needs `-m` then. Which one, and how to steer it, is in [The model chook chooses](#the-model-chook-chooses). Finally it offers to make the provider the default (`default = "<name>"`). Changes to the config file keep its comments and layout; if there is no config file yet, it is created from the commented template (`chook --init-config`).

Without a terminal, `chook config login <provider>` takes the key on stdin and does the same without asking (add `--url` for a new server, `--model`, `--default`, `--json` for a report of what happened); the desktop app's Settings use it (see [usage.md](usage.md#settings-from-the-shell-chook-config)).

In the chat, `/login [provider]` (also `/api`) does the same, with the provider list in the chat's own picker (type to filter, Enter to choose, Escape to cancel), and then continues the conversation with that provider and key; `/logout [provider]` removes a stored key after asking.

### The model chook chooses

When a provider has no default model, chook chooses one from the provider's model list. The same model is the one marked *recommended* in the desktop app (on the start screen and in Settings, where it comes first), in `model/list` and in `chook config models --json`. The order:

1. Only models to chat with: models for embeddings, speech, pictures, video or moderation are never chosen.
2. Your own preference first: `prefer` in the `[models]` section of the config file lists names, most wanted first, with `*` as a wildcard. The first entry that matches a model of the list wins; when it matches several, the order below decides among them.

   ```toml
   [models]
   prefer = ["gemini", "claude-sonnet*", "gpt-*-mini"]
   ```

3. Otherwise by kind:
   1. well-known general models of the standard tier: fast, able and not expensive (`gemini`, Gemini Flash, Claude Sonnet, GPT mini, o4-mini);
   2. frontier models (Claude Opus, Gemini Pro, GPT-5, o3);
   3. other models of the standard tier (gpt-oss, Llama, Mistral);
   4. models chook knows nothing about;
   5. last, light models and those made for one kind of work (names with `lite`, `nano`, `tiny`, `vision` or `ocr`; Claude Haiku, Mistral Small).
4. Among equals: a name without a version number before versioned ones (an alias such as `gemini` that the provider keeps pointing at its current model), a name without a date before a dated snapshot, the newest version of a family (`gemini-3.7-flash` before `gemini-3.5-flash`), and then the model the provider lists first.

The tiers are chook's built-in table, corrected or extended by `[models."NAME"]` sections (see [effort.md](effort.md)). To stop guessing altogether, give the provider a default model: `chook config set providers.NAME.model MODEL`, or choose it in Settings › Providers.

### Where the key is kept

| System | Place |
|---|---|
| Windows | Windows Credential Manager (service `chook`, account = provider name) |
| macOS | the login Keychain (service `chook`, account = provider name) |
| Linux with a running Secret Service (GNOME Keyring, KWallet with its Secret Service, KeePassXC) | that keyring (attributes `service` = `chook`, `username` = provider name) |
| Linux without one | the file `keys/<provider>` next to the config file, e.g. `~/.config/chook/keys/mistral`, readable only by you (folder 0700, file 0600) |

For a provider name with capital letters, chook writes each capital as `+` and the letter in lowercase, both in the keyring and in the file name: the key of `OpenAI-Test` is kept as `+open+a+i-+test`, so `Work` and `work` never share a key, also where the system ignores case in names (Windows, macOS). Names in lowercase are used as they are. The same name rule applies in `chook --login`, `chook config login NAME` and the desktop app's Settings › Providers.

On Linux chook only uses a Secret Service that is already running. It asks the session bus whether `org.freedesktop.secrets` has an owner, which never starts anything; it does not let D-Bus start a keyring for it, because that can open a "create a new wallet" window in the middle of your desktop. chook says where it put the key. A key stored in a file is found later even when a keyring runs by then.

The `key_store` setting at the top of the config file chooses explicitly:

```toml
# "auto" (the default): the system keyring if one is available, else a file.
# "keyring": only the system keyring (on Linux it must be running).
# "file": only the key file, never the keyring.
key_store = "file"
```

A stored key comes last: `key`, `key_env`, `key_file` and `key_cmd` win over it, so existing setups behave exactly as before. If `OPENAI_API_KEY` is set, `chook --login openai` stores the key but says that the variable is used first. `chook --providers` shows stored keys as `✓ stored (keyring)` or `✓ stored (file)`, without unlocking the keyring and without showing the key.

On Linux, chook locks itself into the project folder before the chat starts (see [permissions.md](permissions.md#the-sandbox)), so it can no longer write its config folder itself. `/login` then hands the key and the settings to chook's supervisor process, which keeps them as usual. `/logout` asks you to run `chook --logout` in a terminal instead. With `network = "provider"` (the default), a locked chat can only reach its own provider's port, so logging in to a server on another port works only from a new chook.

## Built-in providers

These work with no config file at all, as soon as the key variable is set (`export OPENAI_API_KEY=...`) or a key is stored with `chook --login`.

| Name | Key variable | Default model | URL | Checked against |
|---|---|---|---|---|
| `openai` | `OPENAI_API_KEY` | `gpt-6-luna` | `https://api.openai.com/v1` | [models](https://developers.openai.com/api/docs/models) |
| `anthropic` | `ANTHROPIC_API_KEY` | `claude-opus-5-5` | `https://api.anthropic.com` (Claude protocol) | [Messages API](https://platform.claude.com/docs/en/api/messages/create), [models](https://platform.claude.com/docs/en/about-claude/models/overview) |
| `gemini` | `GEMINI_API_KEY` | `gemini-flash-latest` | `https://generativelanguage.googleapis.com/v1beta/openai` | [OpenAI compatibility](https://ai.google.dev/gemini-api/docs/openai), [models](https://ai.google.dev/gemini-api/docs/models) |
| `mistral` | `MISTRAL_API_KEY` | `mistral-small-latest` | `https://api.mistral.ai/v1` | [models](https://docs.mistral.ai/models/overview) |
| `deepseek` | `DEEPSEEK_API_KEY` | `deepseek-flash` | `https://api.deepseek.com` | [quick start](https://api-docs.deepseek.com/), [pricing](https://api-docs.deepseek.com/quick_start/pricing) |
| `groq` | `GROQ_API_KEY` | `openai/gpt-oss-120b` | `https://api.groq.com/openai/v1` | [OpenAI compatibility](https://console.groq.com/docs/openai), [models](https://console.groq.com/docs/models) |
| `xai` | `XAI_API_KEY` | `grok-4.3` | `https://api.x.ai/v1` | [overview](https://docs.x.ai/docs/overview), [models](https://docs.x.ai/docs/models) |
| `openrouter` | `OPENROUTER_API_KEY` | none, use `-m` | `https://openrouter.ai/api/v1` | [quick start](https://openrouter.ai/docs/quickstart) |
| `together` | `TOGETHER_API_KEY` | none, use `-m` | `https://api.together.ai/v1` | [OpenAI compatibility](https://docs.together.ai/docs/openai-api-compatibility) |
| `ollama` | none | none, use `-m` | `http://localhost:11434/v1` | [OpenAI compatibility](https://docs.ollama.com/api/openai-compatibility) |

All of them except `anthropic` take the key as `Authorization: Bearer <key>`; `anthropic` sends it as `x-api-key`, see [Claude (native)](#claude-native). Default models are cheap, current models, preferably an alias the provider moves forward itself (`gemini-flash-latest`, `mistral-small-latest`). Models change often: `chook -p NAME -l` shows what your key can use today, and the config file can change the default (see below).

## The config file

Location: `~/.config/chook/config.toml` on Linux (the platform's config directory elsewhere), or whatever `CHOOK_CONFIG` points to. `chook --providers` prints the path; `chook --init-config` writes a commented starting point.

A section named like a built-in provider changes only the fields you write. Any other name defines a new provider, which then needs a `url`.

```toml
# Used when you don't pass -p.
default = "mistral"

# System prompt for every provider (a provider's own `system` wins).
system = "Answer briefly."

[providers.mistral]
model = "mistral-medium-latest"
key_file = "~/.config/chook/mistral-key"
```

Fields of a provider section:

| Field | Meaning |
|---|---|
| `url` | Base URL, usually ending in `/v1`. chook appends `/chat/completions` and `/models` (with `protocol = "anthropic"`: the root URL, to which chook appends `/v1/messages` and `/v1/models`). |
| `protocol` | `"openai"` (default) or `"anthropic"` for the Claude Messages API. |
| `model` | Default model; `-m` overrides it. |
| `system` | System prompt for this provider. |
| `auth` | How the key is sent, see below. Default: `"bearer"`, or `{ header = "x-api-key" }` with `protocol = "anthropic"`. |
| `headers` | Extra HTTP headers for every request, e.g. `headers = { "anthropic-beta" = "oauth-2025-04-20" }`. The values are treated as secrets: chook never prints them. |
| `key_env` | Name of an environment variable holding the key. |
| `key_file` | File containing the key (`~/` works). Surrounding whitespace is ignored. |
| `key_cmd` | Command that prints the key, e.g. a password manager. Runs only when a request is made, never for `--providers`. |
| `key` | The key itself. Works, but a file or a command keeps it out of the config. |

If several key fields are set, the first that delivers wins, in the order `key`, `key_env`, `key_file`, `key_cmd` (a `key_file` that does not exist falls through to `key_cmd`), and then a key stored with `chook --login`. Setting any key field in a built-in provider's section replaces its key variable.

### How the key is sent (`auth`)

| `auth` | Sends |
|---|---|
| `"bearer"` (default) | `Authorization: Bearer <key>` |
| `{ header = "x-api-key" }` | `x-api-key: <key>` (any header name) |
| `{ query = "key" }` | `?key=<key>` on every URL |
| `"none"` | nothing, for local servers |

Mistakes are reported with the file, line and section, for example ``line 5, in [providers.work]: unknown field `modle`; did you mean `model`?``. A section like `[providers.opeani]` without a `url` gets the hint `did you mean [providers.openai]?`.

## Examples

### Built-in providers with the key elsewhere

```toml
[providers.openai]
key_cmd = "pass show api/openai"          # any password manager CLI
model = "gpt-6.1-terra"

[providers.anthropic]
key_file = "~/.config/chook/anthropic-key"

[providers.gemini]
key_cmd = "secret-tool lookup service gemini"
model = "gemini-3.5-flash-lite"           # pin a model instead of the alias

[providers.deepseek]
key_env = "MY_DEEPSEEK_KEY"               # a different variable name

[providers.openrouter]
model = "~openai/gpt-sol-latest"          # aggregators have no default model

[providers.together]
model = "openai/gpt-oss-120b"
```

## Claude (native)

The built-in `anthropic` provider talks to the Claude API in its own protocol, the [Messages API](https://platform.claude.com/docs/en/api/messages/create), not through an OpenAI compatibility layer. That gives chook what the compatibility layer leaves out: prompt caching, the model's thinking carried from one turn to the next, effort, and clear messages when the model declines a request.

### An API key from the Claude Console

1. Sign in at [platform.claude.com](https://platform.claude.com) (the Claude Console) and create a key under [Settings → API keys](https://platform.claude.com/settings/keys). The Console is a separate account with its own billing: buy credits under Billing before the first question.
2. Give the key to chook, either way:

```sh
chook --login anthropic                # typed once, kept in the system keyring
export ANTHROPIC_API_KEY=sk-ant-...    # or the usual variable
```

3. `chook -p anthropic "hi"`. The default model is `claude-opus-5-5`; `chook -p anthropic -l` lists the models your key can use, and `/model` in the chat picks one.

**A Claude.ai subscription (Pro, Max, Team) cannot be used.** Those plans do not include API usage, and Anthropic's terms do not allow third-party tools such as chook to sign in with a Claude.ai account or to use its credentials; see Anthropic's [legal and compliance page](https://code.claude.com/docs/en/legal-and-compliance) ("Authentication and credential use"). chook never reads the credentials of Claude Code or claude.ai. Use a Console API key, or the `ant` sign-in below, which is a Console sign-in as well.

### Signing in with the `ant` CLI instead of a key

Anthropic's command line tool [`ant`](https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart) can sign in to a Console organization without creating a key: run `ant auth login` once in your own terminal. chook then asks `ant` for a short-lived access token whenever it starts. Such a token goes in the `Authorization` header together with the beta flag Anthropic requires for it:

```toml
[providers.anthropic]
auth = "bearer"
key_cmd = "ant auth print-credentials --access-token"
headers = { "anthropic-beta" = "oauth-2025-04-20" }
```

Usage is billed to the Console organization you chose when signing in. When the token runs out during a long chat, chook runs `key_cmd` again for a fresh one; in a session that works with your files on Linux, chook has locked itself down and cannot start programs any more, so it says so, and a new `chook -c` continues the conversation. Setting `key_cmd` in the `[providers.anthropic]` section replaces the `ANTHROPIC_API_KEY` variable for this provider, so a key in that variable is not used.

### Prompt caching

Every question in a conversation sends the whole conversation again. The Claude API can keep the start of a request it has seen in the last few minutes and charge a fraction of the price for it the next time: for Claude Opus 5.5, cached input costs $0.20 instead of $4 per million tokens. Writing to the cache costs a little more than normal input ($5 per million tokens on Opus 5.5) and pays off from the second question on.

chook marks two places for the cache: the end of the system prompt (with the file tools in front of it, which never change during a conversation) and the end of the conversation so far, so each question reuses everything before it. It keeps the tools and the system prompt byte for byte the same between questions, because any change there starts the cache over. Switching the mode with Shift+Tab changes the tools offered and so starts it over once, and so does compacting a long conversation ([context.md](context.md)).

The status line shows how many tokens of the last answer came from the cache, for example `last 12840→215 · 12100 cached · 3.2s`, and so does the line after a one-shot answer. The cost shown includes cache reads and writes at their own prices, for the models chook knows the prices of (current and recent Claude models); for others no cost is shown.

### Thinking and effort

Claude thinks before it answers. chook keeps each answer's thinking exactly as it came and sends it back with the conversation, as the API requires, so the model can build on its earlier reasoning across tool calls and questions. The text of the thinking is hidden by default; `--reasoning` asks for a readable summary and shows it dimmed.

Thinking is tied to the conversation before it. When that changes (for example after switching modes, which changes the tools), the API may refuse the old thinking; chook then asks once more and lets the API leave out the thinking that no longer fits, and keeps doing so for the rest of the session.

Effort controls how thoroughly the model works and how many tokens it spends; Claude Opus 5.5 uses `medium` when nothing is set. When an effort level is set, chook sends it as `output_config.effort` (`low`, `medium`, `high`, `xhigh` or `max`). For coding and work with files, `high` or `xhigh` usually gives better results; `low` suits quick questions.

### What else is different from other providers

- `--temperature` is not sent: the Claude API version chook uses (`2026-10-21`) rejects it. chook says so when you pass it.
- When the model declines a request, chook shows the reason the API gives (for example `category: cyber`) and suggests trying another model. A reply that was cut off by the token limit (`--max-tokens`, 64000 by default) says so, and a tool call cut off that way is not run.
- `chook --usage` does not apply; the Console shows spend.

### The OpenAI-compatible route

Anthropic also offers an [OpenAI-compatible endpoint](https://platform.claude.com/docs/en/api/openai-sdk). It has none of the features above, but if you want it:

```toml
[providers.anthropic]
protocol = "openai"
url = "https://api.anthropic.com/v1"
auth = "bearer"
```

### Any OpenAI-compatible server

```toml
[providers.work]
url = "https://llm.example.com/v1"
key_env = "WORK_LLM_KEY"
model = "some-model"
```

Use it with `chook -p work`, or make it the `default`.

### A LiteLLM proxy

A [LiteLLM proxy](https://docs.litellm.ai/docs/proxy/quick_start) serves the OpenAI API under `/v1` and takes its virtual keys as Bearer tokens. chook also reads LiteLLM's budget headers: the footer after each answer shows how much of the key's budget is used, and `chook --usage` shows spend, limit and reset date.

```toml
default = "litellm"

[providers.litellm]
url = "https://litellm.example.com/v1"
key_file = "~/.config/chook/litellm-key"
model = "gpt-oss"                         # a model_name from the proxy's config
```

`chook -p litellm -l` lists the model names the proxy offers.

### Model quirks chook takes care of

Some models, or the servers in front of them, do not keep to the OpenAI interface in every case. chook handles these on its own; nothing needs to be configured.

- **gpt-oss** (OpenAI's open-weight models) sometimes writes a tool call into the text of its answer in its own "harmony" format instead of making it, for example `<|start|>assistant<|channel|>commentary to=functions.search<|message|>{"pattern": "VERSION"}<|call|>`. The server is meant to turn this into a tool call, and now and then it does not (seen with vLLM-based servers such as Vertex AI, behind LiteLLM). chook recognizes the format's tokens in the text, runs such a call as a tool call, shows the `analysis` channel as reasoning and the `final` channel as the answer, and never shows the tokens themselves. A stream that ended with neither text nor a call (the call went into the reasoning) is asked once more without streaming, where the call usually comes as text and is then recovered. chook also sends gpt-oss the reasoning behind its tool calls back with the next request (`reasoning_content` on the assistant messages of the answer in progress), as OpenAI recommends for the model; other models do not get the field.
- **Llama** models write tool calls as Python calls (`[search(pattern="VERSION", path="include")]`). Servers turn them into tool calls, but give up on some (for example when the model writes `true` instead of Python's `True`), and the call arrives as text. When an answer consists of nothing but such calls of the offered tools, alone or between Llama's `<|python_start|>` and `<|python_end|>`, chook runs them. Text that merely mentions a call (`use search(...) to find it`) stays text. Llama also sometimes goes on after a call and makes up the tool's result behind a `<|header_start|>` token; chook drops that part.
- **Llama 4** (Maverick, seen on Vertex AI behind LiteLLM) also puts a call in parentheses, `(update_tasks(tasks=[...]))`, often followed by a made-up message that repeats it behind `<|header_start|>assistant<|header_end|>`. chook runs the call in parentheses once and drops the rest. Sometimes the server turns the calls of that made-up message into real tool calls and leaves the first call as text (seen with Vertex AI directly and through LiteLLM, streamed or not): chook then runs the call from the text first and the server's calls after it, and a call the server made that repeats the text's runs only once. Before, the call in the text was shown as text and never ran, so a task list update went missing.
- Llama 4 on Vertex AI now and then gives a real tool call the name of another tool (`spawn_agent` with the arguments of `update_tasks`). This is the server's doing, not chook's: the call arrives whole, with that name, in a single piece of the stream. Measured on the same conversations, it is rare (1 of 32 real calls streamed, 0 of 34 without streaming) and no more frequent when streaming, so chook keeps streaming; such a call is refused with the names of the tools its arguments fit (see below).
- **The format of arguments.** Some models get the content of a call's arguments right and their format wrong. Llama 4 sends the task list as the text of a Python list, `{"tasks": "[{'title': 'Build', 'state': 'done'}, ...]"}`, where the tool takes a list; others send JSON text, `"true"` or `"120"` in quotes, or put all arguments inside `{"parameters": {...}}`. For every tool and every provider, chook brings such arguments into the format of the tool's schema before the call runs, and only these: a text where the schema wants a list or an object is read as JSON or as a Python list or dict (also inside a code fence); `"true"`, `"false"` and numbers in quotes become booleans and numbers where the schema wants those; a single object where a list of objects is expected becomes a list of one; and one level of `parameters`, `arguments` or `input` around arguments that fit the tool is taken off. The conversation keeps the repaired call, so the model sees the right format from then on. A dim line says it once per question (`update_tasks: fixed the arguments' format`), the session's `status` counts the repaired calls (`argument_repairs`), and with `CHOOK_TRACE` set the trace file gets each repair, before and after.
- Nothing beyond that is guessed: a missing argument or one with another name (`message` where `message_agent` takes `text`) is not renamed. Such a call is not run; the model gets a failed result with what is wrong, the tool's parameters with their types (for a list of objects also the objects' fields) and a minimal valid example, such as `Example: {"name":"<name>","text":"<text>"}`, so it can fix the call in one try. A call whose arguments are those of other tools is told which tools they fit (up to four), and chook does not pick one: Llama 4 behind a gateway sometimes gets a call with the wrong tool name, for example the task list under the name `spawn_agent`, or `{"path": "src"}` (meant for `create_dir`) under the name `wait_agents`. Such a call used to run as the wrong tool or fail with a puzzling message. Arguments the tool does not know next to ones it knows are let through, as before.
- A call recovered from text is checked against the tool's schema first. A call of a tool that does not exist, with arguments that are not valid JSON, or with arguments the tool does not have (`query` where the tool takes `pattern`) is not run; the model gets a failed result that says what is wrong and which arguments the tool takes, and chook shows a warning.
- **Tool call ids across models.** Each provider makes its own ids for tool calls, and not every provider accepts every other one's ids: Mistral's API takes only nine letters and digits (it refuses Gemini's `call_2135193814539691288` with "Tool call id was ... but must be a-z, A-Z, 0-9, with a length of 9"), and the Claude API only letters, digits, `_` and `-`. When you switch models in a conversation, chook sends ids the new model accepts, the same in the calls and in their results; the saved conversation keeps the original ids, so switching back sends them unchanged. Mistral's models are recognized by name (`mistral*`, `magistral*`, `codestral*`, `devstral*`, `ministral*`, `pixtral*`, `mixtral*`); for a model behind an alias that does not say Mistral, chook learns it from the first refusal and sends the request once more.

### Google Vertex AI, express mode

Vertex AI has an OpenAI-compatible endpoint per project. An express-mode API key must be sent as `x-goog-api-key` or as `?key=`; Vertex rejects it as a Bearer token. Replace `PROJECT` with your Google Cloud project ID.

```toml
[providers.vertex]
url = "https://aiplatform.googleapis.com/v1/projects/PROJECT/locations/global/endpoints/openapi"
auth = { header = "x-goog-api-key" }      # or: auth = { query = "key" }
key_file = "~/.config/chook/vertex-key"
model = "google/gemini-3.8-flash"
```

Model names carry the publisher prefix (`google/...`). This endpoint has no model list, so `chook -l` says so; see the [Vertex AI model list](https://cloud.google.com/vertex-ai/generative-ai/docs/learn/models) for names.

### Local servers

These need no key: use `auth = "none"`. Give a `model` or pass `-m`, and use `chook -p NAME -l` to see what the server has loaded.

```toml
# Ollama is built in; just choose a default model you have pulled.
[providers.ollama]
model = "llama3.2"

# llama.cpp: llama-server listens on port 8080 by default.
[providers.llamacpp]
url = "http://localhost:8080/v1"
auth = "none"
model = "local"                           # llama-server serves whatever it loaded

# vLLM: `vllm serve MODEL` listens on port 8000.
[providers.vllm]
url = "http://localhost:8000/v1"
auth = "none"                             # with `--api-key`, use key_env instead
model = "Qwen/Qwen3-8B"

# LM Studio's local server.
[providers.lmstudio]
url = "http://localhost:1234/v1"
auth = "none"
```

A server on another machine works the same way, with its address instead of `localhost`. Ollama's hosted service is a normal provider:

```toml
[providers.ollama-cloud]
url = "https://ollama.com/v1"
key_env = "OLLAMA_API_KEY"
model = "gpt-oss:120b"
```

## Embeddings

chook finds remembered facts by meaning with a small model on your computer (see [memory.md](memory.md#finding-facts-by-meaning)); nothing of your memory goes to a provider for that. If you prefer your provider's embeddings, say so in `[memory]`, and chook uses its OpenAI-compatible `POST /embeddings`, with the provider's address, key, headers and `key_cmd` like every other request. **The text of every fact and every recall question is then sent to that provider.**

```toml
[memory]
embeddings = { provider = "openai" }                 # the provider's embedding model
# embeddings = { provider = "litellm", model = "gemini-embedding", dimensions = 768 }
```

Three built-in providers name an embedding model, used when `model` is not given:

| Provider | Embedding model | Vector length | Checked against |
|---|---|---|---|
| `openai` | `text-embedding-3-small` | 1536, or what `dimensions` asks for | [embeddings guide](https://developers.openai.com/api/docs/guides/embeddings) |
| `gemini` | `gemini-embedding-001` | the model's own | [OpenAI compatibility](https://aistudio.google.com/docs/openai) |
| `mistral` | `mistral-embed` | 1024 | [text embeddings](https://docs.mistral.ai/inference/embeddings/text-embeddings) |

Any other provider section can name one, for example a LiteLLM proxy that serves an embedding model:

```toml
[providers.litellm]
url = "https://litellm.example.com/v1"
key_file = "~/.config/chook/litellm-key"
model = "gpt-oss"
embedding_model = "gemini-embedding"    # a model_name from the proxy's config
embedding_dimensions = 768              # sent as `dimensions`; leave out if the model has no choice
```

`dimensions` (in `[memory] embeddings`) and `embedding_dimensions` (in the provider section) ask for shorter vectors where the model supports it; 768 is plenty for a memory and keeps it small. Leave them out for a model that has a fixed length (Mistral's), or that refuses the parameter. When a locked session's network is limited to the provider's port (`[sandbox] network = "provider"`), the embeddings provider's port is allowed too. What the provider reports as the cost of embeddings is added to the session's cost.
