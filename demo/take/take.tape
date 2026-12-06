# Real-model take: work, SIGKILL mid-turn, resume, then the same conversation in every look.
#   TAKE_DIR=$PWD nix shell nixpkgs#vhs nixpkgs#ttyd nixpkgs#ffmpeg -c vhs take.tape
# Run from this directory (frames/ lands next to it). Needs sudo (private mount namespace, see launch.sh),
# launch.sh/setup.sh/tmux.conf/rc_*.sh here, and a signed-in Cursor agent (the real model).

Output "frames/"

Set Shell "bash"
Set FontFamily "JetBrains Mono, DejaVu Sans Mono"
Set FontSize 22
Set Width 1920
Set Height 1080
Set Padding 20
Set Framerate 30
Set TypingSpeed 40ms
Set Theme { "name": "wizard-warm", "background": "#1a1a17", "foreground": "#e9e6df", "cursor": "#e9e6df", "black": "#11110f", "red": "#e06a55", "green": "#a3b285", "yellow": "#d6b36a", "blue": "#95a3b3", "magenta": "#b59a8e", "cyan": "#9cb3a8", "white": "#94908a", "brightBlack": "#55524b", "brightRed": "#f0836b", "brightGreen": "#b8c79a", "brightYellow": "#e8c98a", "brightBlue": "#aebccb", "brightMagenta": "#c9ada0", "brightCyan": "#b0c7bc", "brightWhite": "#f1eee6" }

# setup (hidden): ~/tally, private tmux socket, big top pane + short bottom pane
Hide
Type "export TMUX_TMPDIR=/run/user/$(id -u) COLUMNS= LINES=; clear"
Enter
Type "bash $TAKE_DIR/launch.sh && exec tmux -L demo-take attach -t take"
Enter
Sleep 3s
Show

Sleep 1s
Type "wizard --provider cursor"
Sleep 300ms
Enter
Wait+Screen@30s /\? for shortcuts/
Sleep 1.5s

# a real task: fix a failing test, then add features with tests and docs
Type "the test fails. fix it and run the tests. then add a --min-len N flag that skips short words, with a test, and run the tests again. then add a --json flag with a test and run the tests again. last, write a README.md with usage"
Sleep 700ms
Enter

# mid-turn, once edits are streaming: SIGKILL the whole wizard from the bottom pane
Wait+Screen@90s /(?m)^\s+\d+ \+ .*min.len/
Sleep 0.5s
Ctrl+g
Sleep 300ms
Type "kill -9 -$WIZARD_PID"
Sleep 600ms
Enter
Sleep 2.5s

# back in the top pane: the screen is left as the dead process drew it, so clear it
Ctrl+g
Sleep 500ms
Type "clear"
Enter
Sleep 800ms
Type "wizard -c"
Sleep 400ms
Enter
Wait+Screen@30s /(?m)ctx\s*$/
Sleep 4s

Type "keep going"
Sleep 600ms
Enter
Wait+Screen@120s /✦ \w+ for/
Sleep 2.5s

# prove it from the outside, in the bottom pane
Ctrl+g
Sleep 300ms
Type "python -m pytest -q | tail -n 1"
Sleep 400ms
Enter
Wait+Screen@30s /passed/
Sleep 3s
Ctrl+g
Sleep 400ms

Type@30ms "/ui codex"
Enter
Wait+Screen@30s /default · ~.tally/
Sleep 2.5s
Type@30ms "/ui opencode"
Enter
Wait+Screen@30s /ctrl\+p commands/
Sleep 5s
Type@30ms "/ui pi"
Enter
Wait+Screen@30s /composer-2\.5 •/
Sleep 2.5s
Type@30ms "/ui claude"
Enter
Sleep 9s
Type@30ms "/ui grok"
Enter
Sleep 6.5s
Type@30ms "/ui wizard"
Enter
Sleep 5s
