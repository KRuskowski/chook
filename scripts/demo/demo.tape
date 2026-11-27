# chook in action: the README's demo GIF. Recorded by record.sh, which
# starts the mock model server and builds the demo world first; this tape
# only types.

Output demo.gif

Set Shell bash
Set FontFamily "Fira Code"
Set FontSize 16
Set Width 1120
Set Height 720
Set Padding 18
Set Framerate 25
Set TypingSpeed 40ms
Set CursorBlink false
Set WindowBar Colorful
Set WindowBarSize 36
Set BorderRadius 10
Set Margin 18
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

# The chick hatches.
Sleep 500ms
Type "chook"
Sleep 400ms
Enter
Sleep 1.8s

# A question: the spinner pecks, then the answer streams in.
Type "how do I read a file line by line in rust?"
Sleep 500ms
Enter
Sleep 8s

# Another model, picked from the provider's list.
Type "/model"
Sleep 300ms
Enter
Sleep 1.4s
Type "mis"
Sleep 900ms
Enter
Sleep 1.6s

# The file tools: read, then change. In the default mode (auto-edit)
# changes inside the folder apply right away, each one shown as a diff.
Type "the test in tests/test_coop.py fails, please fix it"
Sleep 400ms
Enter
Sleep 7s

# Helpers ("chicks") work in parallel, each in its own clone, while the
# chat stays free. Starting them asks first: `s` allows it for the rest of
# the session. Their changes are merged only after a yes.
Type "hatch two chicks: a README usage section, and reject end < start"
Sleep 400ms
Enter
Sleep 3s
Type "s"
Sleep 300ms
Enter
Sleep 6.5s
Type "merge them"
Sleep 400ms
Enter
Sleep 4.5s
Type "y"
Sleep 300ms
Enter
Sleep 2.5s
Type "y"
Sleep 300ms
Enter
Sleep 4s

# A parting chicken fact.
Type "/cluck"
Sleep 300ms
Enter
Sleep 3.5s
