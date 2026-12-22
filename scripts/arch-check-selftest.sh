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

# Owner path scoping: only exact owner paths from AGENTS.md#Mechanism Owners
# (`editor.rs`, `editor_savebase.rs`, `modes.rs`) are exempt from foreign-write;
# similarly named non-owner files (including under subfolders) must fail the check.
name="owner-paths"
root="$work/$name"
src="$root/crates/marklore-gate/src"
mkdir -p "$root/scripts" "$src/sub" "$root/crates/marklore-core"
cp "$SCRIPT" "$root/scripts/arch-check.sh"
: > "$root/crates/marklore-core/Cargo.toml"
cat > "$src/editor.rs" << 'EOF'
pub struct Editor {
    dirty: bool,
    doc_rev: u64,
}
impl Editor {
    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.doc_rev += 1;
    }
}
EOF
cat > "$src/editor_savebase.rs" << 'EOF'
use crate::editor::Editor;
fn owner_savebase(ed: &mut Editor) {
    ed.dirty = false;
}
EOF
cat > "$src/modes.rs" << 'EOF'
use crate::editor::Editor;
fn owner_modes(ed: &mut Editor) {
    ed.modes.source_pending = true;
}
EOF
printf 'pub struct Shell {\n}\n' > "$src/shell.rs"
cat > "$src/editor_other.rs" << 'EOF'
use crate::editor::Editor;
fn sneaky_editor(ed: &mut Editor) {
    ed.dirty = true;
    ed.doc_rev += 1;
}
EOF
cat > "$src/modes_other.rs" << 'EOF'
use crate::editor::Editor;
fn sneaky_modes(ed: &mut Editor) {
    ed.modes.source_pending = true;
    ed.modes.last_pane = ActivePane::Source;
}
EOF
cat > "$src/sub/editor.rs" << 'EOF'
use crate::editor::Editor;
fn nested_editor(ed: &mut Editor) {
    ed.dirty = true;
}
EOF
cat > "$src/sub/modes.rs" << 'EOF'
use crate::editor::Editor;
fn nested_modes(ed: &mut Editor) {
    ed.modes.last_synced_doc_rev = 1;
}
EOF
cat > "$root/scripts/arch-baseline.txt" << 'EOF'
# arch-check baseline
impl-files:Editor 1
impl-files:Shell 0
pub-fields:Editor 0
pub-fields:Shell 0
EOF
check_out="$(bash "$root/scripts/arch-check.sh" 2>&1)"
check_rc=$?
rm -f "$root/scripts/arch-baseline.txt"
bash "$root/scripts/arch-check.sh" --update > /dev/null 2>&1
got="$(grep -E '^(core-write|foreign-write|impl-files|pub-fields):' "$root/scripts/arch-baseline.txt" 2> /dev/null | grep -vE '^(impl-files|pub-fields):[A-Za-z]+ 0$' | sort)"
want="$(cat << 'EOF' | sort
foreign-write:crates/marklore-gate/src/editor_other.rs 2
foreign-write:crates/marklore-gate/src/modes_other.rs 2
foreign-write:crates/marklore-gate/src/sub/editor.rs 1
foreign-write:crates/marklore-gate/src/sub/modes.rs 1
impl-files:Editor 1
EOF
)"
if (( check_rc != 0 )) && [[ "$got" == "$want" ]]; then
  echo "ok   $name"
else
  echo "FAIL $name"
  if (( check_rc == 0 )); then
    echo "  expected arch-check.sh to fail on seeded non-owner writes, but it exited 0"
    echo "  output: $check_out"
  fi
  if [[ "$got" != "$want" ]]; then
    diff <([[ -n "$want" ]] && echo "$want") <([[ -n "$got" ]] && echo "$got") | sed -n 's/^</  expected /p; s/^>/  found    /p'
  fi
  bad=1
fi

if (( bad )); then echo "arch-check-selftest: FAILED"; exit 1; fi
echo "arch-check-selftest: OK"
