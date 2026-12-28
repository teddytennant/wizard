#!/usr/bin/env bash
cp "$(dirname "$(readlink -f "$0")")"/sheet/*.py "$1"/sheet/
