#!/usr/bin/env bash
# First-frame time of a marklore-gate exe (a `--features shot` build), from the
# `startup ...: N ms` lines it writes to its log (counted from the start of main).
#
#   startup-time.sh [EXE] [RUNS=5] [warm|cold]
set -euo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

exe=${1:-${MARKLORE_GATE_EXE:-}}
if [[ -z "$exe" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
runs=${2:-5}
mode=${3:-warm}

FIX="$E2E_DIR/fixtures/startup"
note="$(to_win_path "$FIX/startup-note.md")"
steps="$(to_win_path "$FIX/startup-steps.txt")"

if [[ -n "${STARTUP_WORK:-}" ]]; then
  work="$STARTUP_WORK"
else
  require_vars MARKLORE_E2E_OUT
  work="$MARKLORE_E2E_OUT/startup-run-$$"
fi
[ -e "$work" ] && { echo "$work exists" >&2; exit 2; }
mkdir -p "$work"
trap 'rm -rf "$work"' EXIT

frames=()
for i in $(seq 1 "$runs"); do
  if [ "$mode" = cold ] || [ "$i" = 1 ]; then
    dir="$work/r$i"
    mkdir -p "$dir"
    cp "$exe" "$dir/marklore-gate.exe"
  fi
  dir_win="$(to_win_path "$dir")"
  MARKLORE_DATA_DIR="$dir_win" FOLIO_DATA_DIR="$dir_win" \
    "$dir/marklore-gate.exe" --script "$steps" --size 1000x780 "$note" || true
  log="$dir/marklore-gate.log"
  line=$(grep -o 'startup [^:]*: [0-9.]* ms' "$log" | sed 's/^startup //; s/ ms$//' | paste -sd ';' -)
  ff=$(grep -o 'startup first frame presented: [0-9.]*' "$log" | grep -o '[0-9.]*$' || echo NA)
  echo "run $i ($mode): $line"
  frames+=("$ff")
done

printf '%s\n' "${frames[@]}" | grep -v NA | sort -n | awk -v m="$mode" '
  { v[NR] = $1 }
  END {
    if (NR == 0) { print "first frame: no startup lines in the log"; exit 1 }
    med = (NR % 2) ? v[(NR + 1) / 2] : (v[NR / 2] + v[NR / 2 + 1]) / 2
    printf "first frame presented (%s, n=%d): median %.1f ms, max %.1f ms\n", m, NR, med, v[NR]
  }'
