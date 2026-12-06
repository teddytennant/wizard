export PATH=$REAL_HOME/.cargo/bin:$REAL_HOME/.local/bin:$PATH
export PS1='\[\e[92m\]demo\[\e[0m\]@workstation \[\e[32m\]~/tally\[\e[0m\]> '
# pid of THE wizard running in the top pane: the direct child of that pane's shell.
# A DEBUG trap runs before each command is expanded, so $WIZARD_PID is current when typed.
trap 'WIZARD_PID=$(pgrep -P "$TOP_SHELL_PID" -x wizard | head -1)' DEBUG
