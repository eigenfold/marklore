#!/usr/bin/env bash
# Self-test for scripts/arch-check.sh. Each case under scripts/arch-fixtures/ is
# a small crates/marklore-gate/src tree (src/) and expect.txt: the exact
# core-write, foreign-write, block-render, impl-files and pub-fields entries the
# check must find there (impl-files and pub-fields entries of 0 are left out). The check runs on a copy of the case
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

# The script under test in ROOT, where the crate map is no concern of the fixtures.
put_script() {
  cp "$SCRIPT" "$1/scripts/arch-check.sh"
  printf 'exit 0;\n' > "$1/scripts/arch-map.pl"
}

bad=0
for dir in "$HERE"/arch-fixtures/*/; do
  name="$(basename "$dir")"
  root="$work/$name"
  src="$root/crates/marklore-gate/src"
  mkdir -p "$root/scripts" "$src" "$root/crates/marklore-core"
  put_script "$root"
  : > "$root/crates/marklore-core/Cargo.toml"
  cp -R "$dir/src/." "$src/"
  [[ -f "$src/editor.rs" ]] || printf 'pub struct Editor {\n}\n' > "$src/editor.rs"
  [[ -f "$src/shell.rs" ]] || printf 'pub struct Shell {\n}\n' > "$src/shell.rs"
  bash "$root/scripts/arch-check.sh" --update > /dev/null 2>&1
  got="$(grep -E '^(core-write|foreign-write|block-render|impl-files|pub-fields):' "$root/scripts/arch-baseline.txt" 2> /dev/null | grep -vE '^(impl-files|pub-fields):[A-Za-z]+ 0$' | sort)"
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
put_script "$root"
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
got="$(grep -E '^(core-write|foreign-write|block-render|impl-files|pub-fields):' "$root/scripts/arch-baseline.txt" 2> /dev/null | grep -vE '^(impl-files|pub-fields):[A-Za-z]+ 0$' | sort)"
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
put_script "$root"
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

# Without the script that draws the crate map, the map is not checked: that must fail.
name="missing-arch-map"
mv "$root/scripts/arch-map.pl" "$root/scripts/arch-map.gone"
printf '# arch-check baseline\nimpl-files:Editor 0\n' > "$root/scripts/arch-baseline.txt"
map_out="$(bash "$root/scripts/arch-check.sh" 2>&1)"
map_rc=$?
if (( map_rc != 0 )) && [[ "$map_out" == *"arch-map.pl did not run"* ]]; then
  echo "ok   $name"
else
  echo "FAIL $name"
  echo "  rc=$map_rc out=$map_out"
  bad=1
fi

# Write/body scan error during body() must fail arch-check.sh rather than passing silently.
name="body-write-error"
root="$work/$name"
src="$root/crates/marklore-gate/src"
shim="$work/awk-shim"
mkdir -p "$root/scripts" "$src" "$root/crates/marklore-core" "$shim"
put_script "$root"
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
put_script "$root"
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

  # design-lint.sh: the counted categories, the skipped modules and the baseline.
  dl_check() { # name, ok|bad, baseline, dir, then what the output has (or, after a `!`, has not)
    local name="$1" want="$2" base="$3" dir="$4" out rc=0 part ok=1
    shift 4
    out="$(bash "$HERE/design-lint.sh" --dir "$dir" --baseline "$base" 2>&1)" || rc=$?
    if [[ "$want" == ok ]]; then (( rc == 0 )) || ok=0; else (( rc != 0 )) || ok=0; fi
    for part in "$@"; do
      if [[ "$part" == '!'* ]]; then
        [[ "$out" != *"${part#!}"* ]] || ok=0
      else
        [[ "$out" == *"$part"* ]] || ok=0
      fi
    done
    if (( ok )); then
      echo "ok   $name"
    else
      echo "FAIL $name"
      echo "  rc=$rc out=$out"
      bad=1
    fi
  }
  dl_cat="$work/dl-categories"
  mkdir -p "$dl_cat"
  cat > "$dl_cat/sample_chrome.rs" << 'EOF'
// rgb(0x112233) ignored comment
fn draw() {
    let c = rgb(0x112233);
    let f = "Microsoft YaHei";
    let d = div().rounded(px(6.0)).shadow(vec![BoxShadow {
        color: c,
        offset: point(px(0.0), px(5.0)),
        blur_radius: px(12.0),
        spread_radius: px(0.0),
        inset: false,
    }]);
    let _t = std::time::Duration::from_millis(150);
    let _ok = px(8.0);
    let _ = (f, d);
}
#[cfg(test)]
mod tests {
    fn ignored() { let _ = rgb(0xffffff); }
}
EOF
  printf 'fn body() { let _ = (rgb(0x111111), "Consolas", px(5.0)); }\n' > "$dl_cat/rawdraw.rs"
  printf 'total 6\n' > "$work/dl-6.txt"
  printf 'total 5\n' > "$work/dl-5.txt"
  printf 'total=6\n' > "$work/dl-legacy.txt"
  dl_check design-lint-categories ok "$work/dl-6.txt" "$dl_cat" \
    '[color]:' '[font]:' '[radius]:' '[shadow]:' '[duration]:' '[off-grid]:' 'TOTAL: 6' '!rawdraw.rs'
  dl_check design-lint-above-baseline bad "$work/dl-5.txt" "$dl_cat" 'rose above baseline (5)'
  dl_check design-lint-baseline-form bad "$work/dl-legacy.txt" "$dl_cat" 'invalid baseline line'

  # design-lint.sh: a 2 px border fails whatever the baseline says; the image drop zone and a comment do not.
  dl_border="$work/dl-border"
  mkdir -p "$dl_border"
  printf 'fn zone() { div().border_2(); } // border_2()\n' > "$dl_border/imginsert.rs"
  dl_check design-lint-border-allowed ok none "$dl_border"
  printf 'fn ring() { div().border_2(); }\n' | tee "$dl_border/popup.rs" > "$dl_border/tree.rs"
  dl_check design-lint-border bad none "$dl_border" 'popup.rs: [border-2]' 'tree.rs: [border-2]' '!imginsert.rs: [border-2]'

  # design-lint.sh: a literal text size, in body modules too, and in a path with spaces.
  dl_text="$work/dl text sizes"
  mkdir -p "$dl_text"
  printf 'fn ok() { let _ = div().text_size(px(12.0)); }\n' > "$dl_text/shell_style.rs"
  cat > "$dl_text/ok comment test.rs" << 'EOF'
// div().text_size(px(12.0))
fn from_a_style(s: &TextStyle) -> TextStyle { TextStyle { size: s.size * 0.85, ..s.clone() } }
fn share(s: &TextStyle) -> Div { let font_size = 0.85; div().text_size(s.size * font_size) }
fn bytes(note: &mut Note) -> IconData { note.size = 0; IconData { width: 1, size: 4 } }
fn title(ui: &UiScale) -> InputTextSize {
    InputTextSize::Fixed {
        size: 0.85
            * ui.md.size,
        line_height: ui.md.line_height,
    }
}
#[cfg(test)]
mod tests { fn t() { let _ = div().text_size(px(11.0)); } }
EOF
  dl_check design-lint-text-size-clean ok none "$dl_text"
  cat > "$dl_text/bad forms.rs" << 'EOF'
const LABEL: f32 = 11.0;
fn a() { let _ = div().text_size(px(12.0)); }
fn b(s: &mut S) { s.size = px(13.0); }
fn c(w: &mut W) { w.set_text_style(Some(14.0)); }
fn d() -> T { T { font_size: px(13.0) } }
fn e(w: &W) { w.shape_line(s, px(16.0), &runs, None); }
fn f() { let s = px(LABEL); w.shape_line(t, s, &runs, None); }
fn g() { let _ = div().text_size(gpui::px(12.0)); }
fn h() -> TextStyle { TextStyle { size: gpui::px(14.0) } }
fn i() { let _ = w.shape_text(t, px(15.0), &runs, None, None); }
fn j() { let _ = div().text_size(px(12 as f32)); }
fn k() -> InputTextSize { InputTextSize::Fixed { size: 12.0, line_height: 16.0 } }
fn l() -> Self { Self { size: px(12.0) } }
fn m() { let _ = (div().text_size(style.size), div().text_size(px(12.0))); }
fn n() -> T { let size = px(12.0); T { font_size: size.into(), ..T::default() } }
fn o() -> T { let font_size = px(12.0); T { font_size, ..T::default() } }
fn p() { w.set_text_style(Some(InputTextSize::Fixed { line_height: 16.0, size: 12.0 })); }
fn q() -> RowLook { RowLook { size: 12.0, line_height, weight, ink } }
fn r() -> RowLook { let size = 12.0; RowLook { ink, size, line_height } }
fn s() -> T { let font_size = 12.0; T { font_size, ..T::default() } }
fn t() -> T { T { font_size: 12.0, ..T::default() } }
EOF
  dl_lines=()
  for n in {2..21}; do dl_lines+=("bad forms.rs:$n [text-size]:"); done
  dl_check design-lint-text-size-forms bad none "$dl_text" "${dl_lines[@]}" '!shell_style.rs:' '!ok comment test.rs:'

  # design-lint.sh: a call over several lines, the code after a test item, and files that are tests.
  dl_place="$work/dl-text-places"
  mkdir -p "$dl_place"
  printf 'fn body() { let _ = div().text_size(px(12.5)); }\n' > "$dl_place/rawdraw.rs"
  printf 'fn f() {\n    let _ = div()\n        .text_size(\n            px(12.0),\n        );\n}\n' > "$dl_place/multi.rs"
  cat > "$dl_place/after_test.rs" << 'EOF'
#[cfg(test)]
mod tests {
    fn t() { let _ = div().text_size(px(11.0)); }
}
#[cfg(all(test, feature = "shot"))]
fn helper() {
    let _ = div().text_size(px(9.0));
}
#[test]
fn alone() {
    let _ = div().text_size(px(11.0));
}
fn f() { let _ = div().text_size(px(10.0)); }
EOF
  printf '#[cfg(test)]\nmod my_tests;\n#[cfg(test)]\n#[path = "ext_tests.rs"]\nmod ext;\nmod prod_mod;\n' > "$dl_place/mod.rs"
  printf 'fn p() { let _ = div().text_size(px(11.0)); }\n' \
    | tee "$dl_place/my_tests.rs" "$dl_place/ext_tests.rs" > "$dl_place/prod_mod.rs"
  dl_check design-lint-text-size-places bad none "$dl_place" \
    'rawdraw.rs:1 [text-size]:' 'multi.rs:4 [text-size]:' 'after_test.rs:13 [text-size]:' 'prod_mod.rs:1 [text-size]:' \
    '!after_test.rs:3 [text-size]' '!after_test.rs:7 [text-size]' '!after_test.rs:11 [text-size]' \
    '!my_tests.rs:1 [text-size]' '!ext_tests.rs:1 [text-size]'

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
  ck_run() { (cd "$ck_repo" && bash -c '
    set -u
    logs="$(mktemp -d)" || exit 9
    trap "rm -rf \"$logs\"" EXIT
    base_ref=HEAD
    eval "$(sed -n "/^baselines_shrink_only()/,/^}/p" scripts/check.sh)"
    baselines_shrink_only
  ' 2>&1); }
  ck_out="$(ck_run)"
  ck_rc=$?
  if (( ck_rc != 0 )) && [[ "$ck_out" == *"scripts/sample-baseline.txt"* && "$ck_out" == *"duplicate key 'foo'"* ]]; then
    echo "ok   check-sh-duplicate-baseline"
  else
    echo "FAIL check-sh-duplicate-baseline"
    echo "  rc=$ck_rc out=$ck_out"
    bad=1
  fi

  # A baseline that is gone or renamed must fail, also when no baseline is left at all.
  mv "$ck_repo/scripts/sample-baseline.txt" "$ck_repo/scripts/other-baseline.txt"
  ck_moved="$(ck_run)"
  ck_moved_rc=$?
  rm "$ck_repo/scripts/other-baseline.txt"
  ck_gone="$(ck_run)"
  ck_gone_rc=$?
  if (( ck_moved_rc != 0 && ck_gone_rc != 0 )) && [[ "$ck_moved" == *"scripts/other-baseline.txt is new"* && "$ck_moved" == *"scripts/sample-baseline.txt is gone"* && "$ck_gone" == *"scripts/sample-baseline.txt is gone"* ]]; then
    echo "ok   check-sh-new-and-missing-baseline"
  else
    echo "FAIL check-sh-new-and-missing-baseline"
    echo "  moved rc=$ck_moved_rc out=$ck_moved"
    echo "  gone rc=$ck_gone_rc out=$ck_gone"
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
