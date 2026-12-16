#!/usr/bin/env bash
# Runs the window suites with built executables and gives one verdict: the part of verify-all.sh that
# needs no build host. startup-time.sh is left out (timings on shared machines are noise).
# Usage: ci.sh  (MARKLORE_E2E_OUT and MARKLORE_GATE_EXE set; MARKLORE_FONTS_DIR for the settings goldens)
# Prints one line per suite and exits 1 when any suite differs from its expected files.
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"
require_vars MARKLORE_E2E_OUT MARKLORE_GATE_EXE
mkdir -p "$MARKLORE_E2E_OUT"

fails=0
report() { # suite ok|FAIL detail
  printf '%-9s %-4s %s\n' "$1" "$2" "$3"
  [ "$2" = ok ] || fails=$((fails + 1))
}
run() { # minutes suite-script [args]
  local min=$1; shift
  timeout "$((min * 60))" bash "$E2E_DIR/$@" 2>&1
}

# regress.sh prints "name: same/total" per suite and the links checksums against the wanted ones.
out=$(run 20 regress.sh)
bad=$(printf '%s\n' "$out" | grep -E '^[a-z0-9]+: [0-9]+/[0-9]+' | grep -vE ': ([0-9]+)/\1$')
links=$(printf '%s\n' "$out" | grep '^links: ')
want=$(printf '%s' "$links" | sed -E 's/.*\(want (.*)\)$/\1/')
got=$(printf '%s' "$links" | sed -E 's/^links: (.*) \(want .*$/\1/')
n=$(printf '%s\n' "$out" | grep -cE '^[a-z0-9]+: [0-9]+/[0-9]+')
if [ -z "$bad" ] && [ "$n" -ge 14 ] && [ -n "$links" ] && [ "$got" = "$want" ]; then
  report regress ok "$n suites, links same"
else
  report regress FAIL "$(printf '%s\n' "$bad" "${links:-links: no result}" | tr '\n' ' ')"
fi

out=$(run 20 parity.sh | tail -1)
case "$out" in "identical 56 differ 0:") report parity ok "$out" ;; *) report parity FAIL "$out" ;; esac

out=$(run 10 treeops-rich.sh | tail -1)
[ "$out" = "RICH IDENTICAL" ] && report treeops ok "$out" || report treeops FAIL "$out"

out=$(run 5 settings.sh | tail -1)
if [[ "$out" =~ ^settings:\ ([0-9]+)/([0-9]+)$ ]] && [ "${BASH_REMATCH[1]}" = "${BASH_REMATCH[2]}" ]; then
  report settings ok "$out"
else
  report settings FAIL "$out"
fi

out=$(run 5 tabclick.sh | tail -1)
[ "$out" = "tabclick: OK" ] && report tabclick ok "$out" || report tabclick FAIL "$out"

for m in picker repair remove; do run 5 bl-run.sh "$m" > /dev/null; done
B="$MARKLORE_E2E_OUT/backlinks/out" E="$E2E_DIR/fixtures/backlinks/expected" differ=""
cmp -s "$B/p1-pick.md" "$E/expected-pick.md" || differ="$differ pick"
cmp -s "$B/r1-relocate.md" "$E/expected-relocate.md" || differ="$differ relocate"
cmp -s "$B/r2-remove.md" "$E/expected-remove.md" || differ="$differ remove"
[ -z "$differ" ] && report backlinks ok "pick, relocate, remove same" || report backlinks FAIL "differ:$differ"

[ "$fails" -eq 0 ] && echo "E2E PASS" || echo "E2E FAIL ($fails suites)"
[ "$fails" -eq 0 ]
