#!/usr/bin/env bash
# Self-test for scripts/cargo-test-nonzero.sh using canned fake-cargo outputs.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="${1:-$HERE/cargo-test-nonzero.sh}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fake="$work/fake-cargo.sh"
cat > "$fake" <<'EOF'
#!/usr/bin/env bash
case=$1
shift
case "$case" in
  nonzero-pass)
    printf 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n'
    exit 101
    ;;
  no-summary)
    printf 'Compiling marklore-core v0.1.0\n'
    ;;
  zero-all)
    printf 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out; finished in 0.00s\n'
    printf 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s\n'
    ;;
  crlf-zero)
    printf 'running 0 tests\r\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out\r\n'
    ;;
  each-stale)
    if [ "$*" = "-- a" ]; then
      printf 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n'
    elif [ "$*" = "-- b" ]; then
      printf 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out\n'
    else
      printf 'unexpected args: %s\n' "$*" >&2
      exit 99
    fi
    ;;
  multi-pass)
    printf 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.00s\n'
    printf 'test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n'
    ;;
  crlf-pass)
    printf 'running 2 tests\r\n..\r\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\r\n'
    ;;
  colored)
    printf '\033[1mrunning 2 tests\033[0m\n..\n\033[0mtest result: \033[32mok\033[0m. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n'
    ;;
  each-both)
    if [ "$*" = "-- a" ]; then
      printf 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n'
    elif [ "$*" = "-- b" ]; then
      printf 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n'
    else
      printf 'unexpected args: %s\n' "$*" >&2
      exit 99
    fi
    ;;
  each-sep)
    if [ "$*" = "-- --nocapture a" ] || [ "$*" = "-- --nocapture b" ]; then
      printf 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n'
    else
      printf 'unexpected args: %s\n' "$*" >&2
      exit 99
    fi
    ;;
  *)
    printf 'unknown case: %s\n' "$case" >&2
    exit 98
    ;;
esac
EOF

bad=0
check_case() {
  local name=$1 want_rc=$2 want_out=$3 want_err=$4
  shift 4
  local out="$work/$name.out" err="$work/$name.err" rc=0
  bash "$SCRIPT" "$@" > "$out" 2> "$err" || rc=$?
  local ok=1
  if [ "$rc" -ne "$want_rc" ]; then
    echo "FAIL $name (exit $rc, expected $want_rc)"
    ok=0
  fi
  if [ -n "$want_out" ] && ! grep -qF -- "$want_out" "$out"; then
    echo "FAIL $name (missing output: $want_out)"
    ok=0
  fi
  if [ -n "$want_err" ]; then
    if ! grep -qF -- "ERROR cargo-test-nonzero:" "$err" || ! grep -qF -- "$want_err" "$err"; then
      echo "FAIL $name (missing error '$want_err' in: $(tr '\n' ' ' < "$err"))"
      ok=0
    fi
  elif [ -s "$err" ]; then
    echo "FAIL $name (unexpected stderr: $(tr '\n' ' ' < "$err"))"
    ok=0
  fi
  if [ "$ok" -eq 1 ]; then
    echo "ok   $name"
  else
    bad=1
  fi
}

check_case nonzero-exit-passing-summary 1 "2 passed" "command exited 101" -- bash "$fake" nonzero-pass
check_case no-summary-line              1 "Compiling marklore-core" "no 'test result:' summary line" -- bash "$fake" no-summary
check_case zero-passed-all-targets      1 "5 filtered out" "0 tests passed" -- bash "$fake" zero-all
check_case crlf-zero-passed             1 "running 0 tests" "0 tests passed" -- bash "$fake" crlf-zero
check_case each-filter-stale            1 "1 filtered out" "for filter 'b'" --each-filter a b -- bash "$fake" each-stale
check_case multi-target-zero-plus-three 0 "3 passed" "" -- bash "$fake" multi-pass
check_case crlf-with-passes             0 "2 passed" "" -- bash "$fake" crlf-pass
check_case colored-output               0 "running 2 tests" "" -- bash "$fake" colored
check_case each-filter-both-match       0 "2 passed" "" --each-filter a b -- bash "$fake" each-both
check_case each-filter-existing-sep     0 "1 passed" "" --each-filter a b -- bash "$fake" each-sep -- --nocapture
CARGO_TEST_LIMIT=2 \
check_case hung-test-is-named           1 "test a has been running for over" "stopped after 2s" -- bash -c "echo test a has been running for over 60 seconds; exec sleep 20"

if (( bad )); then echo "cargo-test-nonzero-selftest: FAILED"; exit 1; fi
echo "cargo-test-nonzero-selftest: OK"
