#!/usr/bin/env bash
# Syncs local main to the remote build host, builds the shot exe and
# roundtrip-check once, runs unit tests, and copies both exes to the configured paths.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"
require_vars MARKLORE_BUILD_HOST MARKLORE_REMOTE_GIT MARKLORE_REMOTE_REPO MARKLORE_RUST_ENV MARKLORE_E2E_OUT MARKLORE_GATE_EXE

ROUNDTRIP_EXE="${MARKLORE_ROUNDTRIP_EXE:-$MARKLORE_E2E_OUT/roundtrip-check.exe}"
mkdir -p "$MARKLORE_E2E_OUT" "$(dirname "$MARKLORE_GATE_EXE")" "$(dirname "$ROUNDTRIP_EXE")"

for i in 1 2 3 4; do
  GIT_SSH_COMMAND="ssh -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=30 -o ServerAliveCountMax=4" \
    timeout 300 git -C "$REPO_ROOT" push -q "$MARKLORE_REMOTE_GIT" main:refs/heads/incoming && break
  [ "$i" = 4 ] && exit 1
  sleep 8
done

for i in 1 2 3 4; do
  ssh -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=30 -o ServerAliveCountMax=4 "$MARKLORE_BUILD_HOST" \
    "cd '$MARKLORE_REMOTE_REPO' && if git rev-parse -q --verify incoming >/dev/null; then git diff --no-renames --name-only --diff-filter=D HEAD incoming | xargs -r rm -f; git reset -q --soft incoming && git reset -q && git branch -q -D incoming && git checkout -q -- .; fi; git log --oneline -1" && break
  sleep 8
done

out=$(for i in 1; do
  ssh -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=30 -o ServerAliveCountMax=4 "$MARKLORE_BUILD_HOST" \
    "cd '$MARKLORE_REMOTE_REPO' && . '$MARKLORE_RUST_ENV' && W=target/x86_64-pc-windows-msvc/gate && rm -f \$W/marklore-gate.exe \$W/roundtrip-check.exe && cargo xwin build -q --profile gate -p marklore-core --bin roundtrip-check --target x86_64-pc-windows-msvc 2>&1 | grep -E '^(warning|error)' | sort | uniq -c; cargo xwin build -q --profile gate -p marklore-gate --target x86_64-pc-windows-msvc --features shot 2>&1 | grep -E '^(warning|error)' | sort | uniq -c; ls -l \$W/*.exe | awk '{print \$6, \$7, \$8, \$9}'; cargo test -q -p marklore-core 2>&1 | grep -E 'test result|FAILED|panicked' | grep -v ' 0 passed'; cargo test -q -p marklore-gate --features shot 2>&1 | grep -E 'test result|FAILED|panicked' | grep -v ' 0 passed'; echo BUILD-DONE" && break
  sleep 8
done)

echo "$out" | grep -v BUILD-DONE
echo "$out" | grep -q "marklore-gate.exe" || { echo "BUILD FAILED"; exit 1; }

scp -q "$MARKLORE_BUILD_HOST:$MARKLORE_REMOTE_REPO/target/x86_64-pc-windows-msvc/gate/marklore-gate.exe" "$MARKLORE_GATE_EXE" && \
  scp -q "$MARKLORE_BUILD_HOST:$MARKLORE_REMOTE_REPO/target/x86_64-pc-windows-msvc/gate/roundtrip-check.exe" "$ROUNDTRIP_EXE" && \
  ls -l "$MARKLORE_GATE_EXE" "$ROUNDTRIP_EXE" | awk '{print $6, $7, $8, $9}'
