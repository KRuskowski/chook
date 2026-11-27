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
- Chat mode: run `chook` without a question to have a back-and-forth conversation. The prompt shows which model you are talking to.
- Earlier input can be brought back with the Up arrow and searched with Ctrl+R, also after closing and reopening chook. Ctrl+C empties the line you are typing, Ctrl+D leaves.
- Longer messages: Alt+Enter starts a new line, or wrap the text in three quote marks (`"""`) at the start and end to paste several lines at once.
- Commands in chat start with a slash, and Tab completes them: `/help` lists them all, `/model` switches to another model mid-conversation (Tab also completes model names), `/models` lists the available models, `/system` sets standing instructions, `/clear` starts over, `/retry` asks the same question again, `/usage` shows what your key has spent, `/save` writes the conversation to a file you can open in any text editor, `/copy` puts the last answer on the clipboard, and `/exit` leaves. A mistyped command is never sent to the model by accident.
- Every conversation is saved automatically after each answer. `chook -c` picks up the most recent one where you left off, and `chook -c "follow-up question"` adds one more question to it without opening the chat. This also works after a single `chook "question"`.
- If you stop an answer with Ctrl+C, the part already written stays in the conversation, marked as stopped, so you can refer to it or ask again.
- Comes with four colour themes: the high-contrast psychotropic theme (the new default), ocean (chook's original colours), solarized, and github, a light theme for light terminals. A theme colours everything chook prints: code, headings, inline code, list bullets, quotes and the line under each answer. `chook --themes` shows them all with a small colour sample and marks the one in use.
- Pick a theme with `theme = "ocean"` in the settings file, for a single run with `chook --theme ocean`, or with the `CHOOK_THEME` environment variable.
- Bring your Neovim colour scheme along: `chook --import-theme nvim:tokyonight` (with the name of your scheme) copies its colours into a chook theme, exactly as your Neovim shows them. Themes made for Sublime Text, TextMate or bat (`.tmTheme` files) work too: put them in chook's `themes` folder or name the file directly. docs/themes.md explains the details.
- Your terminal's background colour is always kept; themes only change the colour of the text.
- Ready-to-use downloads: a single file for Linux that runs on any distribution without installing anything else, and a `chook.exe` for Windows 10 and 11. Each download includes the manual page, tab completion for bash, zsh, fish and PowerShell, and a checksum file to confirm the download is intact.
- A manual page (`man chook`) describing every option.
- The program file is about a third smaller than before.
- A README explaining what chook is, how to install it on Linux, macOS and Windows, how to connect it to your provider or your own server, and what to do when something goes wrong.
- Agent mode: `chook -a "your request"` lets the model look through the files in the current folder and change them for you, for example to fix a bug or update a document. `--root` picks another folder, and `--read-only` lets it look but never change anything.
- Every change is shown before it happens, with the removed lines in red and the added lines in green, and chook asks: yes, no, yes to everything for this session, or stop. When you say no you can add a short reason, and the model sees it and adjusts. `--yes` applies changes without asking, for when you trust the task.
- The model can only reach the folder you started in. Requests for anything outside it, such as system files or other projects, are refused. On Linux, the operating system itself also locks chook into that folder, so even a mistake inside chook cannot reach your other files. Files that usually hold passwords or keys (such as `.env` files and private keys) are hidden from the model unless you allow them with `--allow-secrets`.
- The model cannot run programs or commands on your computer, on purpose. It reads, suggests and edits; you stay in charge of running things.
- Every file the model reads or changes, and every change you decline, is recorded in a log file in chook's data folder, so you can check afterwards what happened.
- In chat, `/agent` shows whether agent mode is on and how well it is protected, and `/agent off` and `/agent on` pause and resume the model's access to the files.
- Ctrl+C stops the model at any point in agent mode. What happened up to then is kept, and `chook -c` continues from there.
- Press Ctrl+G to write your message in your own text editor. Save and close it, check the text, then press Enter to send it.
- Conversations saved by earlier versions still open and continue normally.
