#!/bin/bash
# cwd is the working copy
set -u
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
find . -name '*.go' ! -name '*_test.go' ! -path './.*' -exec cp --parents {} "$tmp/" \;
cp "$TASK/files/go.mod" "$TASK/hidden_test.go" "$tmp/"
cp "$TASK/files/queue_test.go" "$tmp/"
cd "$tmp" || exit 1
nonce=$RANDOM$RANDOM
cat >zz_marker_test.go <<EOT
package queue

import (
	"fmt"
	"os"
	"testing"
)

func TestMain(m *testing.M) {
	code := m.Run()
	if code == 0 {
		fmt.Println("PASS-MARK $nonce")
	}
	os.Exit(code)
}
EOT
export GOFLAGS=-mod=mod GOPROXY=off GOTOOLCHAIN=local CGO_ENABLED=1
timeout 660 go test -race -count=1 -timeout 600s ./... >out 2>&1
rc=$?
tail -c 5000 out
[ $rc -eq 0 ] && { grep -q "PASS-MARK $nonce" out || go test -race -count=1 -v ./... 2>&1 | grep -q "PASS-MARK $nonce"; }
