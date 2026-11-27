# Changelog

## Unreleased

- Ask a question straight from the terminal: `chook "your question"`. The answer appears as it is written, with headings, lists, bold text and colour-highlighted code.
- Works with any service that speaks the OpenAI interface. Ready-made settings for OpenAI, Anthropic (Claude), Google Gemini, Mistral, DeepSeek, Groq, xAI (Grok), OpenRouter, Together AI and a local Ollama: set the service's key and start asking. Most come with an inexpensive, current model as the default. Anything else, including company gateways, Google Vertex AI and servers on your own machine, can be added in the settings file; docs/providers.md has a ready-to-copy example for each.
- `chook --providers` shows a tidy table of all services, which ones have a key, and which one chook will use and why (chosen on the command line, by an environment variable, in the settings file, or picked automatically). If nothing is set up yet, it explains the first step. Keys kept in a password manager are not unlocked just to show this list.
- Mistakes in the settings file are pointed out precisely, with the line and the section, and a suggestion when something looks like a typo (for example "modle" instead of "model", or "opeani" instead of "openai").
- Services that expect the key in a special header or in the web address (such as Google Vertex AI) are supported alongside the usual kind.
- The settings file can be placed anywhere by setting `CHOOK_CONFIG` to its path.
- Keys can live in an environment variable, a file, the settings file, or come from a password manager command, so they never have to be typed on the command line.
- Text can be piped in, for example `git diff | chook "review this"`.
- After each answer, a short line shows the model, the number of words processed (tokens), what the answer cost, and how much of your budget is used.
- Ctrl+C stops an answer without closing the terminal.
- Clear messages for the common problems: wrong key, budget used up, unknown model, service unreachable.
