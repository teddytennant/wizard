#!/bin/bash
# Private mount+UTS namespace: /home/demo is a tmpfs home, uid 1000 is called "demo" in /etc/passwd,
# the host is "workstation". The cursor sign-in dir is bind-mounted in (not copied); `claude` finds its own
# sign-in through CLAUDE_CONFIG_DIR (setup.sh), with no mount.
HERE=$(dirname "$(readlink -f "$0")")
REAL=${REAL_HOME:-$HOME}                 # the real home; only the cursor sign-in dir is borrowed from it
T=$HERE
CA=${CURSOR_AGENT_PATH:-$(readlink -f $REAL/.local/bin/cursor-agent)}
UID_=1000; GID_=100                      # what passwd.fake says demo is
sudo unshare -m -u bash -c '
  hostname workstation
  mount -t tmpfs -o size=64m,uid='$UID_',gid='$GID_',mode=755 tmpfs /home/demo
  mkdir -p /home/demo/.config/cursor
  mount --bind '$REAL'/.config/cursor /home/demo/.config/cursor
  mount --bind '$T'/passwd.fake /etc/passwd
  [ -d /run/nscd ] && mount -t tmpfs tmpfs /run/nscd
  exec setsid -w setpriv --reuid='$UID_' --regid='$GID_' --clear-groups env -i PATH="'"$PATH"'" HOME=/home/demo USER=demo LOGNAME=demo \
    XDG_RUNTIME_DIR=/run/user/'$UID_' TMUX_TMPDIR=/run/user/'$UID_' REAL_HOME='$REAL' EXTRA_PYTHONPATH='$EXTRA_PYTHONPATH' TERM=xterm-256color COLORTERM=truecolor LANG=C.UTF-8 \
    CURSOR_AGENT_PATH='$CA' bash '$T'/setup.sh
'
