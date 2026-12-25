#!/usr/bin/env bash
set -u
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/kv"
for f in *.go; do
  case $f in *_test.go) ;; *) cp "$f" "$tmp/kv/" ;; esac
done
printf 'module kvstore\n\ngo 1.22\n' > "$tmp/kv/go.mod"
cp "$TASK/hidden_test.go" "$tmp/kv/zz_hidden_test.go"
cd "$tmp/kv" || exit 1
KV_MARK="$tmp/mark" GOFLAGS=-mod=mod GOWORK=off timeout 660 go test -count=1 -timeout 600s . > "$tmp/log" 2>&1
rc=$?
tail -30 "$tmp/log"
[ $rc = 0 ] && [ "$(cat "$tmp/mark" 2>/dev/null)" = done ]
