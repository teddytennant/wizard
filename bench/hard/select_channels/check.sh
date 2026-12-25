#!/bin/bash
# cwd is the working copy
set -u
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
cp src/chan.rs "$tmp/" || exit 1
cp "$TASK/hidden.rs" "$tmp/"
cp "$TASK/sim_sync.rs" "$tmp/sync.rs"
cd "$tmp" || exit 1
# comments may mention anything; code may not
python3 -c 'import re, sys; print(re.sub(r"/\*.*?\*/|//[^\n]*", " ", sys.stdin.read(), flags=re.S))' <chan.rs >code
if grep -nE 'std::thread|thread_local|\bstatic\s+(mut\s+)?[A-Z_a-z0-9]+\s*:|mpsc|RwLock|Barrier|\bOnce(Lock)?\b|LazyLock|park\(|spin_loop|\bsleep\b|\bextern\b|include!|#\[path|std::sync::(Mutex|Condvar|\{[^}]*(Mutex|Condvar))|process::' code; then
    echo "src/chan.rs breaks the rules about crate::sync, global state or threads"
    exit 1
fi
rustc --edition 2021 -C opt-level=1 -A warnings hidden.rs -o t || exit 1
nonce=$RANDOM$RANDOM
timeout 600 ./t "$nonce" >out 2>&1
tail -c 4000 out
grep -qx "PASS $nonce" out
