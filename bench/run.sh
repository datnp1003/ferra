#!/bin/sh
# Ferra benchmark pack — entry point.
# Runs bench/bench.py with the release binary if present, else the
# debug binary. Writes bench/results.json and prints a table.
# Usage: ./bench/run.sh [--ferra PATH] [--out PATH]
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
exec python3 bench/bench.py "$@"
