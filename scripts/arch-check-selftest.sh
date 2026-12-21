#!/usr/bin/env bash
# Self-test for scripts/arch-check.sh. Each case under scripts/arch-fixtures/ is
# a small crates/marklore-gate/src tree (src/) and expect.txt: the exact
# core-write, foreign-write, impl-files and pub-fields entries the check must find
# there (impl-files and pub-fields entries of 0 are left out). The check runs on a copy of the case
# with --update and no baseline, which writes every count it finds.
#   bash scripts/arch-check-selftest.sh                       test scripts/arch-check.sh
#   bash scripts/arch-check-selftest.sh path/to/arch-check.sh  test another version
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="${1:-$HERE/arch-check.sh}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

bad=0
for dir in "$HERE"/arch-fixtures/*/; do
  name="$(basename "$dir")"
  root="$work/$name"
  src="$root/crates/marklore-gate/src"
  mkdir -p "$root/scripts" "$src" "$root/crates/marklore-core"
  cp "$SCRIPT" "$root/scripts/arch-check.sh"
  : > "$root/crates/marklore-core/Cargo.toml"
  cp -R "$dir/src/." "$src/"
  [[ -f "$src/editor.rs" ]] || printf 'pub struct Editor {\n}\n' > "$src/editor.rs"
  [[ -f "$src/shell.rs" ]] || printf 'pub struct Shell {\n}\n' > "$src/shell.rs"
  bash "$root/scripts/arch-check.sh" --update > /dev/null 2>&1
  got="$(grep -E '^(core-write|foreign-write|impl-files|pub-fields):' "$root/scripts/arch-baseline.txt" 2> /dev/null | grep -vE '^(impl-files|pub-fields):[A-Za-z]+ 0$' | sort)"
  want="$(grep -vE '^(#|[[:space:]]*$)' "$dir/expect.txt" | sort)"
  if [[ "$got" == "$want" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name"
    diff <([[ -n "$want" ]] && echo "$want") <([[ -n "$got" ]] && echo "$got") | sed -n 's/^</  expected /p; s/^>/  found    /p'
    bad=1
  fi
done

if (( bad )); then echo "arch-check-selftest: FAILED"; exit 1; fi
echo "arch-check-selftest: OK"
