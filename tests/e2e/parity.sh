#!/usr/bin/env bash
# Runs the 56 parity scripts with the built exe and compares with Electron's output.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
require_vars MARKLORE_E2E_OUT

SRC="$E2E_DIR/fixtures/parity"
WORK="$MARKLORE_E2E_OUT/parity"
OUT="$WORK/out"
SCR="$WORK/run"
DATA_DIR="$WORK/data"
mkdir -p "$OUT" "$SCR" "$DATA_DIR"
seed_fonts_if_configured "$DATA_DIR"

OUT_MIXED="$(to_mixed_path "$OUT")"
DATA_WIN="$(to_win_path "$DATA_DIR")"

same=0
diff=0
list=""
# Electron edits formulas in place (s48-s53); Electron's default typeface is serif (16 px base).
printf "formula_edit=inline\ntypeface=serif\n" > "$DATA_DIR/marklore-gate.settings"
for s in "$SRC"/steps/s*.txt; do
  name=$(basename "$s" .txt)
  sed "s#^save @OUT/#save $OUT_MIXED/#" "$s" > "$SCR/$name.txt"
  cp "$SRC/sample.md" "$SCR/note.md"
  rm -f "$OUT/$name.md"
  MARKLORE_DATA_DIR="$DATA_WIN" FOLIO_DATA_DIR="$DATA_WIN" \
    "$EXE" "$(to_win_path "$SCR/note.md")" --script "$(to_win_path "$SCR/$name.txt")" > /dev/null 2>&1
  if cmp -s "$OUT/$name.md" "$SRC/expected/$name.md"; then
    same=$((same + 1))
  else
    diff=$((diff + 1))
    list="$list $name"
  fi
done
echo "identical $same differ $diff:$list"
rm -f "$DATA_DIR/marklore-gate.settings"
