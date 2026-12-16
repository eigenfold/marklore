#!/usr/bin/env bash
# Shared environment loader and helper functions for tests/e2e scripts.

E2E_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$E2E_DIR/../.." && pwd)"

if [[ -f "$E2E_DIR/local.env" ]]; then
  while IFS= read -r _line || [[ -n "$_line" ]]; do
    _line="${_line%$'\r'}"
    [[ "$_line" =~ ^[[:space:]]*(#|$) ]] && continue
    if [[ "$_line" =~ ^[[:space:]]*(export[[:space:]]+)?([A-Za-z_][A-Za-z0-9_]*)=(.*)$ ]]; then
      _key="${BASH_REMATCH[2]}"
      _val="${BASH_REMATCH[3]}"
      if [[ "$_val" =~ ^\"(.*)\"[[:space:]]*$ ]]; then
        _val="${BASH_REMATCH[1]}"
      elif [[ "$_val" =~ ^\'(.*)\'[[:space:]]*$ ]]; then
        _val="${BASH_REMATCH[1]}"
      else
        _val="${_val%%[[:space:]]#*}"
        _val="${_val%"${_val##*[![:space:]]}"}"
      fi
      if [[ -z "${!_key+x}" ]]; then
        printf -v "$_key" '%s' "$_val"
        export "$_key"
      fi
    fi
  done < "$E2E_DIR/local.env"
  unset _line _key _val
fi

# The scripts pick menu entries by their Chinese labels, so the window runs in Chinese
# whatever the system language.
export MARKLORE_LANG="${MARKLORE_LANG:-zh}"

require_vars() {
  local v
  for v in "$@"; do
    if [[ -z "${!v:-}" ]]; then
      echo "missing required variable: $v (set in environment or tests/e2e/local.env)" >&2
      exit 2
    fi
  done
}

seed_fonts_if_configured() {
  local target_data="$1"
  if [[ -n "${MARKLORE_FONTS_DIR:-}" && -d "$MARKLORE_FONTS_DIR" && ! -d "$target_data/fonts" ]]; then
    mkdir -p "$target_data"
    cp -a "$MARKLORE_FONTS_DIR" "$target_data/fonts"
  fi
}

to_win_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -w "$1"
  else
    printf '%s' "$1"
  fi
}

to_mixed_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s' "$1"
  fi
}
