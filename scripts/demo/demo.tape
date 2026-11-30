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

# chook takes the window: the tab bar on top, the chick and a chicken
# fact, the side pane, the input box, the status line and the hint bar.
Sleep 300ms
Type "chook"
Sleep 200ms
Enter
Wait+Screen@60s /Ask anything/
Sleep 1.8s

# The / menu: every command with a line on what it does, narrowed as
# you type; Tab fills in /model and the menu lists the models.
Type "/"
Sleep 1.6s
Type "mo"
Sleep 1.4s
Tab
Sleep 2.2s
Escape
Sleep 300ms
Ctrl+U
Sleep 400ms

# A job of several steps: the task list ticks off while chook runs the
# tests, reads, fixes and runs them again. What is typed meanwhile is
# queued and reaches the model after its current step.
Type "the egg tests fail, fix them please"
Sleep 300ms
Enter
Sleep 1.4s
Type "and keep the answer short"
Sleep 300ms
Enter
Wait+Screen@30s /4\/4 pass\./
Sleep 2.6s

# A helper hatches in its own copy of the project, claims the README on
# the team board and asks the lead a question.
Type "hatch a helper to write the usage docs"
Sleep 300ms
Enter
Wait+Screen@30s /hatched/
Sleep 1.2s

# The Agents tab lists it with what it does; Enter watches it work.
Alt+"2"
Sleep 2.6s
Enter
Wait+Screen@30s /Nothing open\./
Sleep 2s

# Back to the lead, which reports what the helper did.
Escape
Wait+Screen@30s /#2 decision/
Sleep 2.4s

# The Workspaces tab: the helper's copy, its size and its changes.
Alt+"4"
Sleep 3.2s
Escape
Sleep 1.5s
