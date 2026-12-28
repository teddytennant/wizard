#!/bin/sh
export PYTHONDONTWRITEBYTECODE=1
exec python3 "$TASK/check.py"
