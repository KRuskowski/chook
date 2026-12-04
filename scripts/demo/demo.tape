# chook in action: the README's demo GIF. Recorded by record.sh, which
# starts the mock model server and builds the demo world first; this tape
# only types. The terminal is 117 columns by 34 rows; chook takes it all
# (the full-screen look), so vhs's Wait+Screen sees what is on show.
# vhs wants the key after Alt quoted (Alt+"2"). The side pane (helpers,
# tasks, memory, context, cost) is open from the start (setup.sh).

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
# A first run, unseen, sets up chook's memory for the project, so the
# visible start is quick also on a busy disk.
Type "chook --output json hello > /dev/null 2>&1; clear"
Enter
Wait+Screen@90s /(?m)^\$\s*$/
Show

# chook takes the window: the tab bar on top, the start header (version,
# provider, model, folder and a few aligned rows), the side pane, the
# input box, the status line and the hint bar.
Sleep 300ms
Type "chook"
Sleep 200ms
Enter
Wait+Screen@60s /Ask anything/
Sleep 2.6s

# A job of several steps: the task list ticks off while chook runs the
# tests, reads, fixes and runs them again. What is typed meanwhile is
# queued and reaches the model after its current step; both messages
# stand out with the accent mark and a tinted band.
Type "the egg tests fail, fix them please"
Sleep 300ms
Enter
Sleep 1.4s
Type "and keep the answer short"
Sleep 300ms
Enter
Wait+Screen@30s /4\/4 pass\./
Sleep 2.4s

# A helper hatches in its own copy of the project. Its row under the
# status line says what it was asked to do and what it does right now:
# it asks the lead a question, reads, writes, and finishes.
Type "hatch a helper to write the usage docs"
Sleep 300ms
Enter
Wait+Screen@30s /#2 decision/
Sleep 1.6s

# chook answers a question about itself from its own documentation
# (the chook_help tool). Meanwhile the finished helper's row leaves the
# list under the box after ten seconds.
Type "how do I add a folder to this project?"
Sleep 300ms
Enter
Wait+Screen@30s /then start with/
Sleep 7s

# The Agents tab still lists the finished helper with its changes.
Alt+"2"
Sleep 2.6s
Escape
Sleep 1s
