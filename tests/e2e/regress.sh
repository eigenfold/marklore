#!/usr/bin/env bash
# Runs every regression suite with the gate exe on fresh copies of each note
# and compares with Electron's expected files.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
require_vars MARKLORE_E2E_OUT

FIX="$E2E_DIR/fixtures/regress"
WORK="$MARKLORE_E2E_OUT/regress"
TMP="$WORK/run"
DATA_DIR="$WORK/data"
mkdir -p "$TMP" "$DATA_DIR"
seed_fonts_if_configured "$DATA_DIR"
DATA_WIN="$(to_win_path "$DATA_DIR")"

suite() { # name note expected-prefix count [as-name]
  local name=$1 note=$2 p=$3 n=$4 as=${5:-note.md}
  local d="$FIX/$name"
  local o="$WORK/o-$name" s="$WORK/s-$name" W
  rm -rf "$o" "$s" "$TMP/$as" "$TMP/target.md"
  mkdir -p "$o" "$s"
  W="$(to_mixed_path "$WORK")"
  sed -e "s#@OUT/#$W/o-$name/#g" -e "s#@SHOT/#$W/s-$name/#g" "$d/steps.txt" > "$TMP/$name.txt"
  cp "$d/$note" "$TMP/$as"
  [ -f "$d/target.md" ] && cp "$d/target.md" "$TMP/target.md"
  for img in "$d"/*.png; do [ -f "$img" ] && cp "$img" "$TMP/"; done
  MARKLORE_DATA_DIR="$DATA_WIN" FOLIO_DATA_DIR="$DATA_WIN" \
    "$EXE" "$(to_win_path "$TMP/$as")" --script "$(to_win_path "$TMP/$name.txt")" > /dev/null 2>&1
  local same=0 list="" k i
  for k in $(seq 1 "$n"); do
    i=$(printf %02d "$k")
    if cmp -s "$o/$p$i.md" "$d/expected/$p$i.md"; then
      same=$((same + 1))
    else
      list="$list $p$i"
    fi
  done
  echo "$name: $same/$n${list:+ differ:$list}"
}

# Electron's default typeface is serif (16 px base); the scripts click by layout, so pin it.
printf "typeface=serif\n" > "$DATA_DIR/marklore-gate.settings"
suite quote quote.md q 14
suite code code.md e 6
suite cells cells.md c 7
suite props props-note.md p 9
suite tables note.md t 11
# Electron edits formulas in place: the suites written against it run with that setting.
printf "formula_edit=inline\ntypeface=serif\n" > "$DATA_DIR/marklore-gate.settings"
suite math math.md m 13
suite nest nest.md n 10
suite cells2 cells2.md w 16
printf "typeface=serif\n" > "$DATA_DIR/marklore-gate.settings"
suite ctxfull ctx-note.md x 17 run-note.md
suite polish clip.md v 11
suite details details.md d 15
suite marks marks.md k 8
suite sort sort.md t 8
suite popover pop.md f 20
suite imgbar img.md b 3

# Links: outputs compared by md5 with the known set.
L_OUT="$WORK/o-links"
L_SHOT="$WORK/s-links"
rm -rf "$L_OUT" "$L_SHOT" "$TMP/note.md" "$TMP/target.md"
mkdir -p "$L_OUT" "$L_SHOT"
W_MIXED="$(to_mixed_path "$WORK")"
sed -e "s#@OUT/#$W_MIXED/o-links/#g" -e "s#@SHOT/#$W_MIXED/s-links/#g" "$FIX/links/steps.txt" > "$TMP/links.txt"
cp "$FIX/links/le.md" "$TMP/note.md"
MARKLORE_DATA_DIR="$DATA_WIN" FOLIO_DATA_DIR="$DATA_WIN" \
  "$EXE" "$(to_win_path "$TMP/note.md")" --script "$(to_win_path "$TMP/links.txt")" > /dev/null 2>&1
echo -n "links: "
for f in out1-edit out2-remove out3-add out4-undo out5-undo2; do
  md5sum "$L_OUT/$f.md" 2>/dev/null | cut -c1-8 | tr '\n' ' '
done
echo "(want 14346542 334ed510 3dedc45a 334ed510 14346542)"
rm -f "$DATA_DIR/marklore-gate.settings"
