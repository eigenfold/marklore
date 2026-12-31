#!/usr/bin/env bash
# Guard against filtered or renamed cargo test commands that silently run zero tests.
set -euo pipefail

usage() {
  echo "ERROR cargo-test-nonzero: usage: $0 [--each-filter F1 F2 ...] -- CMD ARGS..." >&2
  exit 2
}

mode=single
filters=()
case "${1:-}" in
  --) shift ;;
  --each-filter)
    mode=each
    shift
    while [ $# -gt 0 ] && [ "$1" != -- ]; do
      filters+=("$1")
      shift
    done
    if [ -z "${filters[0]+x}" ] || [ "${1:-}" != -- ]; then usage; fi
    shift
    ;;
  *) usage ;;
esac
if [ $# -eq 0 ]; then usage; fi

# Compiling included. The runner names every test that takes over a minute, so a stopped run shows which one hung.
limit=${CARGO_TEST_LIMIT:-900}

log=$(mktemp)
trap 'rm -f "$log"' EXIT

run_one() {
  local ctx=$1
  shift
  local rc=0 counts seen passed ignored
  timeout "$limit" "$@" > "$log" 2>&1 || rc=$?
  cat "$log"
  if [ "$rc" -eq 124 ]; then
    echo "ERROR cargo-test-nonzero: stopped after ${limit}s, a test may hang$ctx" >&2
    return 1
  fi
  if [ "$rc" -ne 0 ]; then
    echo "ERROR cargo-test-nonzero: command exited $rc$ctx" >&2
    return 1
  fi
  counts=$(tr -d '\r' < "$log" | awk '
    { gsub(/\033\[[0-9;?]*[A-Za-z]/, "") }
    /^test result: (ok|FAILED)\. / {
      seen++
      for (i = 2; i <= NF; i++) {
        if ($i ~ /^passed;?$/)  passed  += $(i-1) + 0
        if ($i ~ /^ignored;?$/) ignored += $(i-1) + 0
      }
    }
    END { printf "%d %d %d\n", seen+0, passed+0, ignored+0 }
  ')
  read -r seen passed ignored <<< "$counts"
  if [ "$seen" -eq 0 ]; then
    echo "ERROR cargo-test-nonzero: no 'test result:' summary line$ctx" >&2
    return 1
  fi
  if [ "$passed" -lt 1 ]; then
    echo "ERROR cargo-test-nonzero: 0 tests passed ($ignored ignored, $seen target(s))$ctx" >&2
    return 1
  fi
}

if [ "$mode" = single ]; then
  run_one "" "$@"
else
  has_sep=0
  for arg in "$@"; do
    if [ "$arg" = -- ]; then has_sep=1; break; fi
  done
  for f in "${filters[@]}"; do
    if [ "$has_sep" -eq 1 ]; then
      run_one " for filter '$f'" "$@" "$f"
    else
      run_one " for filter '$f'" "$@" -- "$f"
    fi
  done
fi
