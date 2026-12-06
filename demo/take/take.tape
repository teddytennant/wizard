# Real-model take: composer-2.5 on the cursor provider works, gets SIGKILLed mid-turn right after its
# first edit lands, resumes with `wizard -c`, then the same conversation in each look.
#   TAKE_DIR=$PWD nix shell nixpkgs#vhs nixpkgs#ttyd nixpkgs#ffmpeg -c vhs take.tape
# Run it from this directory through run.sh (events.py logs the wall clock of each step beside it).
# Needs sudo (private mount namespace, see launch.sh), launch.sh/setup.sh/tmux.conf/rc_*.sh/passwd.fake/
# config.base.toml here, and a signed-in Cursor agent (the real model).
# VHS saves frames/; retime them to real time with ../race/retime.py (see its usage line) and keep the
# result as take/take2_1080.mp4 (1920x1080), which is what edit.sh reads by default.

Output "frames/"

Set Shell "bash"
Set FontFamily "JetBrains Mono, DejaVu Sans Mono"
Set FontSize 22
Set Width 1920
Set Height 1080
Set Padding 20
Set Framerate 30
Set TypingSpeed 40ms
Set Theme { "name": "wizard-warm", "background": "#1a1a17", "foreground": "#e9e6df", "cursor": "#e9e6df", "black": "#11110f", "red": "#e06a55", "green": "#a3b285", "yellow": "#d6b36a", "blue": "#95a3b3", "magenta": "#b59a8e", "cyan": "#9cb3a8", "white": "#94908a", "brightBlack": "#55524b", "brightRed": "#f0836b", "brightGreen": "#b8c79a", "brightBlue": "#aebccb", "brightMagenta": "#c9ada0", "brightCyan": "#b0c7bc", "brightWhite": "#f1eee6" }

# setup (hidden): ~/tally, private tmux socket, big top pane + short bottom pane
Hide
Type "export TMUX_TMPDIR=/run/user/$(id -u) COLUMNS= LINES=; clear"
Enter
Type "bash $TAKE_DIR/launch.sh && exec tmux -L demo-take attach -t take"
Enter
Sleep 3s
Show

Sleep 800ms
Type "wizard --provider cursor"
Sleep 300ms
Enter
Wait+Screen@30s /\? for shortcuts/
Sleep 1s

Type "the test fails. fix it, then add a --min-len N flag and a --json flag, with a test for each"
Sleep 300ms
# arm the kill in the bottom pane (typed, not sent), then back to the top pane
Ctrl+g
Sleep 300ms
Type "kill -9 -$WIZARD_PID"
Sleep 400ms
Ctrl+g
Sleep 400ms
Enter

# mid-turn: the first edit diff is on screen, tests have not passed yet -> SIGKILL the whole wizard
Wait+Screen@90s /(?m)^\s+● (edit|write|overwrite)\s/
Ctrl+g
Enter
Sleep 2s

# back in the top pane: the dead TUI is still painted, so clear it, then resume
Ctrl+g
Sleep 400ms
Type "clear"
Enter
Sleep 600ms
Type "wizard -c"
Sleep 300ms
Enter
Wait+Screen@30s /(?m)ctx\s*$/
Sleep 3s

Type "keep going"
Sleep 500ms
Enter
Wait+Screen@120s /✦ \w+ for/
Sleep 2s

# prove it from the outside, in the bottom pane
Ctrl+g
Sleep 300ms
Type "python -m pytest -q | tail -n 1"
Sleep 300ms
Enter
Wait+Screen@30s /passed/
Sleep 2.5s
Ctrl+g
Sleep 500ms

Type@30ms "/ui opencode"
Enter
Wait+Screen@30s /Modified Files/
Sleep 2.5s
Type@30ms "/ui codex"
Enter
Wait+Screen@30s /default · ~.tally/
Sleep 2.5s
Type@30ms "/ui claude"
Enter
Sleep 8s
Type@30ms "/ui wizard"
Enter
Sleep 4s
