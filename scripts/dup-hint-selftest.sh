#!/usr/bin/env bash
# Self-test for scripts/dup-hint.pl. Uses small invented Rust sources in a
# temporary folder to verify cross-name hits, comment/string immunity, nested
# functions, line-range queries, test-code exclusion, --rev/--in, and bad args.
#   bash scripts/dup-hint-selftest.sh                      test scripts/dup-hint.pl
#   bash scripts/dup-hint-selftest.sh path/to/dup-hint.pl  test another version
set -uo pipefail

HERE="$(CDPATH= cd -- "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 1
SCRIPT="${1:-$HERE/dup-hint.pl}"

make_work_dir() {
  local raw resolved
  raw="$(mktemp -d)" || { echo "dup-hint-selftest: failed to create temp directory" >&2; return 1; }
  if [[ -z "$raw" || ! -d "$raw" ]]; then
    echo "dup-hint-selftest: temp directory does not exist: $raw" >&2
    return 1
  fi
  resolved="$(CDPATH= cd -- "$raw" && pwd)" || {
    rm -rf -- "$raw"
    echo "dup-hint-selftest: failed to resolve temp directory: $raw" >&2
    return 1
  }
  printf '%s\n' "$resolved"
}

work="$(make_work_dir)" || exit 1
trap 'rm -rf -- "$work"' EXIT
bad=0

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; shift; for l in "$@"; do echo "  $l"; done; bad=1; }

# Build a small demo crate tree.
proj="$work/proj"
mkdir -p "$proj/crates/demo/src" "$proj/crates/demo/tests"

cat > "$proj/crates/demo/src/a.rs" << 'EOF'
pub fn alpha(input: &str) -> Option<usize> {
    let val = parse_special(input, Kind::Alpha);
    Some(val + 73)
}

#[cfg(test)]
mod tests {
    fn t_copy(input: &str) -> Option<usize> {
        let val = parse_special(input, Kind::Alpha);
        Some(val + 73)
    }
}
EOF

cat > "$proj/crates/demo/src/b.rs" << 'EOF'
pub fn beta(text: &str) -> Option<usize> {
    let out = parse_special(text, Kind::Alpha);
    Some(out + 73)
}
EOF

cat > "$proj/crates/demo/src/c.rs" << 'EOF'
pub fn decoys(x: i32) -> i32 {
    // parse_special(x, Kind::Alpha);
    /* { fn fake() { parse_special(0, Kind::Alpha); } } */
    let _s = "parse_special() Kind::Alpha { }";
    let _r = r#"Kind::Alpha { fn bogus() {} }"#;
    x
}

pub fn after_raw(s: &str) -> Option<usize> {
    let v = parse_special(s, Kind::Alpha);
    Some(v + 73)
}
EOF

cat > "$proj/crates/demo/src/nest.rs" << 'EOF'
pub fn outer() -> usize {
    fn hidden_copy(v: &str) -> Option<usize> {
        let z = parse_special(v, Kind::Alpha);
        Some(z + 73)
    }
    hidden_copy("x").unwrap_or(0)
}
EOF

cat > "$proj/crates/demo/src/tests.rs" << 'EOF'
pub fn mod_tests_copy(input: &str) -> Option<usize> {
    let val = parse_special(input, Kind::Alpha);
    Some(val + 73)
}
EOF

cat > "$proj/crates/demo/src/extra_tests.rs" << 'EOF'
pub fn extra_tests_copy(input: &str) -> Option<usize> {
    let val = parse_special(input, Kind::Alpha);
    Some(val + 73)
}
EOF

cat > "$proj/crates/demo/tests/it.rs" << 'EOF'
pub fn integration_test_copy(input: &str) -> Option<usize> {
    let val = parse_special(input, Kind::Alpha);
    Some(val + 73)
}
EOF

# Case 1: hit under another name, self excluded
out="$(cd "$proj" && perl "$SCRIPT" crates/demo/src/a.rs:alpha 2>&1)"
rc=$?
if (( rc == 0 )) && [[ "$out" == *"crates/demo/src/b.rs:"*"beta"* ]] && [[ "$out" != *"crates/demo/src/a.rs:"*"alpha"* ]]; then
  pass "hit-other-name"
else
  fail "hit-other-name" "rc=$rc" "$out"
fi

# Case 2: comment/string/raw-string decoys are no hit, and braces inside them do not hide later fns
if (( rc == 0 )) && [[ "$out" != *"decoys"* ]] && [[ "$out" == *"crates/demo/src/c.rs:"*"after_raw"* ]] && [[ "$out" != *"fake"* ]] && [[ "$out" != *"bogus"* ]]; then
  pass "comment-string-no-hit"
else
  fail "comment-string-no-hit" "rc=$rc" "$out"
fi

# Case 3: nested function found and searchable; line-range query works
nest_out="$(cd "$proj" && perl "$SCRIPT" crates/demo/src/nest.rs:hidden_copy 2>&1)"
nest_rc=$?
range_out="$(cd "$proj" && perl "$SCRIPT" crates/demo/src/a.rs:1-4 2>&1)"
range_rc=$?
if (( rc == 0 && nest_rc == 0 && range_rc == 0 )) \
  && [[ "$out" == *"crates/demo/src/nest.rs:"*"hidden_copy"* ]] \
  && [[ "$nest_out" == *"crates/demo/src/a.rs:"*"alpha"* ]] \
  && [[ "$range_out" == *"crates/demo/src/b.rs:"*"beta"* ]] \
  && [[ "$range_out" != *"crates/demo/src/a.rs:"*"alpha"* ]]; then
  pass "nested-and-range"
else
  fail "nested-and-range" "rc=$rc nest_rc=$nest_rc range_rc=$range_rc" "nest: $nest_out" "range: $range_out"
fi

# Case 4: test code excluded (inline #[cfg(test)], tests.rs, *_tests.rs, tests/)
if (( rc == 0 )) \
  && [[ "$out" != *"t_copy"* ]] \
  && [[ "$out" != *"tests.rs"* ]] \
  && [[ "$out" != *"extra_tests.rs"* ]] \
  && [[ "$out" != *"integration_test_copy"* ]]; then
  pass "tests-excluded"
else
  fail "tests-excluded" "rc=$rc" "$out"
fi

# Case 5: --rev and --in against a temporary git repo
repo="$work/repo"
mkdir -p "$repo/crates/demo/src"
cat > "$repo/crates/demo/src/old.rs" << 'EOF'
pub fn old_rule(s: &str) -> bool {
    check_magic(s, Mode::Strict) && s.len() > 17
}
EOF
git -C "$repo" init -q
git -C "$repo" config user.name "selftest"
git -C "$repo" config user.email "selftest@example.invalid"
git -C "$repo" config core.autocrlf false
git -C "$repo" add -- crates/demo/src/old.rs
git -C "$repo" commit -q --no-verify -m "v1"
cat > "$repo/crates/demo/src/new.rs" << 'EOF'
pub fn new_rule(text: &str) -> bool {
    check_magic(text, Mode::Strict) && text.len() > 17
}
EOF
git -C "$repo" add -- crates/demo/src/new.rs
git -C "$repo" commit -q --no-verify -m "v2"
rev_out="$(cd "$repo" && perl "$SCRIPT" --rev HEAD --in HEAD^ crates/demo/src/new.rs:new_rule 2>&1)"
rev_rc=$?
if (( rev_rc == 0 )) && [[ "$rev_out" == *"crates/demo/src/old.rs:"*"old_rule"* ]]; then
  pass "git-rev-and-in"
else
  fail "git-rev-and-in" "rc=$rev_rc" "$rev_out"
fi

# Case 6: bad arguments exit 2 with usage line
bad_args_ok=1
for args in "" "--bogus a.rs:f" "--top 0 a.rs:f" "missing_colon"; do
  # shellcheck disable=SC2086
  err_out="$(cd "$proj" && perl "$SCRIPT" $args 2>&1)"
  err_rc=$?
  if (( err_rc != 2 )) || [[ "$err_out" != *"usage:"* ]]; then
    bad_args_ok=0
    fail "bad-args($args)" "rc=$err_rc" "$err_out"
  fi
done
(( bad_args_ok )) && pass "bad-args"

if (( bad )); then
  echo "dup-hint-selftest: FAILED"
  exit 1
fi
echo "dup-hint-selftest: OK"
