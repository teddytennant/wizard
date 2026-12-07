#!/usr/bin/env bash
# Startup race: wizard, Claude Code, pi, OpenCode in a 2x2 tmux grid, one Enter, measured.
#
#   race.sh setup          scratch homes, projects, fake model server (port 18795), warm-up
#   race.sh take W H FS N  one recorded take (VHS) -> work/takes/race_<H>_run<N>.mp4 + .json (ready times)
#   race.sh stop           stop the fake server we started
#
# Every agent runs in a scratch HOME ($S/h/<agent>) with a `tally` project in it, under `env -i`,
# pointed at a fake model server. No credential of the real user is read.
#
# The ready times come from race_ctl.py, which polls every pane with capture-pane every 5 ms
# from one tmux client that also sent the Enter. The video is captured through ttyd and VHS
# screenshots every 17-60 ms, so a pane appears on video 30-130 ms after its measured time.
set -u
HERE=$(dirname "$(readlink -f "$0")")
# Everything below is a variable so another box can point it at its own installs.
R=${RACE_DIR:-$HERE/work}                      # scratch: homes, frames, takes (not committed)
S=$R/s
PORT=18795
SOCK=demo-race
HOME_REAL=${HOME_REAL:-$HOME}
SAMPLE=${SAMPLE:-$HERE/../sample-project}
# The stub model server: `python3 $FAKE_SERVER PORT CTRL_DIR`, answering the OpenAI chat API and the
# Anthropic messages API with a short canned reply.
FAKE_SERVER=${FAKE_SERVER:-$HERE/stub_server.py}
WZ=${WZ:-$(command -v wizard)}
CC=${CC:-$(command -v claude)}
PI=${PI:-$(command -v pi)}
OC=${OC:-$(command -v opencode)}
FAKEKEY=sk-ant-api03-fake00000000000000000000000000000000000000
# directories holding node/pi and the rest of the system PATH, as seen from inside `env -i`
PINODE=${PINODE:-$(dirname "$(readlink -f "$PI")")}
# $S/bin holds wizard/claude/pi/opencode symlinks so the typed commands are the plain names
BASEPATH=$S/bin:$PINODE:/run/wrappers/bin:/etc/profiles/per-user/$USER/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin
AGENTS="wz cc pi oc"
declare -A CMD=([wz]=wizard [cc]=claude [pi]=pi [oc]=opencode)
declare -A LABEL=([wz]=wizard [cc]="Claude Code" [pi]=pi [oc]=OpenCode)
PS1_LIT='\[\e[92m\]demo\[\e[0m\]@workstation \[\e[32m\]~/tally\[\e[0m\]> '

T() { tmux -L $SOCK "$@"; }

# env prefix for agent $1 (wz cc pi oc); everything under env -i, USER=demo
agent_env() {
    local a=$1 H=$S/h/$1
    local base="env -i PATH=$BASEPATH TERM=tmux-256color COLORTERM=truecolor LANG=en_US.UTF-8 SHELL=/run/current-system/sw/bin/bash USER=demo LOGNAME=demo __NIXOS_SET_ENVIRONMENT_DONE=1 HOME=$H"
    case $a in
        wz) echo "$base WIZARD_HOME=$H/.wizard WIZARD_DEV_SKILLS=/nonexistent";;
        cc) echo "$base CLAUDE_CONFIG_DIR=$H/.claude ANTHROPIC_BASE_URL=http://127.0.0.1:$PORT ANTHROPIC_API_KEY=$FAKEKEY ANTHROPIC_MODEL=stub ANTHROPIC_SMALL_FAST_MODEL=stub CLAUDE_CODE_MAX_CONTEXT_TOKENS=128000 DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1";;
        pi) echo "$base PI_OFFLINE=1";;
        oc) echo "$base XDG_CONFIG_HOME=$H/.config XDG_DATA_HOME=$H/.local/share XDG_CACHE_HOME=$H/.cache XDG_STATE_HOME=$H/.local/state";;
    esac
}

mkwz() {
    mkdir -p "$1/.wizard"
    cat > "$1/.wizard/config.toml" <<EOT
model = "stub"
active_provider = "stub"

[[providers]]
name = "stub"
kind = "openai"
base_url = "http://127.0.0.1:$PORT/v1"
model = "stub"

[update]
notify = false
auto = false
EOT
}
mkcc() {
    local h=$1 p=$2 tail20
    mkdir -p "$h/.claude"
    tail20=$(printf %s "$FAKEKEY" | tail -c 20)
    cat > "$h/.claude/.claude.json" <<EOT
{"hasCompletedOnboarding": true, "lspRecommendationDisabled": true, "theme": "dark",
 "customApiKeyResponses": {"approved": ["$tail20"], "rejected": []},
 "projects": {"$p": {"hasTrustDialogAccepted": true}}}
EOT
    cp "$h/.claude/.claude.json" "$h/.claude.json"
}
mkpi() {
    mkdir -p "$1/.pi/agent"
    cat > "$1/.pi/agent/models.json" <<EOT
{"providers": {"stub": {"baseUrl": "http://127.0.0.1:$PORT/v1", "api": "openai-completions", "apiKey": "fake-key-not-real", "models": [{"id": "stub"}]}}}
EOT
    cat > "$1/.pi/agent/settings.json" <<EOT
{"defaultProvider": "stub", "defaultModel": "stub"}
EOT
}
mkoc() {
    mkdir -p "$1/.config/opencode"
    cat > "$1/.config/opencode/opencode.json" <<EOT
{"\$schema":"https://opencode.ai/config.json","autoupdate":false,"model":"stub/stub","small_model":"stub/stub",
 "provider":{"stub":{"npm":"@ai-sdk/openai-compatible","name":"stub","options":{"baseURL":"http://127.0.0.1:$PORT/v1","apiKey":"fake-key-not-real"},"models":{"stub":{"name":"stub"}}}}}
EOT
}

# the pane shell: clean env, HOME=scratch, cwd ~/tally, demo@workstation prompt
pane_cmd() {
    local a=$1
    echo "$(agent_env $a) bash --noprofile --rcfile $S/rc-$a"
}

start_fake() {
    if [ -f $S/fake.pid ] && kill -0 "$(cat $S/fake.pid)" 2>/dev/null; then return; fi
    mkdir -p $S/ctrl
    # a copy of the server whose model ids read `stub`, so no screen shows the word "fake"
    sed -e "s/fake-model/stub/g" -e "s/fake-other/stub-other/g" $FAKE_SERVER > $S/stub_server.py
    nohup python3 $S/stub_server.py $PORT $S/ctrl > $S/fake.log 2>&1 &
    echo $! > $S/fake.pid
    sleep 1
    kill -0 "$(cat $S/fake.pid)" || { echo "fake server failed"; cat $S/fake.log; exit 1; }
}
stop_fake() {
    [ -f $S/fake.pid ] && kill "$(cat $S/fake.pid)" 2>/dev/null; rm -f $S/fake.pid
}

mk_session() { # W H : detached 4-pane session "race" (panes %0..%3 in order wz cc pi oc), shells at ~/tally
    local cols=$1 rows=$2 a i=0
    T kill-server 2>/dev/null
    for a in $AGENTS; do
        if [ $i = 0 ]; then
            env -u TMUX -u REX_BLOCK -u REX_SESSION tmux -L $SOCK -f /dev/null new-session -d -s race -x $cols -y $rows -c $S/h/$a/tally "$(pane_cmd $a)"
            T set -g default-terminal tmux-256color
            T set -ga terminal-features ',xterm-256color:RGB'
            T set -g status off
            T set -g allow-set-title off
            T set -g set-titles off
            T set -g mouse off
            T set -g history-limit 5000
            T set -g window-size latest
            T set -g remain-on-exit off
        else
            T split-window -t race -c $S/h/$a/tally "$(pane_cmd $a)"
        fi
        i=$((i+1))
    done
    T select-layout -t race tiled
    T set -w -t race pane-border-status top
    T set -w -t race pane-border-lines heavy
    T set -w -t race pane-border-style 'fg=#55524b'
    T set -w -t race pane-active-border-style 'fg=#55524b'
}

setup() {
    mkdir -p $S/bin $S/ctrl
    ln -sf $WZ $S/bin/wizard; ln -sf $CC $S/bin/claude; ln -sf $PI $S/bin/pi; ln -sf $OC $S/bin/opencode
    local a H
    for a in $AGENTS; do
        H=$S/h/$a
        rm -rf $H; mkdir -p $H
        cp -r $SAMPLE $H/tally
        (cd $H/tally && git init -q -b main && git add -A && git -c user.name=Demo -c user.email=demo@example.com commit -qm initial)
        printf '%s\n' "export PS1='$PS1_LIT'" "cd ~/tally" "bind 'set enable-bracketed-paste off'" > $S/rc-$a
    done
    mkwz $S/h/wz
    mkcc $S/h/cc $S/h/cc/tally
    mkpi $S/h/pi
    mkoc $S/h/oc
    start_fake
}

# Same warm-up for everyone: start once, wait for the prompt, send one message, wait for the answer, quit.
warmup() {
    mk_session 200 50
    local a i=0 pane
    for a in $AGENTS; do
        pane=$(T list-panes -t race -F '#{pane_id}' | sed -n "$((i+1))p")
        T send-keys -t $pane -l "${CMD[$a]}"; T send-keys -t $pane Enter
        i=$((i+1))
    done
    sleep 20
    for i in 0 1 2 3; do
        pane=$(T list-panes -t race -F '#{pane_id}' | sed -n "$((i+1))p")
        T send-keys -t $pane -l "say hello"; sleep 0.2; T send-keys -t $pane Enter
    done
    sleep 8
    for i in 0 1 2 3; do
        pane=$(T list-panes -t race -F '#{pane_id}' | sed -n "$((i+1))p")
        echo "=== pane $i"; T capture-pane -p -t $pane | grep -v '^\s*$' | head -12
    done
    # quit them all: /exit for wizard and Claude Code, ctrl+d for pi, ctrl+c twice for OpenCode
    T send-keys -t %0 -l "/exit"; T send-keys -t %1 -l "/exit"; sleep 0.5
    T send-keys -t %0 Enter; T send-keys -t %1 Enter; T send-keys -t %2 C-d; T send-keys -t %3 C-c; sleep 1; T send-keys -t %3 C-c
    sleep 3
    T kill-server
}

# the numbers mean little if something else is eating the CPU: wait for 3 samples in a row (2 s each) at
# >= 95% idle, up to 40 min
wait_quiet() {
    python3 - <<'PY'
import time
def cpu():
    v = list(map(int, open('/proc/stat').readline().split()[1:]))
    return v[3] + v[4], sum(v)
t_end = time.time() + 2400
ok = 0
while True:
    i0, t0 = cpu(); time.sleep(2); i1, t1 = cpu()
    idle = (i1 - i0) / max(t1 - t0, 1)
    ok = ok + 1 if idle >= 0.95 else 0
    if ok >= 3 or time.time() > t_end:
        print('cpu idle %.0f%% (gate %s)' % (idle * 100, 'passed' if ok >= 3 else 'TIMED OUT')); break
PY
}

# take W H FS N: one recorded run. Writes takes/race_<H>_run<N>.{mp4,json}
take() {
    local w=$1 h=$2 fs=$3 n=$4 d=$R/takes
    mkdir -p $d
    wait_quiet
    mk_session 200 50
    sleep 1
    rm -rf $d/frames_${h}_run$n
    sed -e "s|@OUT@|$d/frames_${h}_run$n|" -e "s|@FS@|$fs|" -e "s|@W@|$w|" -e "s|@H@|$h|" $HERE/race.tape.in > $d/race_${h}_run$n.tape
    ( cd $R && nix shell nixpkgs#vhs nixpkgs#ttyd nixpkgs#ffmpeg -c vhs $d/race_${h}_run$n.tape > $d/vhs_${h}_run$n.log 2>&1 ) &
    local vp=$!
    python3 $HERE/race_ctl.py $SOCK $d/race_${h}_run$n.json --lead 1.5 --tail 2.5
    wait $vp
    echo "vhs exit $?"
    # VHS plays its frames back at the wrong speed; rebuild real time from the frame mtimes
    nix shell nixpkgs#ffmpeg -c python3 $HERE/retime.py $d/frames_${h}_run$n $d/race_${h}_run$n.mp4 $d/frames_${h}_run$n.json 60 $w $h
    ls -la $d/race_${h}_run$n.mp4
}

case "${1:-}" in
    setup) setup;;
    take) take $2 $3 $4 $5;;
    warmup) warmup;;
    fresh) mk_session ${2:-200} ${3:-50};;
    stop) stop_fake;;
    *) echo "usage: race.sh setup|warmup|take|stop"; exit 2;;
esac
