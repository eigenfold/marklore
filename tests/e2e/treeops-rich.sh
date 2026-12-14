#!/usr/bin/env bash
# Gate run of rich-steps.txt on a fresh copy of rich-template; compare with Electron's expected tree.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
require_vars MARKLORE_E2E_OUT

FIX="$E2E_DIR/fixtures/treeops-rich"
WORK="$MARKLORE_E2E_OUT/treeops-rich"
RUN="$WORK/rich-run"
SHOTS="$WORK/shots"
DATA_DIR="$WORK/data"
rm -rf "$RUN" "$DATA_DIR"
mkdir -p "$WORK" "$SHOTS" "$DATA_DIR"
seed_fonts_if_configured "$DATA_DIR"

cp -r "$FIX/rich-template" "$RUN"
SHOTS_MIXED="$(to_mixed_path "$SHOTS")"
sed "s#@SHOT/#$SHOTS_MIXED/#g" "$FIX/rich-steps.txt" > "$WORK/rich-steps.txt"

DATA_WIN="$(to_win_path "$DATA_DIR")"
MARKLORE_DATA_DIR="$DATA_WIN" FOLIO_DATA_DIR="$DATA_WIN" \
  "$EXE" "$(to_win_path "$RUN")" --script "$(to_win_path "$WORK/rich-steps.txt")" > /dev/null 2>&1

[ -f "$DATA_DIR/marklore-gate.log" ] && cp "$DATA_DIR/marklore-gate.log" "$WORK/rich-log.txt"
rm -f "$DATA_DIR/marklore-gate.settings"
diff -r -x .gitkeep "$FIX/expected" "$RUN" && echo "RICH IDENTICAL"
