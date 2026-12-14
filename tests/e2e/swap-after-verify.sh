#!/usr/bin/env bash
# Usage: swap-after-verify.sh REV PID NEXTREV
# Waits for verify PID (verify-REV.log), and if the log shows a pass, builds the
# plain exe from the remote checkout (which build-main left at REV), swaps the
# owner's exe (running one renamed to marklore-gate-old.exe), then runs the full
# verify for local main as verify-NEXTREV.log unless NEXTREV is "-".
set -uo pipefail

if [[ $# -ne 3 || -z "$1" || -z "$2" || -z "$3" ]]; then
  echo "usage: swap-after-verify.sh REV PID NEXTREV" >&2
  exit 2
fi
REV="$1"
PID="$2"
NEXT="$3"

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

if [[ -z "${MARKLORE_OWNER_EXE_DIR:-}" ]]; then
  echo "swap-after-verify: MARKLORE_OWNER_EXE_DIR is unset (set in environment or tests/e2e/local.env)" >&2
  exit 2
fi
if [[ ! -d "$MARKLORE_OWNER_EXE_DIR" || ! -f "$MARKLORE_OWNER_EXE_DIR/marklore-gate.exe" ]]; then
  echo "swap-after-verify: MARKLORE_OWNER_EXE_DIR must be an existing folder containing marklore-gate.exe: $MARKLORE_OWNER_EXE_DIR" >&2
  exit 2
fi
require_vars MARKLORE_E2E_OUT MARKLORE_BUILD_HOST MARKLORE_REMOTE_REPO MARKLORE_RUST_ENV

mkdir -p "$MARKLORE_E2E_OUT"
LOG="$MARKLORE_E2E_OUT/swap-$REV.log"
while kill -0 "$PID" 2>/dev/null; do sleep 60; done

V="$MARKLORE_E2E_OUT/verify-$REV.log"
ok=1
[[ -f "$V" ]] || ok=0
grep -q 'identical 56 differ 0:' "$V" 2>/dev/null || ok=0
grep -q 'RICH IDENTICAL' "$V" 2>/dev/null || ok=0
grep -qE 'settings: ([0-9]+)/\1$' "$V" 2>/dev/null || ok=0
grep -q 'tabclick: OK' "$V" 2>/dev/null || ok=0
grep -q 'BACKLINKS SAME' "$V" 2>/dev/null || ok=0
grep -q 'clippy disallowed_methods errors: 0' "$V" 2>/dev/null || ok=0
grep -qE 'FAILED|BUILD FAILED|ARCH FAIL' "$V" 2>/dev/null && ok=0

echo "$(date +%H:%M) verify $REV ok=$ok" > "$LOG"
if [[ "$ok" == 1 ]]; then
  head="$(ssh -o BatchMode=yes "$MARKLORE_BUILD_HOST" "cd '$MARKLORE_REMOTE_REPO' && git log --oneline -1 | cut -c1-7" | tr -d '\r')"
  echo "remote checkout $head" >> "$LOG"
  if [[ "$head" == "$REV" ]]; then
    ssh -o BatchMode=yes "$MARKLORE_BUILD_HOST" \
      "cd '$MARKLORE_REMOTE_REPO' && . '$MARKLORE_RUST_ENV' && cargo xwin build -q --profile gate -p marklore-gate --target x86_64-pc-windows-msvc 2>&1 | grep -E '^error' | head -3; grep -c click-cell target/x86_64-pc-windows-msvc/gate/marklore-gate.exe" \
      >> "$LOG" 2>&1
    if [[ "$(tail -1 "$LOG" | tr -d '\r')" == "0" ]] && \
       scp -q -o BatchMode=yes "$MARKLORE_BUILD_HOST:$MARKLORE_REMOTE_REPO/target/x86_64-pc-windows-msvc/gate/marklore-gate.exe" "$MARKLORE_OWNER_EXE_DIR/new.tmp"; then
      rm -f "$MARKLORE_OWNER_EXE_DIR/marklore-gate-old.exe" && \
        mv "$MARKLORE_OWNER_EXE_DIR/marklore-gate.exe" "$MARKLORE_OWNER_EXE_DIR/marklore-gate-old.exe" && \
        mv "$MARKLORE_OWNER_EXE_DIR/new.tmp" "$MARKLORE_OWNER_EXE_DIR/marklore-gate.exe" && \
        echo "$(date +%H:%M) swapped to $REV" >> "$LOG"
    else
      echo "plain build or copy failed" >> "$LOG"
    fi
  else
    echo "remote checkout is not $REV; no swap" >> "$LOG"
  fi
fi

[[ "$NEXT" == "-" ]] && exit 0
cd "$REPO_ROOT" && bash "$E2E_DIR/verify-all.sh" > "$MARKLORE_E2E_OUT/verify-$NEXT.log" 2>&1
echo "$(date +%H:%M) verify $NEXT done" >> "$LOG"
