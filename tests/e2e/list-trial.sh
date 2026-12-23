#!/usr/bin/env bash
# Captures side-by-side screenshots of the start page and root index page of
# assets/showcase/zh across list font variants (a, b, c), default vs Kai
# reading font, and light vs dark theme at 1280x800.
# Usage: list-trial.sh [exe] [variants...]   (variants default to: a b c)
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
if [[ $# -gt 0 ]]; then
  shift
fi
require_vars MARKLORE_E2E_OUT

if [[ $# -gt 0 ]]; then
  VARIANTS=("$@")
else
  VARIANTS=(a b c)
fi

for v in "${VARIANTS[@]}"; do
  case "$v" in
    a|b|c) ;;
    *) echo "unknown variant: $v (expected a, b, or c)" >&2; exit 2 ;;
  esac
done

W="$MARKLORE_E2E_OUT/list-trial-run"
rm -rf "$W"
mkdir -p "$W"
cd "$W" || exit 1

cp "$EXE" marklore-gate.exe
cp -a "$REPO_ROOT/assets/showcase/zh" "$W/lib"
seed_fonts_if_configured "$W"

# Explicit initial state: light theme, default (yahei) reading typeface.
printf "theme=light\ntypeface=yahei\n" > "$W/marklore-gate.settings"

{
  echo "library-idle"
  echo "start-wait"
  echo "start-toggle 01 · 快速上手"
  echo "start-wait"
  echo "motion-idle"
  for font in default kai; do
    tf="$font"
    [[ "$font" = default ]] && tf="yahei"
    echo "settings-set typeface $tf"
    for theme in light dark; do
      echo "settings-set theme $theme"
      for v in "${VARIANTS[@]}"; do
        echo "list-font $v"
        echo "frames 5"
        echo "shot ${font}-${theme}-${v}-start.png"
      done
    done
  done

  echo "open-tree _目录.md"
  echo "ix-wait"
  echo "ix-toggle 01 · 快速上手"
  echo "ix-wait"
  echo "motion-idle"
  for font in default kai; do
    tf="$font"
    [[ "$font" = default ]] && tf="yahei"
    echo "settings-set typeface $tf"
    for theme in light dark; do
      echo "settings-set theme $theme"
      for v in "${VARIANTS[@]}"; do
        echo "list-font $v"
        echo "frames 5"
        echo "shot ${font}-${theme}-${v}-index.png"
      done
    done
  done
} > "$W/steps.txt"

W_WIN="$(to_win_path "$W")"
LIB_WIN="$(to_win_path "$W/lib")"
MARKLORE_DATA_DIR="$W_WIN" FOLIO_DATA_DIR="$W_WIN" MARKLORE_CHROME_MOTION=off \
  timeout 180 ./marklore-gate.exe --size 1280x800 --script steps.txt "$LIB_WIN" > out.txt 2>&1 || true

ok=0
total=0
fail_msg=""

if grep -q '→ ERROR' out.txt; then
  fail_msg="${fail_msg} script-error"
fi

for font in default kai; do
  for theme in light dark; do
    for v in "${VARIANTS[@]}"; do
      for page in start index; do
        total=$((total + 1))
        png="$W/${font}-${theme}-${v}-${page}.png"
        if [[ -s "$png" ]]; then
          ok=$((ok + 1))
        else
          fail_msg="${fail_msg} missing:${font}-${theme}-${v}-${page}"
        fi
      done
    done
  done
done

has_all=1
for need in a b c; do
  found=0
  for v in "${VARIANTS[@]}"; do
    [[ "$v" = "$need" ]] && found=1
  done
  [[ "$found" -eq 0 ]] && has_all=0
done

if [[ "$has_all" -eq 1 && "$ok" -eq "$total" ]]; then
  cmp -s "$W/kai-light-a-start.png" "$W/kai-light-b-start.png" || fail_msg="${fail_msg} diff:kai-light-ab-start"
  cmp -s "$W/kai-light-a-index.png" "$W/kai-light-c-index.png" || fail_msg="${fail_msg} diff:kai-light-ac-index"
  if cmp -s "$W/kai-light-a-index.png" "$W/kai-light-b-index.png"; then
    fail_msg="${fail_msg} same:kai-light-ab-index"
  fi
  if cmp -s "$W/kai-light-b-start.png" "$W/kai-light-c-start.png"; then
    fail_msg="${fail_msg} same:kai-light-bc-start"
  fi
fi

echo "list-trial: $ok/$total${fail_msg:+ FAIL:$fail_msg}"
if [[ "$ok" -eq "$total" && -z "$fail_msg" ]]; then
  exit 0
fi
exit 1
