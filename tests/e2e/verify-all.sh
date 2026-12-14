#!/usr/bin/env bash
# Full merge verification: arch-check, build main, clippy, regress, parity,
# treeops-rich, settings, tabclick, backlinks, speed A/B, startup.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"
require_vars MARKLORE_BUILD_HOST MARKLORE_REMOTE_GIT MARKLORE_REMOTE_REPO MARKLORE_RUST_ENV MARKLORE_E2E_OUT MARKLORE_GATE_EXE

PREV_EXE="${MARKLORE_PREV_EXE:-$MARKLORE_E2E_OUT/prev.exe}"
mkdir -p "$MARKLORE_E2E_OUT" "$(dirname "$PREV_EXE")"
[ -f "$MARKLORE_GATE_EXE" ] && cp "$MARKLORE_GATE_EXE" "$PREV_EXE"

(cd "$REPO_ROOT" && bash scripts/arch-check.sh 2>&1 | grep -E "^(ARCH FAIL|arch-check|note)")
bash "$E2E_DIR/build-main.sh" 2>&1 | grep -E "test result: ok. [1-9][0-9]+ passed|FAILED|error\[|BUILD" | tail -4

# Writes go through the allowed helpers (ARCHITECTURE.md).
ssh -o BatchMode=yes "$MARKLORE_BUILD_HOST" \
  "cd '$MARKLORE_REMOTE_REPO' && . '$MARKLORE_RUST_ENV' && cargo xwin clippy -q --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate -- -A clippy::all -D clippy::disallowed_methods 2>&1 | grep -cE '^error'" \
  | sed 's/^/clippy disallowed_methods errors: /'

bash "$E2E_DIR/regress.sh" 2>&1 | tail -16 | grep -vE ": ([0-9]+)/\1$"
bash "$E2E_DIR/parity.sh" 2>&1 | tail -1
bash "$E2E_DIR/treeops-rich.sh" 2>&1 | tail -1
bash "$E2E_DIR/settings.sh" 2>&1 | tail -1
bash "$E2E_DIR/tabclick.sh" 2>&1 | tail -1

for m in picker repair remove; do
  bash "$E2E_DIR/bl-run.sh" "$m" >/dev/null 2>&1
done
B_OUT="$MARKLORE_E2E_OUT/backlinks/out"
B_EXP="$E2E_DIR/fixtures/backlinks/expected"
cmp "$B_OUT/p1-pick.md" "$B_EXP/expected-pick.md" && \
  cmp "$B_OUT/r1-relocate.md" "$B_EXP/expected-relocate.md" && \
  cmp "$B_OUT/r2-remove.md" "$B_EXP/expected-remove.md" && \
  echo BACKLINKS SAME

[ ! -f "$PREV_EXE" ] && [ -f "$MARKLORE_GATE_EXE" ] && cp "$MARKLORE_GATE_EXE" "$PREV_EXE"
PERF_DATA="$MARKLORE_E2E_OUT/perf-data"
PERF_DATA_WIN="$(to_win_path "$PERF_DATA")"
PERF_NOTE_WIN="$(to_win_path "$E2E_DIR/fixtures/perf/perf.md")"
PERF_STEPS_WIN="$(to_win_path "$E2E_DIR/fixtures/perf/sc-nr.txt")"
mkdir -p "$PERF_DATA"
for i in 1 2 3 4; do
  for e in prev gate; do
    exe_path="$PREV_EXE"
    [ "$e" = "gate" ] && exe_path="$MARKLORE_GATE_EXE"
    rm -f "$PERF_DATA/marklore-gate.log"
    MARKLORE_DATA_DIR="$PERF_DATA_WIN" FOLIO_DATA_DIR="$PERF_DATA_WIN" MARKLORE_TRACE=1 \
      "$exe_path" "$PERF_NOTE_WIN" --script "$PERF_STEPS_WIN" >/dev/null 2>&1 || true
    echo -n "$e $(grep 'frame(window.draw)' "$PERF_DATA/marklore-gate.log" 2>/dev/null | tail -1 | grep -oE 'avg=[0-9.]+')  "
  done
  echo
done
rm -rf "$PERF_DATA/marklore-gate-backups" "$PERF_DATA/marklore-gate.last-move" "$PERF_DATA/marklore-gate.log" "$PERF_DATA/marklore-gate.settings" "$PERF_DATA/marklore-gate.session" "$PERF_DATA/marklore-gate.recent"

bash "$E2E_DIR/startup-time.sh" "$MARKLORE_GATE_EXE" 5 warm 2>&1 | tail -1 | sed "s/^/startup /"
