#!/bin/sh
# check_lsp.sh — session harness for the Ferra-built `ferra lsp` (G21).
#
# Usage:
#   check_lsp.sh <binary> [prefix args...]
#
# The server command is `<binary> <prefix args...>` (e.g. `ferra lsp`
# for the full compiler binary, or the bare binary for a standalone
# `lsp_main` build). Fixtures from `lsp_fixtures/` are copied to a
# fresh temp dir so the project tests run against real files on disk.
# Exits 0 when every case passes, 1 otherwise.
set -eu
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ "$#" -lt 1 ]; then
    echo "usage: check_lsp.sh <binary> [prefix args...]" >&2
    exit 2
fi
TMP=$(mktemp -d /tmp/ferra-lsp-check.XXXXXX)
trap 'rm -rf "$TMP"' EXIT INT TERM
cp -r "$DIR/lsp_fixtures" "$TMP/lsp_fixtures"
python3 "$DIR/check_lsp.py" --fixtures "$TMP/lsp_fixtures" -- "$@"
