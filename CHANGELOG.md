# Changelog

## Unreleased

- Ask a question straight from the terminal: `chook "your question"`. The answer appears as it is written, with headings, lists, bold text and colour-highlighted code.
- Works with any service that speaks the OpenAI interface. Ready-made settings for OpenAI, Anthropic, Google Gemini, Mistral, OpenRouter and a local Ollama; anything else can be added in the settings file.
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
