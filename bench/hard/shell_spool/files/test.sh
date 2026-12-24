#!/usr/bin/env bash
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export SPOOL_DIR=$tmp/q SPOOL_HANDLER=$tmp/handler
printf '#!/bin/sh\ntr a-z A-Z\n' >"$SPOOL_HANDLER"
chmod +x "$SPOOL_HANDLER"
"$here/spool" init
echo hello | "$here/spool" submit a
echo world | "$here/spool" submit b --after a
"$here/spool" work
[ "$("$here/spool" result b)" = WORLD ]
echo ok
