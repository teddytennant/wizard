#!/bin/bash
# Runs inside the mount namespace as the real user with HOME=/home/demo.
# Needs `wizard` and the wizard-ui-* looks on the PATH that launch.sh passes in, and REAL_HOME
# (the real home, for the rc files). EXTRA_PYTHONPATH adds site-packages the sample tests need, if any.
set -e
T=$(dirname "$(readlink -f "$0")")
S=$T/../sample-project
rm -rf ~/tally && cp -r $S ~/tally && cd ~/tally
git init -q -b main && git add -A
git -c user.name=Demo -c user.email=demo@example.com commit -qm initial
# fresh scratch wizard home each take (no stale sessions)
mkdir -p $T/wh
cp $T/config.base.toml $T/wh/config.toml; rm -rf $T/wh/cache
rm -rf $T/wh/sessions $T/wh/logs $T/wh/memory $T/wh/running $T/wh/usage.jsonl $T/wh/skills $T/wh/subagents $T/wh/tools
tmux -L demo-take kill-server 2>/dev/null || true
COLS=${COLS:-140}; ROWS=${ROWS:-38}
ENVS="-e HOME=/home/demo -e WIZARD_HOME=$T/wh -e WIZARD_DEV_SKILLS=/nonexistent -e CURSOR_AGENT_PATH=$CURSOR_AGENT_PATH -e REAL_HOME=$REAL_HOME ${EXTRA_PYTHONPATH:+-e PYTHONPATH=$EXTRA_PYTHONPATH}"
tmux -L demo-take -f $T/tmux.conf new-session -d -x $COLS -y $ROWS -s take -c ~/tally $ENVS \
  "exec bash --noprofile --rcfile $T/rc_top.sh -i"
TOP=$(tmux -L demo-take display -p -t take:0.0 '#{pane_pid}')
tmux -L demo-take split-window -v -l 4 -t take:0.0 -c ~/tally $ENVS -e TOP_SHELL_PID=$TOP \
  "exec bash --noprofile --rcfile $T/rc_bot.sh -i"
tmux -L demo-take select-pane -t take:0.0
tmux -L demo-take send-keys -t take:0.0 clear Enter
tmux -L demo-take send-keys -t take:0.1 clear Enter
tmux -L demo-take list-panes -a >$T/panes.txt
