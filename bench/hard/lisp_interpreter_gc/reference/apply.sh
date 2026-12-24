#!/usr/bin/env bash
cp "$(dirname "$(readlink -f "$0")")"/src/* "$1"/src/
