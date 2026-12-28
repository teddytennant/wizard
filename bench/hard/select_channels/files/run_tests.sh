#!/bin/sh
set -e
d=$(mktemp -d)
rustc --edition 2021 --crate-name chans --crate-type lib src/lib.rs -o "$d/libchans.rlib"
rustc --edition 2021 --test tests/basic.rs --extern chans="$d/libchans.rlib" -o "$d/basic"
timeout 20 "$d/basic"
rm -rf "$d"
