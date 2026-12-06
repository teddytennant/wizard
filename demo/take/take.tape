# Real-model take: Claude Opus 5.5 through the claude-code provider, one pane. 1600x900.
#   run.sh records it (events.py logs the wall clock of each step); then retime the frames to real time:
#   python3 ../race/retime.py frames take_1600.mp4 table.json 30 1600 900
# Needs sudo (launch.sh), a signed-in `claude` (CLAUDE_CONFIG_DIR is passed to it), and the claude-code provider in config.toml.

Output "frames/"

Set Shell "bash"
Set FontFamily "JetBrains Mono, DejaVu Sans Mono"
Set FontSize 22
Set Width 1600
Set Height 900
Set Padding 20
Set Framerate 30
Set TypingSpeed 50ms
Set Theme { "name": "wizard-warm", "background": "#1a1a17", "foreground": "#e9e6df", "cursor": "#e9e6df", "black": "#11110f", "red": "#e06a55", "green": "#a3b285", "yellow": "#d6b36a", "blue": "#95a3b3", "magenta": "#b59a8e", "cyan": "#9cb3a8", "white": "#94908a", "brightBlack": "#55524b", "brightRed": "#f0836b", "brightGreen": "#b8c79a", "brightYellow": "#e8c98a", "brightBlue": "#aebccb", "brightMagenta": "#c9ada0", "brightCyan": "#b0c7bc", "brightWhite": "#f1eee6" }

Hide
Type "export TMUX_TMPDIR=/run/user/$(id -u) COLUMNS= LINES=; clear"
Enter
Type "bash $TAKE_DIR/launch.sh && exec tmux -L demo-take attach -t take"
Enter
Sleep 3s
Show

Sleep 1s
Type "wizard"
Sleep 300ms
Enter
Wait+Screen@30s /\? for shortcuts/
Sleep 1s

Type "the test fails. find out why and fix it"
Sleep 500ms
Enter
Wait+Screen@180s /✦ \w+ for/
Sleep 2s

Type "/ui codex"
Sleep 300ms
Enter
Wait+Screen@30s /default · ~.tally/
Sleep 2.5s

Type "/ui wizard"
Sleep 300ms
Enter
Wait+Screen@30s /⎇ main/
Sleep 2s
