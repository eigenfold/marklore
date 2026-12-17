#!/usr/bin/env bash
# Build the stripped Apple Silicon Marklore.app bundle and .dmg on macOS.
# Usage: bash scripts/package-mac.sh [extra cargo args, e.g. --features shot]
set -euo pipefail

BUNDLE_ID=io.github.eigenfold.marklore

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "package-mac: macOS (Darwin) only" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT_REAL="$(cd "$ROOT" && pwd -P)"
cd "$ROOT"
# gpui-fast-apple compiles its Metal shaders with their full path in the library, which no remap flag
# reaches, so build outside the checkout and the home folder.
export CARGO_TARGET_DIR=/private/tmp/marklore-mac-target
export MACOSX_DEPLOYMENT_TARGET=13.0
# The fat-LTO build panics at start: find_best_match in zed-font-kit reads past the end of its
# vector while matching a font weight, whatever form that loop takes; the build without LTO
# starts (vendor/PATCHES.md). A caller may still set CARGO_PROFILE_DIST_LTO.
export CARGO_PROFILE_DIST_LTO="${CARGO_PROFILE_DIST_LTO:-false}"

CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
SYSROOT_DIR="$(rustc --print sysroot)"

REMAP_FLAGS=()
add_one_remap() {
  local src="$1" dst="$2" f x
  f="--remap-path-prefix=$src=$dst"
  if [ "${#REMAP_FLAGS[@]}" -gt 0 ]; then
    for x in "${REMAP_FLAGS[@]}"; do
      [[ "$x" == "$f" ]] && return 0
    done
  fi
  REMAP_FLAGS+=("$f")
}
add_remap() {
  local src="$1" dst="$2" real=""
  [[ -n "$src" ]] || return 0
  add_one_remap "$src" "$dst"
  if [[ -d "$src" ]]; then
    real="$(cd "$src" 2>/dev/null && pwd -P || true)"
    if [[ -n "$real" && "$real" != "$src" ]]; then
      add_one_remap "$real" "$dst"
    fi
  fi
}

# General prefixes first, specific last (rustc applies the last matching rule).
add_remap "$RUSTUP_HOME_DIR" "/rustc"
add_remap "$SYSROOT_DIR" "/rustc"
add_remap "$CARGO_HOME_DIR" "/cargo"
add_remap "$ROOT" "/marklore"

export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }${REMAP_FLAGS[*]}"

cargo build --locked --profile dist --target aarch64-apple-darwin -p marklore-gate ${1+"$@"}

BIN="$CARGO_TARGET_DIR/aarch64-apple-darwin/dist/marklore-gate"
[[ -f "$BIN" ]] || { echo "package-mac: missing $BIN" >&2; exit 1; }

SIZE_BYTES="$(stat -f %z "$BIN")"
SIZE_MIB="$(awk -v s="$SIZE_BYTES" 'BEGIN { printf "%.2f", s / 1048576 }')"
echo "binary: $BIN ($SIZE_BYTES bytes, $SIZE_MIB MiB)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/marklore-mac.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

STRINGS_TMP="$WORK/strings.txt"
python3 -c '
import re, sys
data = open(sys.argv[1], "rb").read()
sys.stdout.buffer.write(b"\n".join(re.findall(rb"[\x20-\x7e\t]{4,}", data)) + b"\n")
' "$BIN" > "$STRINGS_TMP"

USER_NAME="$(id -un 2>/dev/null || printf '%s' "${USER:-}")"
PATTERNS=("/data/" "/home/" "/Users/" ".cargo/registry" "$ROOT")
[[ "$ROOT_REAL" != "$ROOT" ]] && PATTERNS+=("$ROOT_REAL")
[[ -n "$USER_NAME" ]] && PATTERNS+=("/$USER_NAME/")

total_hits=0
for pat in "${PATTERNS[@]}"; do
  hits="$(grep -Fc "$pat" "$STRINGS_TMP" || true)"
  total_hits=$((total_hits + hits))
  if (( hits > 0 )); then
    echo "package-mac: host path leak [$pat] ($hits hits):" >&2
    grep -F -m 5 "$pat" "$STRINGS_TMP" >&2 || true
  fi
done
if (( total_hits > 0 )); then
  exit 1
fi
echo "paths: OK (0 build-host path hits across ${#PATTERNS[@]} patterns)"

OTOOL_LIBS="$(otool -L "$BIN" | tail -n +2 | sed -E 's/^[[:space:]]+//; s/[[:space:]]+\(compatibility version.*$//')"
lib_count=0
bad_libs=0
while IFS= read -r lib; do
  [[ -n "$lib" ]] || continue
  lib_count=$((lib_count + 1))
  case "$lib" in
    /usr/lib/*|/System/*) ;;
    *)
      echo "package-mac: disallowed dynamic library: $lib" >&2
      bad_libs=$((bad_libs + 1))
      ;;
  esac
done <<EOF
$OTOOL_LIBS
EOF
if (( lib_count == 0 )); then
  echo "package-mac: otool -L returned no libraries" >&2
  exit 1
fi
if (( bad_libs > 0 )); then
  exit 1
fi
echo "otool: OK ($lib_count system libraries under /usr/lib or /System)"

VERSION="$(python3 -c '
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", text, re.S)
vm = re.search(r"^version\s*=\s*\"([^\"]+)\"", m.group(1), re.M) if m else None
if not vm:
    raise SystemExit("missing workspace.package.version")
print(vm.group(1))
' "$ROOT/Cargo.toml")"
BUNDLE_VERSION="${VERSION%%[-+]*}"
if ! printf '%s\n' "$BUNDLE_VERSION" | grep -qE '^[0-9]+(\.[0-9]+){0,2}$'; then
  echo "package-mac: invalid CFBundleVersion derived from $VERSION: $BUNDLE_VERSION" >&2
  exit 1
fi

ICON_SRC="$ROOT/crates/marklore-gate/assets/macos/marklore-1024.png"
[[ -f "$ICON_SRC" ]] || { echo "package-mac: missing $ICON_SRC" >&2; exit 1; }
[[ -f "$ROOT/LICENSE" ]] || { echo "package-mac: missing LICENSE" >&2; exit 1; }
[[ -f "$ROOT/THIRD-PARTY-NOTICES.txt" ]] || { echo "package-mac: missing THIRD-PARTY-NOTICES.txt" >&2; exit 1; }

DMG_STAGE="$WORK/dmg-stage"
APP="$DMG_STAGE/Marklore.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp -f "$BIN" "$APP/Contents/MacOS/marklore-gate"
chmod 755 "$APP/Contents/MacOS/marklore-gate"
printf 'APPL????' > "$APP/Contents/PkgInfo"

ICONSET="$WORK/Marklore.iconset"
mkdir -p "$ICONSET"
for spec in \
  "16 icon_16x16.png" \
  "32 icon_16x16@2x.png" \
  "32 icon_32x32.png" \
  "64 icon_32x32@2x.png" \
  "128 icon_128x128.png" \
  "256 icon_128x128@2x.png" \
  "256 icon_256x256.png" \
  "512 icon_256x256@2x.png" \
  "512 icon_512x512.png" \
  "1024 icon_512x512@2x.png"
do
  px="${spec%% *}"
  name="${spec#* }"
  sips -z "$px" "$px" "$ICON_SRC" --out "$ICONSET/$name" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Marklore.icns"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleName</key>
    <string>Marklore</string>
    <key>CFBundleDisplayName</key>
    <string>Marklore</string>
    <key>CFBundleExecutable</key>
    <string>marklore-gate</string>
    <key>CFBundleShortVersionString</key>
    <string>${BUNDLE_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${BUNDLE_VERSION}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleIconFile</key>
    <string>Marklore</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>Markdown Document</string>
            <key>CFBundleTypeRole</key>
            <string>Editor</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>net.daringfireball.markdown</string>
                <string>public.plain-text</string>
            </array>
            <key>CFBundleTypeExtensions</key>
            <array>
                <string>md</string>
                <string>markdown</string>
                <string>mkd</string>
                <string>mdown</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
EOF

plutil -lint "$APP/Contents/Info.plist" >/dev/null
echo "plist: OK ($BUNDLE_ID, $BUNDLE_VERSION)"

codesign --force --sign - "$APP/Contents/MacOS/marklore-gate"
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"
echo "codesign: OK (ad-hoc verified)"

ln -s /Applications "$DMG_STAGE/Applications"
cp -f "$ROOT/LICENSE" "$DMG_STAGE/LICENSE"
cp -f "$ROOT/THIRD-PARTY-NOTICES.txt" "$DMG_STAGE/THIRD-PARTY-NOTICES.txt"

OUT_DIR="$ROOT/target/dist-mac"
mkdir -p "$OUT_DIR"
DMG_NAME="Marklore-v${VERSION}-macos-arm64.dmg"
DMG="$OUT_DIR/$DMG_NAME"
rm -f "$DMG" "${DMG}.sha256"

hdiutil create -volname "Marklore" -srcfolder "$DMG_STAGE" -ov -format UDZO "$DMG" >/dev/null
(cd "$OUT_DIR" && shasum -a 256 "$DMG_NAME") > "${DMG}.sha256"

DMG_BYTES="$(stat -f %z "$DMG")"
DMG_MIB="$(awk -v s="$DMG_BYTES" 'BEGIN { printf "%.2f", s / 1048576 }')"
echo "dmg: $DMG ($DMG_BYTES bytes, $DMG_MIB MiB)"
echo "sha256: $(cat "${DMG}.sha256")"
