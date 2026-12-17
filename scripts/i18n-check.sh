#!/usr/bin/env bash
# Ratchet/strict i18n checker (pure Rust integration test in marklore-core).
#   bash scripts/i18n-check.sh            check against scripts/i18n-baseline.txt
#   bash scripts/i18n-check.sh --update   lock in lower per-file counts (never raises)
#   bash scripts/i18n-check.sh --strict   fail on any unwrapped UI literal
#   bash scripts/i18n-check.sh --verbose  print per-file unwrapped counts
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --update) export I18N_CHECK_UPDATE=1; shift ;;
    --strict) export I18N_CHECK_STRICT=1; shift ;;
    --verbose) export I18N_CHECK_VERBOSE=1; shift ;;
    -h|--help)
      echo "Usage: $0 [--update] [--strict] [--verbose]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

cd "$REPO_ROOT"
exec bash "$SCRIPT_DIR/cargo-test-nonzero.sh" -- cargo test -q -p marklore-core --test i18n_check i18n_check_repository -- --nocapture
