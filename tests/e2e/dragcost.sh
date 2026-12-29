#!/usr/bin/env bash
# Usage: dragcost.sh [wrapped|legacy]. The original executable only knows drag.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"
require_vars MARKLORE_GATE_EXE MARKLORE_E2E_OUT
fixture="$E2E_DIR/fixtures/dragcost"
case "${1:-wrapped}" in
  wrapped) steps=steps.txt; want=14 ;;
  legacy) steps=legacy.txt; want=4 ;;
  *) exit 2 ;;
esac
for mode in edit read; do
  work="$MARKLORE_E2E_OUT/drag-wrapped-$mode"
  mkdir -p "$work"
  seed_fonts_if_configured "$work"
  (
    cd "$work"
    cp "$fixture/wrapped.md" a.md
    { printf 'sleep 2000\nmode %s\n' "$mode"; cat "$fixture/$steps"; } > steps.txt
    data="$(to_win_path "$work")"
    MARKLORE_DATA_DIR="$data" FOLIO_DATA_DIR="$data" MARKLORE_SCROLL_TRACE=1 MARKLORE_TRACE=1 \
      MARKLORE_VISIBLE_NOACTIVATE=1 timeout 120 "$MARKLORE_GATE_EXE" a.md --size 1000x900 --script steps.txt
    echo "$mode"
    grep -aE 'LATENCY drag.*frames=|latency-measure' marklore-gate.log
    test "$(grep -ac 'LATENCY drag.*frames=.*moves=' marklore-gate.log)" -eq "$want"
  )
done
