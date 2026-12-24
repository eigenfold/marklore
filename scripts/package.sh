#!/usr/bin/env bash
# Package native Windows distribution assets on the Linux build host:
#   1. Marklore-v{version}-win-x64.exe (standalone raw binary for self-update)
#   2. Marklore-v{version}-win-x64-portable.zip (Marklore.exe + marklore-mcp.exe + LICENSE + THIRD-PARTY-NOTICES.txt + README.txt)
#   3. SHA256SUMS-v{version}.txt (initial sums; package-win.ps1 adds the NSIS setup)
#
# Usage: bash scripts/package.sh [OUT_DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
unset CARGO_TARGET_DIR

OUT_DIR="${1:-$ROOT/dist}"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

VERSION="$(python3 -c '
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", text, re.S)
vm = re.search(r"^version\s*=\s*\"([^\"]+)\"", m.group(1), re.M) if m else None
if not vm:
    raise SystemExit("package.sh: missing workspace.package.version")
print(vm.group(1))
' "$ROOT/Cargo.toml")"

bash "$ROOT/scripts/build-dist.sh"

EXE_SRC="$ROOT/target/x86_64-pc-windows-msvc/dist/Marklore.exe"
[[ -f "$EXE_SRC" ]] || { echo "package.sh: missing $EXE_SRC" >&2; exit 1; }
MCP_SRC="$ROOT/target/x86_64-pc-windows-msvc/dist/marklore-mcp.exe"
[[ -f "$MCP_SRC" ]] || { echo "package.sh: missing $MCP_SRC" >&2; exit 1; }
python3 -c '
import sys
data = open(sys.argv[1], "rb").read()
ver = sys.argv[2]
if ver.encode("utf-16-le") not in data:
    raise SystemExit(f"package.sh: {sys.argv[1]} does not carry version {ver!r}")
' "$MCP_SRC" "$VERSION"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

bash "$ROOT/scripts/notices.sh" "$STAGE/THIRD-PARTY-NOTICES.txt"
cp -f "$EXE_SRC" "$STAGE/Marklore.exe"
cp -f "$MCP_SRC" "$STAGE/marklore-mcp.exe"
cp -f "$ROOT/LICENSE" "$STAGE/LICENSE"
cp -f "$ROOT/installer/README.txt" "$STAGE/README.txt"

RAW_ASSET="Marklore-v${VERSION}-win-x64.exe"
ZIP_ASSET="Marklore-v${VERSION}-win-x64-portable.zip"
SUMS_ASSET="SHA256SUMS-v${VERSION}.txt"

cp -f "$EXE_SRC" "$OUT_DIR/$RAW_ASSET"

python3 -c '
import os, sys, zipfile
stage, zip_path = sys.argv[1], sys.argv[2]
entries = ["LICENSE", "Marklore.exe", "README.txt", "THIRD-PARTY-NOTICES.txt", "marklore-mcp.exe"]
with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for name in entries:
        zf.write(os.path.join(stage, name), arcname=name)
' "$STAGE" "$OUT_DIR/$ZIP_ASSET"

(
  cd "$OUT_DIR"
  sha256sum "$ZIP_ASSET" "$RAW_ASSET" | LC_ALL=C sort -k2 > "$SUMS_ASSET"
)

echo "package.sh: wrote assets in $OUT_DIR:"
ls -lh "$OUT_DIR/$RAW_ASSET" "$OUT_DIR/$ZIP_ASSET" "$OUT_DIR/$SUMS_ASSET"
cat "$OUT_DIR/$SUMS_ASSET"
