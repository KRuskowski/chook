# chook in action: the README's demo GIF. Recorded by record.sh, which
# starts the mock model server and builds the demo world first; this tape
# only types. The terminal is 117 columns by 34 rows.

Output demo.gif

Set Shell bash
Set FontFamily "Fira Code"
Set FontSize 14
Set Width 1150
Set Height 690
Set Padding 16
Set Framerate 20
Set TypingSpeed 24ms
Set CursorBlink false
Set WindowBar Colorful
Set WindowBarSize 32
Set BorderRadius 10
Set Margin 16
Set MarginFill "#f9cb52"
Set Theme { "name": "psychotropic", "background": "#101010", "foreground": "#f6fafa", "cursor": "#f6fafa", "selection": "#2e2e2e", "black": "#1c1c1c", "red": "#ff5454", "green": "#99da3d", "yellow": "#f9cb52", "blue": "#2188ef", "magenta": "#e061f9", "cyan": "#8cf8f7", "white": "#e4e4e4", "brightBlack": "#626262", "brightRed": "#ff7d7d", "brightGreen": "#8fcf6c", "brightYellow": "#efdb8a", "brightBlue": "#4db9f4", "brightMagenta": "#adadf3", "brightCyan": "#7fd3a5", "brightWhite": "#f6fafa" }

Hide
Type "exec /tmp/chook-demo/shell"
Enter
Sleep 600ms
Type "clear"
Enter
Sleep 400ms
Show

# The chick hatches, and leaves a chicken fact under the banner.
Sleep 400ms
Type "chook"
Sleep 300ms
Enter
Sleep 2s

# A question: the spinner pecks, then the answer streams in.
Type "how do I evaluate '2 + 3 * 4' in python without eval?"
Sleep 400ms
Enter
Sleep 5.2s

# A change in `ask` mode: chook shows the diff and waits for a yes.
Type "the divide test fails, fix it please"
Sleep 300ms
Enter
Sleep 2.3s
Type "y"
Sleep 300ms
Enter
Sleep 1.9s

# A helper ("chick") hatches in its own copy of the project. Starting it
# asks first; then it pecks away in the panel under the status line.
Type "hatch a helper called docs for a README usage section"
Sleep 300ms
Enter
Sleep 1.3s
Type "y"
Sleep 300ms
Enter
Sleep 2s

# Alt+1 watches the helper live; what is typed there goes to it, and it
# answers once it is done with its task. Esc goes back to the main chat.
# (vhs wants the digit quoted: Alt+1 does not parse.)
Alt+"1"
Sleep 1.2s
Type "add a chicken joke too"
Sleep 300ms
Enter
Sleep 5s
Escape
Sleep 900ms

# The workspace manager: the finished helper with its changes, merged
# after one look at the whole diff.
Type "/workspaces"
Sleep 200ms
Enter
Sleep 1.4s
Enter
Sleep 1.5s
Enter
Sleep 2s
Type "y"
Sleep 300ms
Enter
Sleep 1.2s

# Memory: the model saves a preference for later chats, and /memory
# finds it again (Enter on its first row, the search).
Type "remember: I like a chicken pun in every answer"
Sleep 300ms
Enter
Sleep 2.4s
Type "/memory"
Sleep 200ms
Enter
Sleep 800ms
Enter
Sleep 300ms
Type "pun"
Sleep 200ms
Enter
Sleep 2.2s
Escape
Sleep 300ms
Escape
Sleep 500ms

# A parting chicken fact.
Type "/cluck"
Sleep 200ms
Enter
Sleep 3s
