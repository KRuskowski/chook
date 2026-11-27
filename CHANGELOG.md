# Changelog

## Unreleased

- Ask a question straight from the terminal: `chook "your question"`. The answer appears as it is written, with headings, lists, bold text and colour-highlighted code.
- Works with any service that speaks the OpenAI interface. Ready-made settings for OpenAI, Anthropic, Google Gemini, Mistral, OpenRouter and a local Ollama; anything else can be added in the settings file.
- Keys can live in an environment variable, a file, the settings file, or come from a password manager command, so they never have to be typed on the command line.
- Text can be piped in, for example `git diff | chook "review this"`.
- After each answer, a short line shows the model, the number of words processed (tokens), what the answer cost, and how much of your budget is used.
- Ctrl+C stops an answer without closing the terminal.
- Clear messages for the common problems: wrong key, budget used up, unknown model, service unreachable.
- Ready-to-use downloads: a single file for Linux that runs on any distribution without installing anything else, and a `chook.exe` for Windows 10 and 11. Each download includes the manual page, tab completion for bash, zsh, fish and PowerShell, and a checksum file to confirm the download is intact.
- A manual page (`man chook`) describing every option.
- The program file is about a third smaller than before.
- A README explaining what chook is, how to install it on Linux, macOS and Windows, how to connect it to your provider or your own server, and what to do when something goes wrong.
