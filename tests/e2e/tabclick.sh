#!/usr/bin/env bash
# A real-speed tab click: press, frames drawn, release. Motion off and on.
# Usage: tabclick.sh [exe]
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
require_vars MARKLORE_E2E_OUT

FIX="$E2E_DIR/fixtures/tabclick"
W="$MARKLORE_E2E_OUT/tabclick-run"
rm -rf "$W"
mkdir -p "$W"
cd "$W" || exit 1

cp "$EXE" marklore-gate.exe
cp "$FIX/a.md" "$FIX/b.md" .
sed "s#__DIR__#$(to_mixed_path "$W")#" "$FIX/steps.txt" > steps.txt
printf "typeface=serif\n" > marklore-gate.settings

W_WIN="$(to_win_path "$W")"
r=""
for m in off on; do
  rm -f marklore-gate.log marklore-gate.session marklore-gate.recent
  MARKLORE_DATA_DIR="$W_WIN" FOLIO_DATA_DIR="$W_WIN" MARKLORE_CHROME_MOTION=$m \
    timeout 60 ./marklore-gate.exe a.md --script steps.txt >/dev/null 2>&1 || true
  r="$r $m:$(grep -a 'tab-state' marklore-gate.log | sed 's/.*active=Some("\(.\).md").*/\1/' | tr -d '\n')"
done
[ "$r" = " off:bab on:bab" ] && echo "tabclick: OK" || echo "tabclick: FAIL$r (want bab)"
