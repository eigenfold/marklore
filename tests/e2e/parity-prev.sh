#!/usr/bin/env bash
# Runs the parity scripts with the previous exe (MARKLORE_PREV_EXE).
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_PREV_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_E2E_OUT
  EXE="$MARKLORE_E2E_OUT/prev.exe"
fi

exec bash "$E2E_DIR/parity.sh" "$EXE"
