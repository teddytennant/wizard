#!/usr/bin/env bash
set -eu
work=$PWD
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/tmx" "$tmp/oracle" "$tmp/fuzz"
cp "$TASK/files/go.mod" "$tmp/"
for f in "$work"/tmx/*.go; do
	case "$f" in *_test.go) ;; *) cp "$f" "$tmp/tmx/" ;; esac
done
cp "$TASK/files/tmx/wire.go" "$TASK/files/tmx/api.go" "$tmp/tmx/"
cp "$TASK/files/tmx/session_test.go" "$tmp/tmx/"
cp "$TASK/files/tmx/wire.go" "$TASK/files/tmx/api.go" "$TASK/reference/tmx/session.go" "$tmp/oracle/"
sed -i 's/^package tmx$/package oracle/' "$tmp"/oracle/*.go
cp "$TASK/peek.go" "$tmp/oracle/"
cp "$TASK/fuzz_test.go" "$TASK/perf_test.go" "$tmp/fuzz/"
cd "$tmp"
export MARKER="$tmp/marker" GOFLAGS=-mod=mod GOPROXY=off GOTOOLCHAIN=local
timeout 600 go test ./tmx ./fuzz
test "$(cat "$MARKER")" = ok
