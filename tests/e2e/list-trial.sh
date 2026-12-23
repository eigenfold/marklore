#!/usr/bin/env bash
# Screenshots of the start page and the root index page of assets/showcase/zh,
# default and Kai reading font, light and dark theme, at 1280x800.
# Usage: list-trial.sh [exe]
set -uo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/env.sh"

EXE="${1:-${MARKLORE_GATE_EXE:-}}"
if [[ -z "$EXE" ]]; then
  require_vars MARKLORE_GATE_EXE
fi
require_vars MARKLORE_E2E_OUT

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
      echo "frames 5"
      echo "shot ${font}-${theme}-start.png"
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
      echo "frames 5"
      echo "shot ${font}-${theme}-index.png"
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
    for page in start index; do
      total=$((total + 1))
      png="$W/${font}-${theme}-${page}.png"
      if [[ -s "$png" ]]; then
        ok=$((ok + 1))
      else
        fail_msg="${fail_msg} missing:${font}-${theme}-${page}"
      fi
    done
  done
done

if cmp -s "$W/kai-light-index.png" "$W/default-light-index.png"; then
  fail_msg="${fail_msg} same:excerpt-font"
fi
cmp -s "$W/kai-light-start.png" "$W/default-light-start.png" || fail_msg="${fail_msg} diff:start"

echo "list-trial: $ok/$total${fail_msg:+ FAIL:$fail_msg}"
if [[ "$ok" -eq "$total" && -z "$fail_msg" ]]; then
  exit 0
fi
exit 1
