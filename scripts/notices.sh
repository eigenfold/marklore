#!/usr/bin/env bash
# Generate THIRD-PARTY-NOTICES.txt for everything the Windows marklore-gate
# and marklore-mcp binaries actually link, plus bundled/on-demand fonts and vendored patches.
#
# Filtering:
#   `cargo tree --offline -p marklore-gate -p marklore-ai --target x86_64-pc-windows-msvc
#   -e normal,no-proc-macro` restricts the graph to normal runtime dependencies
#   for the Windows target (excluding dev-only, build-only, compile-time
#   proc-macro-only crates, unused optional features, and non-Windows crates).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-$ROOT/THIRD-PARTY-NOTICES.txt}"

tree_tmp="$(mktemp)"
meta_tmp="$(mktemp)"
trap 'rm -f "$tree_tmp" "$meta_tmp"' EXIT

(
  cd "$ROOT"
  {
    cargo tree --offline -p marklore-gate --target x86_64-pc-windows-msvc \
      -e normal,no-proc-macro --prefix none --format '{p}'
    cargo tree --offline -p marklore-ai --target x86_64-pc-windows-msvc \
      -e normal,no-proc-macro --prefix none --format '{p}'
  } | sort -u > "$tree_tmp"
  cargo metadata --offline --format-version 1 \
    --filter-platform x86_64-pc-windows-msvc > "$meta_tmp"
)

python3 "$ROOT/scripts/notices.py" "$ROOT" "$tree_tmp" "$meta_tmp" "$OUT"
