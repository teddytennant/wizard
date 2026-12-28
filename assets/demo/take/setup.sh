#!/bin/bash
# Inside the namespace as the real user with HOME=/home/demo: ~/tally + one tmux pane.
# CLAUDE_CONFIG_DIR points the `claude` that wizard starts at the real sign-in (REAL_HOME/.claude); nothing is copied.
set -e
T=$(dirname "$(readlink -f "$0")")
S=$T/../sample-project
rm -rf ~/tally && cp -r $S ~/tally && cd ~/tally
echo '# tally' > README.md   # so a model that cats the README does not hit a red exit
git init -q -b main && git add -A
git -c user.name=Demo -c user.email=demo@example.com commit -qm initial
W=$T/wh; rm -rf $W; mkdir -p $W; cp $T/config.toml $W/config.toml
tmux -L demo-take kill-server 2>/dev/null || true
ENVS="-e HOME=/home/demo -e WIZARD_HOME=$W -e WIZARD_DEV_SKILLS=/nonexistent ${EXTRA_PYTHONPATH:+-e PYTHONPATH=$EXTRA_PYTHONPATH} -e CLAUDE_CONFIG_DIR=$REAL_HOME/.claude"
tmux -L demo-take -f $T/tmux.conf new-session -d -x ${COLS:-118} -y ${ROWS:-32} -s take -c ~/tally $ENVS \
  "exec bash --noprofile --rcfile $T/rc_top.sh -i"
tmux -L demo-take send-keys -t take:0.0 clear Enter
