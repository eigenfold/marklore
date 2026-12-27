#!/usr/bin/env bash
# Self-test for scripts/arch-check.sh. Each case under scripts/arch-fixtures/ is
# a small crates/marklore-gate/src tree (src/) and expect.txt: the exact
# core-write, foreign-write, impl-files and pub-fields entries the check must find
# there (impl-files and pub-fields entries of 0 are left out). The check runs on a copy of the case
# with --update and no baseline, which writes every count it finds.
#   bash scripts/arch-check-selftest.sh                       test scripts/arch-check.sh
#   bash scripts/arch-check-selftest.sh path/to/arch-check.sh  test another version
set -uo pipefail

HERE="$(CDPATH= cd -- "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 1
SCRIPT="${1:-$HERE/arch-check.sh}"
make_work_dir() {
  local raw resolved
  raw="$(mktemp -d)" || { echo "arch-check-selftest: failed to create temp directory" >&2; return 1; }
  if [[ -z "$raw" || ! -d "$raw" ]]; then
    echo "arch-check-selftest: temp directory does not exist: $raw" >&2
    return 1
  fi
  # As a POSIX path: a TMPDIR like C:/x would put a colon into PATH below.
  resolved="$(CDPATH= cd -- "$raw" && pwd)" || {
    rm -rf -- "$raw"
    echo "arch-check-selftest: failed to resolve temp directory: $raw" >&2
    return 1
  }
  if [[ -z "$resolved" || ! -d "$resolved" || "$resolved" == *$'\n'* ]]; then
    rm -rf -- "$raw"
    echo "arch-check-selftest: invalid resolved temp directory: $resolved" >&2
    return 1
  fi
  printf '%s\n' "$resolved"
}
work="$(make_work_dir)" || exit 1
if [[ -z "$work" || ! -d "$work" ]]; then
  echo "arch-check-selftest: invalid work directory: $work" >&2
  exit 1
fi
trap 'rm -rf -- "$work"' EXIT
# The scripts run below change folder: a relative TMPDIR would point nowhere there.
export TMPDIR="$work"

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

# Duplicate baseline key must fail both check and --update, naming file and key.
name="duplicate-baseline-key"
root="$work/$name"
src="$root/crates/marklore-gate/src"
mkdir -p "$root/scripts" "$src" "$root/crates/marklore-core"
cp "$SCRIPT" "$root/scripts/arch-check.sh"
: > "$root/crates/marklore-core/Cargo.toml"
printf 'pub struct Editor {\n}\n' > "$src/editor.rs"
printf 'pub struct Shell {\n}\n' > "$src/shell.rs"
cat > "$root/scripts/arch-baseline.txt" << 'EOF'
# arch-check baseline
impl-files:Editor 0
impl-files:Editor 1
EOF
dup_chk_out="$(bash "$root/scripts/arch-check.sh" 2>&1)"
dup_chk_rc=$?
dup_upd_out="$(bash "$root/scripts/arch-check.sh" --update 2>&1)"
dup_upd_rc=$?
if (( dup_chk_rc != 0 && dup_upd_rc != 0 )) \
  && [[ "$dup_chk_out" == *"arch-baseline.txt"* && "$dup_chk_out" == *"duplicate baseline key 'impl-files:Editor'"* ]] \
  && [[ "$dup_upd_out" == *"arch-baseline.txt"* && "$dup_upd_out" == *"duplicate baseline key 'impl-files:Editor'"* ]]; then
  echo "ok   $name"
else
  echo "FAIL $name"
  echo "  check rc=$dup_chk_rc out=$dup_chk_out"
  echo "  update rc=$dup_upd_rc out=$dup_upd_out"
  bad=1
fi

# Write/body scan error during body() must fail arch-check.sh rather than passing silently.
name="body-write-error"
root="$work/$name"
src="$root/crates/marklore-gate/src"
shim="$work/awk-shim"
mkdir -p "$root/scripts" "$src" "$root/crates/marklore-core" "$shim"
cp "$SCRIPT" "$root/scripts/arch-check.sh"
: > "$root/crates/marklore-core/Cargo.toml"
printf 'pub struct Editor {\n}\n' > "$src/editor.rs"
printf 'pub struct Shell {\n}\n' > "$src/shell.rs"
cat > "$root/scripts/arch-baseline.txt" << 'EOF'
# arch-check baseline
impl-files:Editor 0
impl-files:Shell 0
pub-fields:Editor 0
pub-fields:Shell 0
EOF
real_awk="$(command -v awk)"
cat > "$shim/awk" << EOF
#!/usr/bin/env bash
for a in "\$@"; do
  if [[ "\$a" == *"function scan_mod"* ]]; then
    exit 2
  fi
done
exec "$real_awk" "\$@"
EOF
chmod +x "$shim/awk"
body_err_out="$(PATH="$shim:$PATH" bash "$root/scripts/arch-check.sh" 2>&1)"
body_err_rc=$?
if (( body_err_rc != 0 )) && [[ "$body_err_out" == *"body scan failed"* ]]; then
  echo "ok   $name"
else
  echo "FAIL $name"
  echo "  rc=$body_err_rc out=$body_err_out"
  bad=1
fi

# Leading zeros in arch-baseline.txt must be read as decimal (010 == 10, 08 == 8), not octal.
name="leading-zero-baseline"
root="$work/$name"
src="$root/crates/marklore-gate/src"
mkdir -p "$root/scripts" "$src" "$root/crates/marklore-core"
cp "$SCRIPT" "$root/scripts/arch-check.sh"
: > "$root/crates/marklore-core/Cargo.toml"
printf 'pub struct Editor {\n}\n' > "$src/editor.rs"
printf 'pub struct Shell {\n}\n' > "$src/shell.rs"
cat > "$src/fx.rs" << 'EOF'
fn writes() {
    let _ = std::fs::write("a", b"1");
    let _ = std::fs::write("a", b"2");
    let _ = std::fs::write("a", b"3");
    let _ = std::fs::write("a", b"4");
    let _ = std::fs::write("a", b"5");
    let _ = std::fs::write("a", b"6");
    let _ = std::fs::write("a", b"7");
    let _ = std::fs::write("a", b"8");
    let _ = std::fs::write("a", b"9");
}
EOF
cat > "$root/scripts/arch-baseline.txt" << 'EOF'
# arch-check baseline
disk:crates/marklore-gate/src/fx.rs 010
impl-files:Editor 0
impl-files:Shell 0
pub-fields:Editor 0
pub-fields:Shell 0
EOF
lz_ok_out="$(bash "$root/scripts/arch-check.sh" 2>&1)"
lz_ok_rc=$?
cat > "$root/scripts/arch-baseline.txt" << 'EOF'
# arch-check baseline
disk:crates/marklore-gate/src/fx.rs 08
impl-files:Editor 0
impl-files:Shell 0
pub-fields:Editor 0
pub-fields:Shell 0
EOF
lz_fail_out="$(bash "$root/scripts/arch-check.sh" 2>&1)"
lz_fail_rc=$?
if (( lz_ok_rc == 0 && lz_fail_rc != 0 )) && [[ "$lz_fail_out" == *"grew 8 -> 9"* ]]; then
  echo "ok   $name"
else
  echo "FAIL $name"
  echo "  010 rc=$lz_ok_rc out=$lz_ok_out"
  echo "  08 rc=$lz_fail_rc out=$lz_fail_out"
  bad=1
fi

# When testing the repository's own scripts, also exercise design-lint.sh, check.sh baselines, and merge-fixup.sh.
if [[ "$SCRIPT" == "$HERE/arch-check.sh" ]]; then
  # design-lint.sh: duplicate key names file & key; leading zero 010 and 08 parsed as decimal.
  dl_src="$work/dl-src"
  mkdir -p "$dl_src"
  cat > "$dl_src/sample.rs" << 'EOF'
fn paint() {
    let _ = px(3);
    let _ = px(5);
    let _ = px(6);
    let _ = px(7);
    let _ = px(9);
    let _ = px(10);
    let _ = px(11);
    let _ = px(13);
    let _ = px(14);
}
EOF
  printf 'total 1\ntotal 2\n' > "$work/dl-dup.txt"
  dl_dup_out="$(bash "$HERE/design-lint.sh" --dir "$dl_src" --baseline "$work/dl-dup.txt" --quiet 2>&1)"
  dl_dup_rc=$?
  printf 'total 010\n' > "$work/dl-010.txt"
  dl_010_out="$(bash "$HERE/design-lint.sh" --dir "$dl_src" --baseline "$work/dl-010.txt" --quiet 2>&1)"
  dl_010_rc=$?
  printf 'total 08\n' > "$work/dl-08.txt"
  dl_08_out="$(bash "$HERE/design-lint.sh" --dir "$dl_src" --baseline "$work/dl-08.txt" --quiet 2>&1)"
  dl_08_rc=$?
  if (( dl_dup_rc != 0 && dl_010_rc == 0 && dl_08_rc != 0 )) \
    && [[ "$dl_dup_out" == *"dl-dup.txt"* && "$dl_dup_out" == *"duplicate baseline key 'total'"* ]] \
    && [[ "$dl_08_out" == *"rose above baseline (8)"* ]]; then
    echo "ok   design-lint-baseline-checks"
  else
    echo "FAIL design-lint-baseline-checks"
    echo "  dup rc=$dl_dup_rc out=$dl_dup_out"
    echo "  010 rc=$dl_010_rc out=$dl_010_out"
    echo "  08 rc=$dl_08_rc out=$dl_08_out"
    bad=1
  fi

  # design-lint.sh: Finding 4 (cast word boundary, InputTextSize::Fixed, IconSpec not flagged) and Finding 5 (spaces in paths).
  dl_ts="$work/dl ts with spaces"
  mkdir -p "$dl_ts"
  cat > "$dl_ts/cases with space.rs" << 'EOF'
fn a() { let _ = div().text_size(px(12 as f32)); }
fn b() -> InputTextSize { InputTextSize::Fixed { size: 12.0, line_height: 16.0 } }
fn ok_icon() -> IconSpec { IconSpec { size: px(16.0) } }
EOF
  dl_ts_out="$(bash "$HERE/design-lint.sh" --dir "$dl_ts" --baseline none --quiet 2>&1)"
  dl_ts_rc=$?
  if (( dl_ts_rc != 0 )) \
    && [[ "$dl_ts_out" == *"cases with space.rs:1 [text-size]:"* ]] \
    && [[ "$dl_ts_out" == *"cases with space.rs:2 [text-size]:"* ]] \
    && [[ "$dl_ts_out" != *"cases with space.rs:3 "* ]]; then
    echo "ok   design-lint-text-size-and-spaces"
  else
    echo "FAIL design-lint-text-size-and-spaces"
    echo "  rc=$dl_ts_rc out=$dl_ts_out"
    bad=1
  fi
  dl_sp="$work/dl clean spaces"
  mkdir -p "$dl_sp"
  printf 'fn ok() -> IconSpec { IconSpec { size: px(16.0) } }\n' > "$dl_sp/icon ok.rs"
  dl_sp_out="$(bash "$HERE/design-lint.sh" --dir "$dl_sp" --baseline none --quiet 2>&1)"
  dl_sp_rc=$?
  if (( dl_sp_rc == 0 )); then
    echo "ok   design-lint-clean-spaces"
  else
    echo "FAIL design-lint-clean-spaces"
    echo "  rc=$dl_sp_rc out=$dl_sp_out"
    bad=1
  fi

  # check.sh baselines_shrink_only: duplicate baseline key must fail naming file and key.
  ck_repo="$work/ck-repo"
  mkdir -p "$ck_repo/scripts"
  cp "$HERE/check.sh" "$ck_repo/scripts/check.sh"
  printf '# b\nfoo 2\n' > "$ck_repo/scripts/sample-baseline.txt"
  git -C "$ck_repo" init -q
  git -C "$ck_repo" config user.name "selftest"
  git -C "$ck_repo" config user.email "selftest@example.invalid"
  git -C "$ck_repo" config core.autocrlf false
  git -C "$ck_repo" add -- scripts/check.sh scripts/sample-baseline.txt
  git -C "$ck_repo" commit -q --no-verify -m "base"
  printf '# b\nfoo 2\nfoo 1\n' > "$ck_repo/scripts/sample-baseline.txt"
  ck_out="$(cd "$ck_repo" && bash -c '
    set -u
    logs="$(mktemp -d)" || exit 9
    trap "rm -rf \"$logs\"" EXIT
    base_ref=HEAD
    eval "$(sed -n "/^baselines_shrink_only()/,/^}/p" scripts/check.sh)"
    baselines_shrink_only
  ' 2>&1)"
  ck_rc=$?
  if (( ck_rc != 0 )) && [[ "$ck_out" == *"scripts/sample-baseline.txt"* && "$ck_out" == *"duplicate key 'foo'"* ]]; then
    echo "ok   check-sh-duplicate-baseline"
  else
    echo "FAIL check-sh-duplicate-baseline"
    echo "  rc=$ck_rc out=$ck_out"
    bad=1
  fi

  # merge-fixup.sh: backslash in TMPDIR must not corrupt awk path.
  mf_tmp="$work/mf\\tdir"
  mkdir -p "$mf_tmp"
  if TMPDIR="$mf_tmp" bash "$HERE/merge-fixup-smoke.sh" > "$work/mf.out" 2>&1; then
    echo "ok   merge-fixup-tmpdir-backslash"
  else
    echo "FAIL merge-fixup-tmpdir-backslash"
    sed 's/^/  /' "$work/mf.out"
    bad=1
  fi

  # Missing/unwritable TMPDIR must fail before running tests.
  bad_tmp_out="$(TMPDIR="$work/no-such-tmpdir" bash "$HERE/arch-check-selftest.sh" 2>&1)"
  bad_tmp_rc=$?
  if (( bad_tmp_rc != 0 )) && [[ "$bad_tmp_out" != *"ok   "* ]]; then
    echo "ok   selftest-bad-tmpdir"
  else
    echo "FAIL selftest-bad-tmpdir"
    echo "  rc=$bad_tmp_rc out=$bad_tmp_out"
    bad=1
  fi

  # Relative TMPDIR with non-empty CDPATH must return a single valid directory path.
  mkdir -p "$work/reltmp"
  rel_cd_out="$(cd "$work" && CDPATH=. TMPDIR=reltmp bash -c '
    set -uo pipefail
    eval "$(sed -n "/^make_work_dir()/,/^}/p" "'"$HERE"'/arch-check-selftest.sh")"
    make_work_dir
  ' 2>&1)"
  rel_cd_rc=$?
  if (( rel_cd_rc == 0 )) && [[ -n "$rel_cd_out" && "$rel_cd_out" != *$'\n'* && -d "$rel_cd_out" ]]; then
    rm -rf -- "$rel_cd_out"
    echo "ok   selftest-relative-tmpdir-cdpath"
  else
    echo "FAIL selftest-relative-tmpdir-cdpath"
    echo "  rc=$rel_cd_rc out=$rel_cd_out"
    [[ -n "$rel_cd_out" && "$rel_cd_out" != *$'\n'* && -d "$rel_cd_out" ]] && rm -rf -- "$rel_cd_out"
    bad=1
  fi
fi

if (( bad )); then echo "arch-check-selftest: FAILED"; exit 1; fi
echo "arch-check-selftest: OK"
