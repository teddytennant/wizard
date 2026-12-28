#!/bin/sh
cp "$(dirname "$0")/spool" "$1/spool"
chmod +x "$1/spool"
