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
    BO="$tmp/bo" FILE="$B" awk '
      BEGIN {
        bo = ENVIRON["BO"]
        file = ENVIRON["FILE"]
        ln = 0
        while ((rc = (getline line < bo)) > 0) {
          ln++
          if (line ~ /^[[:space:]]*($|#)/) continue
          nf = split(line, f)
          if (nf != 2 || f[2] !~ /^[0-9]+$/) {
            printf "ERROR merge-fixup: %s:%d (ours): invalid baseline line\n", file, ln > "/dev/stderr"
            bad = 1
            continue
          }
          if (f[1] in ours) {
            printf "ERROR merge-fixup: %s:%d (ours): duplicate baseline key \x27%s\x27\n", file, ln, f[1] > "/dev/stderr"
            bad = 1
            continue
          }
          ours[f[1]] = f[2] + 0
        }
        if (rc < 0) {
          printf "ERROR merge-fixup: failed to read %s\n", bo > "/dev/stderr"
          bad = 1
        }
        close(bo)
        if (bad) exit 1
      }
      /^[[:space:]]*($|#)/ { next }
      NF != 2 || $2 !~ /^[0-9]+$/ {
        printf "ERROR merge-fixup: %s:%d (theirs): invalid baseline line\n", file, FNR > "/dev/stderr"
        bad = 1
        next
      }
      ($1 in seen_t) {
        printf "ERROR merge-fixup: %s:%d (theirs): duplicate baseline key \x27%s\x27\n", file, FNR, $1 > "/dev/stderr"
        bad = 1
        next
      }
      { seen_t[$1] = 1 }
      ($1 in ours) {
        c = $2 + 0
        print $1, (ours[$1] < c ? ours[$1] : c)
        delete ours[$1]
      }
      END { if (bad) exit 1 }
    ' "$tmp/bt" | LC_ALL=C sort
  } > "$tmp/b.out"
  cp "$tmp/b.out" "$B"
  git add -- "$B"
fi
