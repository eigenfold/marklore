#!/usr/bin/env bash
# Offline smoke test for tests/e2e/swap-after-verify.sh using fake ssh/scp on
# PATH and a scratch owner directory under mktemp -d (never real ssh or real install).
#   bash tests/e2e/swap-smoke.sh                 test tests/e2e/swap-after-verify.sh
#   bash tests/e2e/swap-smoke.sh path/to/copy.sh test another copy (e.g. mutation check)
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_SCRIPT="${1:-$HERE/swap-after-verify.sh}"
if [[ ! -f "$SRC_SCRIPT" ]]; then
  echo "swap-smoke: script not found: $SRC_SCRIPT" >&2
  exit 2
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Stage env.sh and the script under $work/e2e without any local.env so unset-var
# cases never pick up an untracked tests/e2e/local.env from a developer checkout.
stage="$work/e2e"
fakebin="$work/bin"
mkdir -p "$stage" "$fakebin"
cp "$HERE/env.sh" "$stage/env.sh"
cp "$SRC_SCRIPT" "$stage/swap-after-verify.sh"
SCRIPT="$stage/swap-after-verify.sh"

cat > "$fakebin/ssh" <<'EOF'
#!/usr/bin/env bash
printf 'ssh %s\n' "$*" >> "$FAKE_CALLS_LOG"
cmd="${*: -1}"
if [[ "$cmd" == *"git log"* ]]; then
  printf '%s\n' "$FAKE_REMOTE_HEAD"
  exit 0
fi
if [[ "$cmd" == *"cargo xwin build"* ]]; then
  if [[ -n "${FAKE_BUILD_ERR:-}" ]]; then
    printf '%s\n' "$FAKE_BUILD_ERR"
  fi
  cnt="${FAKE_CLICK_CELL_COUNT:-0}"
  printf '%s\n' "$cnt"
  [[ "$cnt" == "0" ]] && exit 1
  exit 0
fi
echo "unexpected fake ssh command: $cmd" >&2
exit 99
EOF

cat > "$fakebin/scp" <<'EOF'
#!/usr/bin/env bash
printf 'scp %s\n' "$*" >> "$FAKE_CALLS_LOG"
dst="${*: -1}"
printf '%s\n' "$dst" > "$FAKE_SCP_DST"
cp "$FAKE_PLAIN_EXE" "$dst"
EOF

chmod +x "$fakebin/ssh" "$fakebin/scp" "$SCRIPT"

# Obtain an already-exited PID so `kill -0 "$DEAD_PID"` returns false immediately.
(exit 0) &
DEAD_PID=$!
wait "$DEAD_PID" 2>/dev/null || true

unset MARKLORE_OWNER_EXE_DIR MARKLORE_E2E_OUT MARKLORE_BUILD_HOST MARKLORE_REMOTE_REPO \
      MARKLORE_RUST_ENV MARKLORE_GATE_EXE MARKLORE_PREV_EXE MARKLORE_ROUNDTRIP_EXE \
      MARKLORE_REMOTE_GIT MARKLORE_FONTS_DIR

export PATH="$fakebin:$PATH"
export MARKLORE_BUILD_HOST="fake-build-host"
export MARKLORE_REMOTE_REPO="/fake/remote/marklore-rust-gpui"
export MARKLORE_RUST_ENV="/fake/remote/rust-env.sh"
export FAKE_PLAIN_EXE="$work/plain-built.exe"
printf 'new-plain-exe-bytes\n' > "$FAKE_PLAIN_EXE"

MARKERS=(
  "identical 56 differ 0: 56/56"
  "RICH IDENTICAL"
  "settings: 18/18"
  "tabclick: OK"
  "BACKLINKS SAME"
  "clippy disallowed_methods errors: 0"
)

bad=0
ok_case() { echo "ok   $1"; }
fail_case() { echo "FAIL $1: $2"; bad=1; }

setup_case() {
  local name="$1"
  CASE_DIR="$work/case-$name"
  OWNER_DIR="$CASE_DIR/owner"
  OUT_DIR="$CASE_DIR/out"
  mkdir -p "$OWNER_DIR" "$OUT_DIR"
  printf 'old-installed-exe-bytes\n' > "$OWNER_DIR/marklore-gate.exe"
  export MARKLORE_E2E_OUT="$OUT_DIR"
  export MARKLORE_OWNER_EXE_DIR="$OWNER_DIR"
  export FAKE_CALLS_LOG="$CASE_DIR/calls.log"
  export FAKE_SCP_DST="$CASE_DIR/scp.dst"
  export FAKE_REMOTE_HEAD="abc1234"
  export FAKE_CLICK_CELL_COUNT="0"
  export FAKE_BUILD_ERR=""
  : > "$FAKE_CALLS_LOG"
}

write_full_log() {
  local dst="$1"
  local skip_idx="${2:--1}"
  local extra="${3:-}"
  : > "$dst"
  local i
  for i in "${!MARKERS[@]}"; do
    [[ "$i" == "$skip_idx" ]] && continue
    printf '%s\n' "${MARKERS[$i]}" >> "$dst"
  done
  [[ -n "$extra" ]] && printf '%s\n' "$extra" >> "$dst"
}

assert_no_swap() {
  local label="$1"
  local cur
  cur="$(cat "$OWNER_DIR/marklore-gate.exe")"
  if [[ "$cur" != "old-installed-exe-bytes" ]]; then
    fail_case "$label" "marklore-gate.exe was modified ($cur)"
    return
  fi
  if [[ -e "$OWNER_DIR/marklore-gate-old.exe" || -e "$OWNER_DIR/new.tmp" ]]; then
    fail_case "$label" "unexpected backup or temp file created"
    return
  fi
  ok_case "$label"
}

# 1. Passing verify log at matching REV swaps in order (new.tmp -> marklore-gate-old.exe -> marklore-gate.exe).
setup_case "pass"
write_full_log "$OUT_DIR/verify-abc1234.log"
if ! bash "$SCRIPT" abc1234 "$DEAD_PID" -; then
  fail_case "passing-log-swaps" "expected exit 0"
elif [[ "$(cat "$OWNER_DIR/marklore-gate.exe")" != "new-plain-exe-bytes" ]]; then
  fail_case "passing-log-swaps" "marklore-gate.exe does not hold new exe bytes"
elif [[ "$(cat "$OWNER_DIR/marklore-gate-old.exe" 2>/dev/null || true)" != "old-installed-exe-bytes" ]]; then
  fail_case "passing-log-swaps" "marklore-gate-old.exe does not hold previous exe bytes"
elif [[ -e "$OWNER_DIR/new.tmp" ]]; then
  fail_case "passing-log-swaps" "new.tmp was not renamed away"
elif [[ "$(cat "$FAKE_SCP_DST" 2>/dev/null || true)" != "$OWNER_DIR/new.tmp" ]]; then
  fail_case "passing-log-swaps" "scp did not stage to new.tmp first"
else
  ok_case "passing-log-swaps"
fi

# 2. Missing any single marker must NOT swap.
for idx in "${!MARKERS[@]}"; do
  label="missing-marker-$((idx + 1))"
  setup_case "$label"
  write_full_log "$OUT_DIR/verify-abc1234.log" "$idx"
  bash "$SCRIPT" abc1234 "$DEAD_PID" - >/dev/null 2>&1 || true
  if [[ -s "$FAKE_CALLS_LOG" ]]; then
    fail_case "$label" "ssh/scp should not run when marker $((idx + 1)) is missing"
  else
    assert_no_swap "$label"
  fi
done

# 3. Failure tokens in an otherwise passing log must NOT swap.
for tok in "FAILED" "BUILD FAILED" "ARCH FAIL"; do
  slug="${tok// /-}"
  label="log-has-$slug"
  setup_case "$label"
  write_full_log "$OUT_DIR/verify-abc1234.log" -1 "test result: $tok"
  bash "$SCRIPT" abc1234 "$DEAD_PID" - >/dev/null 2>&1 || true
  if [[ -s "$FAKE_CALLS_LOG" ]]; then
    fail_case "$label" "ssh/scp should not run when log contains $tok"
  else
    assert_no_swap "$label"
  fi
done

# 4. Remote checkout at another revision must NOT swap.
setup_case "wrong-rev"
write_full_log "$OUT_DIR/verify-abc1234.log"
export FAKE_REMOTE_HEAD="9999999"
bash "$SCRIPT" abc1234 "$DEAD_PID" - >/dev/null 2>&1 || true
if [[ -f "$FAKE_SCP_DST" ]]; then
  fail_case "remote-wrong-rev" "scp should not run when remote HEAD != REV"
else
  assert_no_swap "remote-wrong-rev"
fi

# 4b. A test build (click-cell present) must NOT swap.
for variant in shot-build; do
  setup_case "$variant"
  write_full_log "$OUT_DIR/verify-abc1234.log"
  export FAKE_CLICK_CELL_COUNT="3"
  bash "$SCRIPT" abc1234 "$DEAD_PID" - >/dev/null 2>&1 || true
  if [[ -f "$FAKE_SCP_DST" ]]; then
    fail_case "$variant" "scp should not run for a $variant"
  else
    assert_no_swap "$variant"
  fi
done

# 5. Unset owner folder, missing owner folder, and folder without marklore-gate.exe must be refused (non-zero).
setup_case "unset-owner"
write_full_log "$OUT_DIR/verify-abc1234.log"
unset MARKLORE_OWNER_EXE_DIR
err="$(bash "$SCRIPT" abc1234 "$DEAD_PID" - 2>&1)"
rc=$?
if [[ "$rc" -eq 0 || -z "$err" || -s "$FAKE_CALLS_LOG" ]]; then
  fail_case "refuse-unset-owner" "expected non-zero refusal with message (rc=$rc, err=$err)"
else
  ok_case "refuse-unset-owner"
fi

setup_case "missing-owner-dir"
write_full_log "$OUT_DIR/verify-abc1234.log"
export MARKLORE_OWNER_EXE_DIR="$CASE_DIR/does-not-exist"
err="$(bash "$SCRIPT" abc1234 "$DEAD_PID" - 2>&1)"
rc=$?
if [[ "$rc" -eq 0 || -z "$err" || -s "$FAKE_CALLS_LOG" ]]; then
  fail_case "refuse-missing-owner-dir" "expected non-zero refusal with message (rc=$rc, err=$err)"
else
  ok_case "refuse-missing-owner-dir"
fi

setup_case "owner-dir-without-exe"
write_full_log "$OUT_DIR/verify-abc1234.log"
mkdir -p "$CASE_DIR/empty-owner"
export MARKLORE_OWNER_EXE_DIR="$CASE_DIR/empty-owner"
err="$(bash "$SCRIPT" abc1234 "$DEAD_PID" - 2>&1)"
rc=$?
if [[ "$rc" -eq 0 || -z "$err" || -s "$FAKE_CALLS_LOG" ]]; then
  fail_case "refuse-owner-dir-without-exe" "expected non-zero refusal with message (rc=$rc, err=$err)"
else
  ok_case "refuse-owner-dir-without-exe"
fi

if (( bad )); then
  echo "swap-smoke: FAILED"
  exit 1
fi
echo "swap-smoke: OK"
