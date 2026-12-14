#!/usr/bin/env bash
# Usage: bl-run.sh <script-name-without-.txt> [note-arg]
# Copies fixtures/backlinks/lib to out/run/<name>/lib, runs the exe on that library
# with the script, and prints the filtered log lines it wrote.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"
require_vars MARKLORE_E2E_OUT MARKLORE_GATE_EXE

name=${1:?usage: bl-run.sh <script-name> [note-arg]}
FIX="$E2E_DIR/fixtures/backlinks"
B="$MARKLORE_E2E_OUT/backlinks"
R="$B/run/$name"
DATA_DIR="$B/data"
rm -rf "$R" "$DATA_DIR"
mkdir -p "$R" "$B/shots" "$B/out" "$DATA_DIR"
seed_fonts_if_configured "$DATA_DIR"

cp -r "$FIX/lib" "$R/lib"
sed "s#@R#$(to_mixed_path "$R")#g; s#@B#$(to_mixed_path "$B")#g" "$FIX/scripts/$name.txt" > "$R/steps.txt"

DATA_WIN="$(to_win_path "$DATA_DIR")"
LOG="$DATA_DIR/marklore-gate.log"
rm -f "$LOG"
target="${2:-$R/lib}"
MARKLORE_DATA_DIR="$DATA_WIN" FOLIO_DATA_DIR="$DATA_WIN" \
  timeout 120 "$MARKLORE_GATE_EXE" "$(to_win_path "$target")" --script "$(to_win_path "$R/steps.txt")" > /dev/null 2>&1
echo "exit=$?"
cat "$LOG" 2>/dev/null | grep -v '^INFO\|^DEBUG\|^TRACE' | cut -c1-400 || true
rm -f "$DATA_DIR/marklore-gate.settings"
