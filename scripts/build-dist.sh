#!/usr/bin/env bash
# Build the stripped fat-LTO Windows distribution executable with host paths
# remapped out of panic/debug strings, then verify size and zero path leaks.
# Usage: bash scripts/build-dist.sh [extra cargo args, e.g. --features shot]
#
# On Linux it cross-compiles with cargo-xwin. On Windows (Git Bash, as in the
# release workflow) it builds natively with cargo, and GPUI's shaders are
# compiled with fxc.exe from the Windows SDK. With CI set, the build is --locked.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
unset CARGO_TARGET_DIR

WIN_HOST=0
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) WIN_HOST=1 ;; esac

CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
SYSROOT_DIR="$(rustc --print sysroot)"

REMAP_FLAGS=()
add_one_remap() {
  local src="$1" dst="$2" f
  f="--remap-path-prefix=$src=$dst"
  for x in "${REMAP_FLAGS[@]}"; do [[ "$x" == "$f" ]] && return 0; done
  REMAP_FLAGS+=("$f")
}
add_remap() {
  local src="$1" dst="$2" real
  [[ -n "$src" ]] || return 0
  add_one_remap "$src" "$dst"
  if command -v realpath >/dev/null 2>&1; then
    real="$(realpath -m "$src" 2>/dev/null || true)"
    if [[ -n "$real" && "$real" != "$src" ]]; then
      add_one_remap "$real" "$dst"
    fi
  fi
  # rustc on Windows sees C:\... paths, not Git Bash's /c/... form.
  if (( WIN_HOST )); then
    add_one_remap "$(cygpath -w "$src")" "$dst"
    add_one_remap "$(cygpath -m "$src")" "$dst"
  fi
}

# General prefixes first, specific last (rustc applies the last matching rule).
add_remap "$RUSTUP_HOME_DIR" "/rustc"
add_remap "$SYSROOT_DIR" "/rustc"
add_remap "$CARGO_HOME_DIR" "/cargo"
add_remap "$ROOT" "/marklore"

# Exporting RUSTFLAGS overrides .cargo/config.toml's target rustflags, so include
# +crt-static explicitly here alongside the path remaps.
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+crt-static ${REMAP_FLAGS[*]}"

CARGO_BUILD=(xwin build)
(( WIN_HOST )) && CARGO_BUILD=(build)
[[ -n "${CI:-}" ]] && CARGO_BUILD+=(--locked)
cargo "${CARGO_BUILD[@]}" --profile dist -p marklore-gate --target x86_64-pc-windows-msvc "$@"

GATE_EXE="$ROOT/target/x86_64-pc-windows-msvc/dist/marklore-gate.exe"
[[ -f "$GATE_EXE" ]] || { echo "build-dist: missing $GATE_EXE" >&2; exit 1; }

EXE="$ROOT/target/x86_64-pc-windows-msvc/dist/Marklore.exe"
cp -f "$GATE_EXE" "$EXE"

SIZE_BYTES="$(stat -c %s "$EXE")"
SIZE_MIB="$(awk -v s="$SIZE_BYTES" 'BEGIN { printf "%.2f", s / 1048576 }')"
echo "dist exe: $EXE ($SIZE_BYTES bytes, $SIZE_MIB MiB)"

USER_NAME="$(id -un 2>/dev/null || printf '%s' "${USER:-}")"
PATTERNS=("/data/" "/home/")
[[ -n "$USER_NAME" ]] && PATTERNS+=("$USER_NAME")
PATTERNS+=(".cargo/registry")
if (( WIN_HOST )); then
  PATTERNS+=('.cargo\registry' '\Users\' "$(cygpath -w "$ROOT")" "$(cygpath -m "$ROOT")")
fi

STRINGS_TMP="$(mktemp)"
trap 'rm -f "$STRINGS_TMP"' EXIT
if command -v strings >/dev/null 2>&1; then
  strings "$EXE" > "$STRINGS_TMP"
else
  # Same as binutils strings: runs of 4+ printable ASCII characters.
  python3 -c '
import re, sys
data = open(sys.argv[1], "rb").read()
sys.stdout.buffer.write(b"\n".join(re.findall(rb"[\x20-\x7e\t]{4,}", data)) + b"\n")
' "$EXE" > "$STRINGS_TMP"
fi

total_hits=0
for pat in "${PATTERNS[@]}"; do
  hits="$(grep -Fc "$pat" "$STRINGS_TMP" || true)"
  echo "path hits [$pat]: $hits"
  total_hits=$((total_hits + hits))
done

if (( total_hits > 0 )); then
  echo "build-dist: FAILED — $total_hits build-host path hits remain:" >&2
  for pat in "${PATTERNS[@]}"; do
    grep -F -m 5 "$pat" "$STRINGS_TMP" >&2 || true
  done
  exit 1
fi

# Verify static CRT via COFF import table (no VCRUNTIME*/MSVCP*/api-ms-win-crt-*/UCRTBASE).
if command -v llvm-readobj >/dev/null 2>&1; then
  IMPORTS="$(llvm-readobj --coff-imports "$EXE" | awk '/^[[:space:]]*Name:[[:space:]]*/ { print $2 }' | sort -fu)"
elif command -v objdump >/dev/null 2>&1; then
  IMPORTS="$(objdump -p "$EXE" | awk '/DLL Name:/ { print $3 }' | sort -fu)"
elif command -v llvm-objdump >/dev/null 2>&1; then
  IMPORTS="$(llvm-objdump -p "$EXE" | awk '/DLL Name:/ { print $3 }' | sort -fu)"
else
  echo "build-dist: FAILED — none of llvm-readobj, objdump, llvm-objdump found to verify imports" >&2
  exit 1
fi
[[ -n "$IMPORTS" ]] || { echo "build-dist: FAILED — empty import table" >&2; exit 1; }
echo "import DLLs:"
printf '  %s\n' $IMPORTS
BAD_CRT="$(printf '%s\n' "$IMPORTS" | grep -iE '^(vcruntime|msvcp|api-ms-win-crt-|ucrtbase)' || true)"
if [[ -n "$BAD_CRT" ]]; then
  echo "build-dist: FAILED — dynamic CRT DLL(s) imported:" >&2
  printf '  %s\n' $BAD_CRT >&2
  exit 1
fi

# Verify embedded VS_VERSIONINFO carries workspace.package.version and Marklore.
VERSION="$(python3 -c '
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", text, re.S)
vm = re.search(r"^version\s*=\s*\"([^\"]+)\"", m.group(1), re.M) if m else None
if not vm:
    raise SystemExit("missing workspace.package.version")
print(vm.group(1))
' "$ROOT/Cargo.toml")"
python3 -c '
import sys
exe_path, ver = sys.argv[1], sys.argv[2]
data = open(exe_path, "rb").read()
for label, needle in [("ProductVersion", "ProductVersion"), ("ProductName", "Marklore"), ("version", ver)]:
    if needle.encode("utf-16-le") not in data:
        raise SystemExit(f"missing UTF-16LE {label} ({needle!r}) in version resource")
print(f"version resource: OK ({ver})")
' "$EXE" "$VERSION"

echo "build-dist: OK (0 build-host path hits, static CRT)"
