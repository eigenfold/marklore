#!/usr/bin/env bash
# Every Settings page, screenshotted and compared byte for byte with fixtures/settings/golden
# (MARKLORE_SETTINGS_GOLDEN names another set there, such as golden-ci for GitHub runners).
# Usage: settings.sh [exe]
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
require_vars MARKLORE_E2E_OUT

FIX="$E2E_DIR/fixtures/settings"
W="$MARKLORE_E2E_OUT/settings-run"
rm -rf "$W"
mkdir -p "$W"
cd "$W" || exit 1

cp "$EXE" marklore-gate.exe
cp "$FIX/settings-shots.txt" shots.txt
cp "$FIX/settings-note.md" n.md
seed_fonts_if_configured "$W"
printf "typeface=serif\n" > marklore-gate.settings

W_WIN="$(to_win_path "$W")"
MARKLORE_DATA_DIR="$W_WIN" FOLIO_DATA_DIR="$W_WIN" \
  timeout 120 ./marklore-gate.exe n.md --script shots.txt > out.txt 2>&1 || true

same=0
n=0
list=""
for g in "$FIX/${MARKLORE_SETTINGS_GOLDEN:-golden}"/*.png; do
  p=$(basename "$g")
  n=$((n + 1))
  if cmp -s "$g" "$p"; then
    same=$((same + 1))
  else
    list="$list ${p%.png}"
  fi
done
echo "settings: $same/$n${list:+ differ:$list}"
