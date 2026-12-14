#!/usr/bin/env bash
# MERGE_FIXUP hook for conflicted merges (invoked inside the repository by merge-run.sh):
# - crates/marklore-core/locales/en.tsv: ours header comments + LC_ALL=C sorted unique union of non-comment lines, staged.
# - scripts/i18n-baseline.txt: ours header comments + keys present in both sides with the smaller count, staged.
# Every other conflict is left untouched.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

is_two_sided_conflict() {
  local path="$1"
  [[ -n "$(git ls-files -u -- "$path")" ]] && \
    git cat-file -e ":2:$path" 2>/dev/null && \
    git cat-file -e ":3:$path" 2>/dev/null
}

F="crates/marklore-core/locales/en.tsv"
if is_two_sided_conflict "$F"; then
  git show ":2:$F" | tr -d '\r' > "$tmp/o.tsv"
  git show ":3:$F" | tr -d '\r' > "$tmp/t.tsv"
  {
    awk '/^#/{print; next} {exit}' "$tmp/o.tsv"
    { grep -hvE '^(#|$)' "$tmp/o.tsv" "$tmp/t.tsv" || true; } | LC_ALL=C sort -u
  } > "$F"
  git add -- "$F"
fi

B="scripts/i18n-baseline.txt"
if is_two_sided_conflict "$B"; then
  git show ":2:$B" | tr -d '\r' > "$tmp/bo"
  git show ":3:$B" | tr -d '\r' > "$tmp/bt"
  {
    awk '/^#/{print; next} {exit}' "$tmp/bo"
    awk -v bo="$tmp/bo" '
      BEGIN {
        while ((getline < bo) > 0) {
          if ($0 ~ /^[[:space:]]*($|#)/ || NF < 2) continue
          ours[$1] = $2 + 0
        }
        close(bo)
      }
      /^[[:space:]]*($|#)/ || NF < 2 { next }
      ($1 in ours) {
        c = $2 + 0
        print $1, (ours[$1] < c ? ours[$1] : c)
        delete ours[$1]
      }
    ' "$tmp/bt" | LC_ALL=C sort
  } > "$B"
  git add -- "$B"
fi
