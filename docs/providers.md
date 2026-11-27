# Providers

chook talks to any server that speaks the OpenAI chat API (`/chat/completions`, optionally `/models`). A *provider* is such a server plus a key, the way the key is sent, and a default model.

```sh
chook --providers        # what is set up, which keys exist, what a plain `chook` would use
chook -p groq "hi"       # pick a provider for one call
chook -p groq -l         # list its models
```

## Which provider is used

1. `-p NAME` on the command line
2. else the environment variable `CHOOK_PROVIDER`
3. else `default = "NAME"` in the config file
4. else the first built-in provider with a key (its key variable is set, or a key was stored with `chook --login`), in the order of the table below

`--url URL` (or `CHOOK_URL`) skips all of this and sends the key from `CHOOK_API_KEY` as a Bearer token. Handy for a quick test:

```sh
CHOOK_API_KEY=... chook --url https://llm.example.com/v1 -m some-model "hi"
```

`chook --providers` marks the provider in use with `*` and says which of these rules picked it.

## Logging in

The quickest way to set up a key: let chook ask for it and keep it.

```sh
chook --login              # pick a provider from a list
chook --login mistral      # or name it
chook --logout mistral     # forget the stored key again
```

`chook --login` lists the built-in providers and those in your config file, plus "another OpenAI-compatible server", which asks for the server's base URL and a short name (lowercase letters, digits, `-` and `_`) and adds a `[providers.<name>]` section to the config file. Naming a provider chook does not know (`chook --login work`) offers the same.

The key is typed without being shown. It is never accepted on the command line, never logged, and never written into the config file. chook tries it right away with `GET <url>/models`, which costs nothing:

- the provider accepts it: the key is stored;
- the provider refuses it (HTTP 401 or 403): chook says so and offers to type it again;
- the provider has no model list (HTTP 404): the key is stored with a note, and the first question shows whether it works;
- the server cannot be reached, or answers with another error: chook explains and asks whether to store the key anyway.

For a provider without a default model, chook asks for one (Enter skips) and writes it to the config file. Finally it offers to make the provider the default (`default = "<name>"`). Changes to the config file keep its comments and layout; if there is no config file yet, it is created from the commented template (`chook --init-config`).

In the chat, `/login [provider]` (also `/api`) does the same, with the provider list in the chat's own picker (type to filter, Enter to choose, Escape to cancel), and then continues the conversation with that provider and key; `/logout [provider]` removes a stored key after asking.

### Where the key is kept

| System | Place |
|---|---|
| Windows | Windows Credential Manager (service `chook`, account = provider name) |
| macOS | the login Keychain (service `chook`, account = provider name) |
| Linux with a running Secret Service (GNOME Keyring, KWallet with its Secret Service, KeePassXC) | that keyring (attributes `service` = `chook`, `username` = provider name) |
| Linux without one | the file `keys/<provider>` next to the config file, e.g. `~/.config/chook/keys/mistral`, readable only by you (folder 0700, file 0600) |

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
| `anthropic` | `ANTHROPIC_API_KEY` | `claude-haiku-5-5` | `https://api.anthropic.com/v1` | [OpenAI SDK compatibility](https://platform.claude.com/docs/en/api/openai-sdk), [models](https://platform.claude.com/docs/en/about-claude/models/overview) |
| `gemini` | `GEMINI_API_KEY` | `gemini-flash-latest` | `https://generativelanguage.googleapis.com/v1beta/openai` | [OpenAI compatibility](https://ai.google.dev/gemini-api/docs/openai), [models](https://ai.google.dev/gemini-api/docs/models) |
| `mistral` | `MISTRAL_API_KEY` | `mistral-small-latest` | `https://api.mistral.ai/v1` | [models](https://docs.mistral.ai/models/overview) |
| `deepseek` | `DEEPSEEK_API_KEY` | `deepseek-flash` | `https://api.deepseek.com` | [quick start](https://api-docs.deepseek.com/), [pricing](https://api-docs.deepseek.com/quick_start/pricing) |
| `groq` | `GROQ_API_KEY` | `openai/gpt-oss-120b` | `https://api.groq.com/openai/v1` | [OpenAI compatibility](https://console.groq.com/docs/openai), [models](https://console.groq.com/docs/models) |
| `xai` | `XAI_API_KEY` | `grok-4.3` | `https://api.x.ai/v1` | [overview](https://docs.x.ai/docs/overview), [models](https://docs.x.ai/docs/models) |
| `openrouter` | `OPENROUTER_API_KEY` | none, use `-m` | `https://openrouter.ai/api/v1` | [quick start](https://openrouter.ai/docs/quickstart) |
| `together` | `TOGETHER_API_KEY` | none, use `-m` | `https://api.together.ai/v1` | [OpenAI compatibility](https://docs.together.ai/docs/openai-api-compatibility) |
| `ollama` | none | none, use `-m` | `http://localhost:11434/v1` | [OpenAI compatibility](https://docs.ollama.com/api/openai-compatibility) |

All of them take the key as `Authorization: Bearer <key>`. Default models are cheap, current models, preferably an alias the provider moves forward itself (`gemini-flash-latest`, `mistral-small-latest`). Models change often: `chook -p NAME -l` shows what your key can use today, and the config file can change the default (see below).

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
| `url` | Base URL, usually ending in `/v1`. chook appends `/chat/completions` and `/models`. |
| `model` | Default model; `-m` overrides it. |
| `system` | System prompt for this provider. |
| `auth` | How the key is sent, see below. Default: `"bearer"`. |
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
