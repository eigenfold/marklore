#!/usr/bin/env bash
# Smoke test for scripts/merge-fixup.sh in a throwaway git repository under mktemp -d.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="${1:-$HERE/merge-fixup.sh}"
if [[ ! -f "$SCRIPT" ]]; then
  echo "merge-fixup-smoke: script not found: $SCRIPT" >&2
  exit 2
fi

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

repo="$work/repo"
nohooks="$work/nohooks"
mkdir -p "$repo/crates/marklore-core/locales" "$repo/scripts" "$nohooks"

git -C "$repo" init -q
git -C "$repo" config user.name "smoke"
git -C "$repo" config user.email "smoke@example.invalid"
git -C "$repo" config core.autocrlf false
git -C "$repo" config core.hooksPath "$nohooks"

EN="crates/marklore-core/locales/en.tsv"
BL="scripts/i18n-baseline.txt"
OTHER="notes.txt"

cat > "$repo/$EN" <<'EOF'
# English UI translations (ours header line 1)
# Second header comment line
 · 当前	 · Current
共用	Shared
EOF

cat > "$repo/$BL" <<'EOF'
# i18n-check baseline: unwrapped UI literals per file
crates/marklore-gate/src/a.rs 10
crates/marklore-gate/src/b.rs 5
crates/marklore-gate/src/c.rs 4
crates/marklore-gate/src/d.rs 3
EOF

printf 'base line\n' > "$repo/$OTHER"

git -C "$repo" add -- "$EN" "$BL" "$OTHER"
git -C "$repo" commit -q -m "base"
base_branch="$(git -C "$repo" symbolic-ref --short HEAD)"

git -C "$repo" checkout -q -b theirs-branch
cat > "$repo/$EN" <<'EOF'
# Modified header on theirs (must not replace ours header)
 · 当前	 · Current
乙	Beta
共用	Shared
丁	Delta
EOF

cat > "$repo/$BL" <<'EOF'
# Modified baseline header on theirs
crates/marklore-gate/src/a.rs 2
crates/marklore-gate/src/b.rs 4
crates/marklore-gate/src/c.rs 4
EOF

printf 'theirs line\n' > "$repo/$OTHER"
git -C "$repo" commit -q -am "theirs"

git -C "$repo" checkout -q "$base_branch"
cat > "$repo/$EN" <<'EOF'
# English UI translations (ours header line 1)
# Second header comment line
 · 当前	 · Current
共用	Shared
甲	Alpha
丙	Gamma
EOF

cat > "$repo/$BL" <<'EOF'
# i18n-check baseline: unwrapped UI literals per file
crates/marklore-gate/src/a.rs 10
crates/marklore-gate/src/b.rs 2
crates/marklore-gate/src/d.rs 3
EOF

printf 'ours line\n' > "$repo/$OTHER"
git -C "$repo" commit -q -am "ours"

if git -C "$repo" merge --no-ff --no-commit theirs-branch >/dev/null 2>&1; then
  echo "FAIL: expected merge conflict" >&2
  exit 1
fi

pre_unmerged="$(git -C "$repo" diff --name-only --diff-filter=U | LC_ALL=C sort)"
want_pre="$(printf '%s\n' "$OTHER" "$EN" "$BL" | LC_ALL=C sort)"
if [[ "$pre_unmerged" != "$want_pre" ]]; then
  echo "FAIL: unexpected pre-fixup conflict list: $pre_unmerged" >&2
  exit 1
fi

(cd "$repo" && bash "$SCRIPT")

{
  printf '# English UI translations (ours header line 1)\n'
  printf '# Second header comment line\n'
  {
    printf ' · 当前\t · Current\n'
    printf '共用\tShared\n'
    printf '甲\tAlpha\n'
    printf '乙\tBeta\n'
    printf '丙\tGamma\n'
    printf '丁\tDelta\n'
  } | LC_ALL=C sort -u
} > "$work/want-en.tsv"

cat > "$work/want-bl.txt" <<'EOF'
# i18n-check baseline: unwrapped UI literals per file
crates/marklore-gate/src/a.rs 2
crates/marklore-gate/src/b.rs 2
EOF

if ! cmp -s "$repo/$EN" "$work/want-en.tsv"; then
  echo "FAIL: $EN content mismatch" >&2
  diff -u "$work/want-en.tsv" "$repo/$EN" >&2 || true
  exit 1
fi
echo "ok   en.tsv-union"

if ! cmp -s "$repo/$BL" "$work/want-bl.txt"; then
  echo "FAIL: $BL content mismatch" >&2
  diff -u "$work/want-bl.txt" "$repo/$BL" >&2 || true
  exit 1
fi
echo "ok   i18n-baseline-min"

post_unmerged="$(git -C "$repo" diff --name-only --diff-filter=U)"
if [[ "$post_unmerged" != "$OTHER" ]]; then
  echo "FAIL: expected only $OTHER unresolved, got: $post_unmerged" >&2
  exit 1
fi
if ! grep -q '^<<<<<<<' "$repo/$OTHER"; then
  echo "FAIL: expected conflict markers untouched in $OTHER" >&2
  exit 1
fi
echo "ok   other-conflict-untouched"

porcelain="$(git -C "$repo" status --porcelain | LC_ALL=C sort)"
want_porcelain="$(printf 'M  %s\nM  %s\nUU %s\n' "$EN" "$BL" "$OTHER" | LC_ALL=C sort)"
if [[ "$porcelain" != "$want_porcelain" ]]; then
  echo "FAIL: unexpected git status --porcelain:" >&2
  printf '%s\n' "$porcelain" >&2
  exit 1
fi
if [[ "$(git -C "$repo" rev-parse ":0:$EN")" != "$(git -C "$repo" hash-object "$EN")" ]] || \
   [[ "$(git -C "$repo" rev-parse ":0:$BL")" != "$(git -C "$repo" hash-object "$BL")" ]]; then
  echo "FAIL: staged index blob does not match working tree for $EN or $BL" >&2
  exit 1
fi
echo "ok   fixed-files-staged"

# Backslash in TMPDIR must not be interpreted as an escape sequence by awk.
bs_tmp="$work/a\\tb"
mkdir -p "$bs_tmp"
bs_repo="$work/bs-repo"
mkdir -p "$bs_repo/crates/marklore-core/locales" "$bs_repo/scripts"
git -C "$bs_repo" init -q
git -C "$bs_repo" config user.name "smoke"
git -C "$bs_repo" config user.email "smoke@example.invalid"
git -C "$bs_repo" config core.autocrlf false
git -C "$bs_repo" config core.hooksPath "$nohooks"
printf '# h\n%s 5\n' "crates/marklore-gate/src/a.rs" > "$bs_repo/$BL"
git -C "$bs_repo" add -- "$BL"
git -C "$bs_repo" commit -q -m "base"
bs_base="$(git -C "$bs_repo" symbolic-ref --short HEAD)"
git -C "$bs_repo" checkout -q -b theirs-bs
printf '# h\n%s 2\n' "crates/marklore-gate/src/a.rs" > "$bs_repo/$BL"
git -C "$bs_repo" commit -q -am "theirs"
git -C "$bs_repo" checkout -q "$bs_base"
printf '# h\n%s 4\n' "crates/marklore-gate/src/a.rs" > "$bs_repo/$BL"
git -C "$bs_repo" commit -q -am "ours"
if git -C "$bs_repo" merge --no-ff --no-commit theirs-bs >/dev/null 2>&1; then
  echo "FAIL: expected merge conflict for backslash TMPDIR" >&2
  exit 1
fi
(cd "$bs_repo" && TMPDIR="$bs_tmp" bash "$SCRIPT")
if [[ "$(cat "$bs_repo/$BL")" != $'# h\ncrates/marklore-gate/src/a.rs 2' ]]; then
  echo "FAIL: backslash TMPDIR produced wrong baseline:" >&2
  cat "$bs_repo/$BL" >&2
  exit 1
fi
echo "ok   tmpdir-backslash"

# Duplicate baseline key must fail cleanly, naming file and key.
dup_repo="$work/dup-repo"
mkdir -p "$dup_repo/crates/marklore-core/locales" "$dup_repo/scripts"
git -C "$dup_repo" init -q
git -C "$dup_repo" config user.name "smoke"
git -C "$dup_repo" config user.email "smoke@example.invalid"
git -C "$dup_repo" config core.autocrlf false
git -C "$dup_repo" config core.hooksPath "$nohooks"
printf '# h\n%s 5\n' "crates/marklore-gate/src/a.rs" > "$dup_repo/$BL"
git -C "$dup_repo" add -- "$BL"
git -C "$dup_repo" commit -q -m "base"
dup_base="$(git -C "$dup_repo" symbolic-ref --short HEAD)"
git -C "$dup_repo" checkout -q -b theirs-dup
printf '# h\n%s 2\n' "crates/marklore-gate/src/a.rs" > "$dup_repo/$BL"
git -C "$dup_repo" commit -q -am "theirs"
git -C "$dup_repo" checkout -q "$dup_base"
printf '# h\n%s 4\n%s 3\n' "crates/marklore-gate/src/a.rs" "crates/marklore-gate/src/a.rs" > "$dup_repo/$BL"
git -C "$dup_repo" commit -q -am "ours"
if git -C "$dup_repo" merge --no-ff --no-commit theirs-dup >/dev/null 2>&1; then
  echo "FAIL: expected merge conflict for duplicate key" >&2
  exit 1
fi
set +e
dup_out="$(cd "$dup_repo" && bash "$SCRIPT" 2>&1)"
dup_rc=$?
set -e
if (( dup_rc == 0 )) || [[ "$dup_out" != *"$BL"* || "$dup_out" != *"duplicate baseline key 'crates/marklore-gate/src/a.rs'"* ]]; then
  echo "FAIL: expected duplicate key failure (rc=$dup_rc): $dup_out" >&2
  exit 1
fi
echo "ok   duplicate-baseline-key"

echo "merge-fixup-smoke: OK"
