#!/usr/bin/env bash
cp "$(dirname "$(readlink -f "$0")")"/kv/*.go "$1"/
