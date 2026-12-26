#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC_DIR="$REPO_ROOT/crates/marklore-gate/src"
BASELINE_FILE="$SCRIPT_DIR/design-lint-baseline.txt"
QUIET=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dir)
      SRC_DIR="$2"
      shift 2
      ;;
    --baseline)
      BASELINE_FILE="$2"
      shift 2
      ;;
    --quiet)
      QUIET=1
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--dir <src-dir>] [--baseline <file|none>] [--quiet]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

# Token/icon modules and true note-body/non-chrome modules excluded from chrome lint.
is_skipped_module() {
  case "$1" in
    theme.rs|shell_style.rs|icons.rs) return 0 ;;
    editor.rs|textblock.rs|sections.rs|formula.rs|rawdraw.rs|codeedit.rs|quoteedit.rs|detailsedit.rs|mathedit.rs|propcard.rs|images.rs|htmlstyle.rs|highlight.rs|tablecell.rs|tablewidths.rs|words.rs|smooth_scroll.rs|scroll_trace.rs|diagram.rs|undo.rs) return 0 ;;
    *) return 1 ;;
  esac
}

if [[ ! -d "$SRC_DIR" ]]; then
  echo "Source directory not found: $SRC_DIR" >&2
  exit 2
fi

TOTAL=0
SUMMARY=""

while IFS= read -r file; do
  # Path under src/ (a split module shows as dir/file.rs); the skip list
  # names top-level modules, so a file in dir/ follows dir.rs.
  base="${file#"$SRC_DIR"/}"
  top="$base"; [[ "$base" == */* ]] && top="${base%%/*}.rs"
  if is_skipped_module "$top"; then
    continue
  fi

  awk_out="$(awk -v fname="$base" '
    function trim(s) {
      sub(/^[ \t\r\n]+/, "", s)
      sub(/[ \t\r\n]+$/, "", s)
      return s
    }
    BEGIN {
      count = 0
      pending_cfg_test = 0
    }
    {
      raw = $0
      sub(/\r$/, "", raw)
      if (raw ~ /^[ \t]*#\[cfg\(test\)\]/) {
        pending_cfg_test = 1
        next
      }
      code = raw
      sub(/\/\/.*$/, "", code)
      if (trim(code) == "") {
        next
      }
      if (pending_cfg_test) {
        pending_cfg_test = 0
        if (code ~ /^[ \t]*(pub(\([a-z]+\))?[ \t]+)?mod[ \t]+/) {
          exit
        }
      }

      # 1. Color literals (rgb/rgba/hsla or hex string)
      if (code ~ /(^|[^a-zA-Z0-9_])(rgb|rgba|hsla)\(/ || code ~ /"#[0-9a-fA-F]{3,8}"/) {
        count++
        printf "%s:%d [color]: %s\n", fname, NR, trim(raw)
      }

      # 2. Font-name literals
      if (code ~ /(Microsoft YaHei|Segoe UI|Consolas|Inter Variable|Noto Sans|PingFang|JetBrains Mono)/ || code ~ /\.font_family\(/) {
        count++
        printf "%s:%d [font]: %s\n", fname, NR, trim(raw)
      }

      # 3. Radius literals
      if (code ~ /\.rounded(_[a-z]+)?\(px\([0-9]/) {
        count++
        printf "%s:%d [radius]: %s\n", fname, NR, trim(raw)
      }

      # 4. Shadow literals
      if (code ~ /BoxShadow[ \t]*\{/ || code ~ /\.shadow_(2xs|xs|sm|md|lg|xl)\(/) {
        count++
        printf "%s:%d [shadow]: %s\n", fname, NR, trim(raw)
      }

      # 5. Duration literals
      if (code ~ /Duration::from_(millis|secs|secs_f32|secs_f64)\([0-9]/) {
        count++
        printf "%s:%d [duration]: %s\n", fname, NR, trim(raw)
      }

      # 6. Off-grid px(...) literals (excluding rounded(px(...)) already counted as radius)
      scan = code
      gsub(/\.rounded(_[a-z]+)?\(px\(-?[0-9]+(\.[0-9]*)?\)\)/, "", scan)
      off_hit = 0
      while (match(scan, /px\(-?[0-9]+(\.[0-9]*)?\)/)) {
        tok = substr(scan, RSTART + 3, RLENGTH - 4)
        scan = substr(scan, RSTART + RLENGTH)
        val = tok + 0.0
        aval = val < 0 ? -val : val
        ival = int(aval + 0.000001)
        frac = aval - ival
        if (frac < 0) frac = -frac
        if (frac > 0.0001) {
          off_hit = 1
          break
        }
        if (ival > 2 && ival != 999 && (ival % 4) != 0) {
          off_hit = 1
          break
        }
      }
      if (off_hit) {
        count++
        printf "%s:%d [off-grid]: %s\n", fname, NR, trim(raw)
      }
    }
    END {
      printf "__COUNT__:%d\n", count
    }
  ' "$file")"

  file_count="$(printf '%s\n' "$awk_out" | awk -F: '/^__COUNT__:/ { print $2 }')"
  hits="$(printf '%s\n' "$awk_out" | grep -v '^__COUNT__:' || true)"
  if [[ "$QUIET" -eq 0 && -n "$hits" ]]; then
    printf '%s\n' "$hits"
  fi
  TOTAL=$((TOTAL + file_count))
  SUMMARY="${SUMMARY}$(printf '  %-20s %d\n' "$base" "$file_count")"$'\n'
done < <(LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' | LC_ALL=C sort)

# Hard check, outside the ratchet: a 2 px border is spelled only in
# shell_style.rs (`focus::ring`, `frame_2`), so focus stays one light style.
# Allowed: the dashed image drop zone (not a focus indicator).
border2_allowed() {
  case "$1" in
    imginsert.rs) echo 1 ;;
    *) echo 0 ;;
  esac
}

BORDER2_FAIL=0
while IFS= read -r file; do
  base="${file#"$SRC_DIR"/}"
  [[ "$base" == "shell_style.rs" ]] && continue
  n="$(sed -e 's://.*$::' "$file" | { grep -o 'border_2()' || true; } | wc -l | tr -d ' ')"
  allowed="$(border2_allowed "$base")"
  if [[ "$n" -gt "$allowed" ]]; then
    echo "$base: [border-2] $n use(s) of border_2() (allowed $allowed); use focus::ring or frame_2" >&2
    BORDER2_FAIL=1
  fi
done < <(LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' | LC_ALL=C sort)

# Hard check, outside the ratchet and across ALL modules (including body
# modules): text size literals belong exclusively in shell_style.rs.
TEXT_SIZE_FAIL=0
while IFS= read -r file; do
  base="${file#"$SRC_DIR"/}"
  [[ "$base" == "shell_style.rs" ]] && continue
  ts_hits="$(awk -v fname="$base" '
    function trim(s) {
      sub(/^[ \t\r\n]+/, "", s)
      sub(/[ \t\r\n]+$/, "", s)
      return s
    }
    # Items under #[cfg(test)] or #[cfg(all(test, ...))] are passed over, up to
    # the brace that closes them; the code after them counts again.
    {
      raw = $0
      sub(/\r$/, "", raw)
      code = raw
      sub(/\/\/.*$/, "", code)
      line = trim(code)
      if (line == "") {
        next
      }
      if (part == "body") {
        if (index(code, indent "}") == 1) {
          part = ""
        }
        next
      }
      if (line ~ /^#\[cfg\((all\()?test[,)]/) {
        part = "attr"
        next
      }
      if (part == "attr") {
        if (line ~ /^#\[/) {
          next
        }
        match(code, /^[ \t]*/)
        indent = substr(code, 1, RLENGTH)
        part = (line ~ /,$/) ? "" : "head"
      }
      if (part == "head") {
        if (line ~ /\{$/) {
          part = "body"
        } else if (line ~ /[;}]$/) {
          part = ""
        }
        next
      }
      # A call may run over several lines: look at it without its white space.
      gsub(/[ \t]/, "", code)
      seen = substr(seen, length(seen) - 400) code
      if (seen ~ /\.text_size\(px\([0-9]/ || seen ~ /\.size=px\([0-9]/ ||
          seen ~ /font_size[:=]px\([0-9]/ || seen ~ /set_text_style\(Some\([0-9]/ ||
          seen ~ /shape_(ui_)?line\([^;]*,px\([0-9]/) {
        printf "%s:%d [text-size]: %s\n", fname, FNR, trim(raw)
        seen = ""
      }
      sub(/^.*;/, "", seen)
    }
  ' "$file")"
  if [[ -n "$ts_hits" ]]; then
    printf '%s\n' "$ts_hits" >&2
    TEXT_SIZE_FAIL=1
  fi
done < <(LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' | LC_ALL=C sort)

echo "--- Per-file chrome lint counts ---"
printf '%s' "$SUMMARY"
echo "TOTAL: $TOTAL"

if [[ "$BASELINE_FILE" != "none" && -n "$BASELINE_FILE" ]]; then
  if [[ ! -f "$BASELINE_FILE" ]]; then
    echo "Baseline file not found: $BASELINE_FILE" >&2
    exit 1
  fi
  BASELINE="$(tr -d '\r' < "$BASELINE_FILE" | awk -v file="$BASELINE_FILE" '
    /^[ \t]*($|#)/ { next }
    NF != 2 || $2 !~ /^[0-9]+$/ {
      printf "ERROR: %s:%d: invalid baseline line (expected '\''total <N>'\'')\n", file, FNR > "/dev/stderr"
      bad = 1
      next
    }
    ($1 in seen) {
      printf "ERROR: %s:%d: duplicate baseline key '\''%s'\''\n", file, FNR, $1 > "/dev/stderr"
      bad = 1
      next
    }
    {
      val = $2
      sub(/^0+/, "", val)
      if (val == "") val = "0"
      seen[$1] = val
    }
    END {
      if (bad) exit 1
      if (!("total" in seen)) {
        printf "ERROR: %s: missing baseline key '\''total'\''\n", file > "/dev/stderr"
        exit 1
      }
      print seen["total"]
    }
  ')" || exit 1
  echo "BASELINE: $BASELINE"
  if (( 10#$TOTAL > 10#$BASELINE )); then
    echo "FAIL: design lint count ($TOTAL) rose above baseline ($BASELINE)" >&2
    exit 1
  fi
  echo "PASS: design lint count ($TOTAL) <= baseline ($BASELINE)"
fi

if [[ "$BORDER2_FAIL" -ne 0 ]]; then
  echo "FAIL: border_2() outside shell_style.rs" >&2
  exit 1
fi

if [[ "$TEXT_SIZE_FAIL" -ne 0 ]]; then
  echo "FAIL: text size literal outside shell_style.rs" >&2
  exit 1
fi
