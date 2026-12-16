#!/usr/bin/env bash
# Mount a built Marklore macOS .dmg, verify layout/signature/plist, launch cleanly, and clean up.
# Usage: bash scripts/smoke-mac.sh <path-to-Marklore-v<version>-macos-arm64.dmg>
set -euo pipefail

BUNDLE_ID="io.github.eigenfold.marklore"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "smoke-mac: macOS (Darwin) only" >&2
  exit 1
fi

if [[ $# -ne 1 || -z "${1:-}" ]]; then
  echo "Usage: bash scripts/smoke-mac.sh <dmg-path>" >&2
  exit 1
fi

DMG="$1"
[[ -f "$DMG" ]] || { echo "smoke-mac: missing DMG: $DMG" >&2; exit 1; }

DMG_BASENAME="$(basename "$DMG")"
case "$DMG_BASENAME" in
  Marklore-v*-macos-arm64.dmg)
    DMG_VERSION="${DMG_BASENAME#Marklore-v}"
    DMG_VERSION="${DMG_VERSION%-macos-arm64.dmg}"
    ;;
  *)
    echo "smoke-mac: unexpected DMG file name: $DMG_BASENAME" >&2
    exit 1
    ;;
esac

EXPECTED_SHORT_VERSION="${DMG_VERSION%%[-+]*}"
if ! printf '%s\n' "$EXPECTED_SHORT_VERSION" | grep -qE '^[0-9]+(\.[0-9]+){0,2}$'; then
  echo "smoke-mac: invalid bundle version derived from $DMG_VERSION: $EXPECTED_SHORT_VERSION" >&2
  exit 1
fi

WORK="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/marklore-smoke-mac.XXXXXX")"
MOUNT_DIR="$WORK/mnt"
APPS_DIR="$WORK/Applications"
RUN_HOME="$WORK/run-home"
mkdir -p "$MOUNT_DIR" "$APPS_DIR" "$RUN_HOME"

MOUNTED=0
APP_PID=""

app_alive() {
  [[ -n "$APP_PID" ]] || return 1
  kill -0 "$APP_PID" 2>/dev/null || return 1
  local stat
  stat="$(ps -o stat= -p "$APP_PID" 2>/dev/null | tr -d '[:space:]' || true)"
  [[ -n "$stat" && "$stat" != *Z* ]]
}

stop_app() {
  if [[ -n "$APP_PID" ]]; then
    if app_alive; then
      kill -TERM "$APP_PID" 2>/dev/null || true
      for _ in $(seq 1 20); do
        app_alive || break
        sleep 0.25
      done
      if app_alive; then
        kill -KILL "$APP_PID" 2>/dev/null || true
      fi
    fi
    wait "$APP_PID" 2>/dev/null || true
  fi
  APP_PID=""
}

cleanup() {
  stop_app
  if [[ "$MOUNTED" == "1" ]]; then
    hdiutil detach "$MOUNT_DIR" -force >/dev/null 2>&1 || true
    MOUNTED=0
  fi
  if [[ -n "${WORK:-}" && -d "$WORK" ]]; then
    rm -rf "$WORK"
  fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

hdiutil attach "$DMG" -readonly -nobrowse -mountpoint "$MOUNT_DIR"
MOUNTED=1

[[ -d "$MOUNT_DIR/Marklore.app" ]] || { echo "smoke-mac: missing Marklore.app in DMG" >&2; exit 1; }
[[ -L "$MOUNT_DIR/Applications" ]] || { echo "smoke-mac: missing Applications symlink in DMG" >&2; exit 1; }
[[ "$(readlink "$MOUNT_DIR/Applications")" == "/Applications" ]] || {
  echo "smoke-mac: unexpected Applications symlink target: $(readlink "$MOUNT_DIR/Applications")" >&2
  exit 1
}
[[ -s "$MOUNT_DIR/LICENSE" ]] || { echo "smoke-mac: missing or empty LICENSE in DMG" >&2; exit 1; }
[[ -s "$MOUNT_DIR/THIRD-PARTY-NOTICES.txt" ]] || {
  echo "smoke-mac: missing or empty THIRD-PARTY-NOTICES.txt in DMG" >&2
  exit 1
}

APP="$APPS_DIR/Marklore.app"
ditto "$MOUNT_DIR/Marklore.app" "$APP"
hdiutil detach "$MOUNT_DIR"
MOUNTED=0

codesign --verify --deep --strict --verbose=2 "$APP"

PLIST="$APP/Contents/Info.plist"
plutil -lint "$PLIST" >/dev/null

ACTUAL_BUNDLE_ID="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$PLIST")"
if [[ "$ACTUAL_BUNDLE_ID" != "$BUNDLE_ID" ]]; then
  echo "smoke-mac: CFBundleIdentifier=$ACTUAL_BUNDLE_ID (expected $BUNDLE_ID)" >&2
  exit 1
fi

ACTUAL_SHORT_VERSION="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$PLIST")"
if [[ "$ACTUAL_SHORT_VERSION" != "$EXPECTED_SHORT_VERSION" ]]; then
  echo "smoke-mac: CFBundleShortVersionString=$ACTUAL_SHORT_VERSION (expected $EXPECTED_SHORT_VERSION for $DMG_BASENAME)" >&2
  exit 1
fi

DATA_DIR="$RUN_HOME/Library/Application Support/Marklore"
LOG_FILE="$DATA_DIR/marklore-gate.log"
RUN_OUT="$WORK/normal-run.log"

unset MARKLORE_DATA_DIR FOLIO_DATA_DIR
HOME="$RUN_HOME" "$APP/Contents/MacOS/marklore-gate" </dev/null >"$RUN_OUT" 2>&1 &
APP_PID=$!

ready=0
for _ in $(seq 1 120); do
  if [[ -s "$LOG_FILE" ]] && grep -q 'data_dir:' "$LOG_FILE" 2>/dev/null; then
    ready=1
    break
  fi
  if ! app_alive; then
    break
  fi
  sleep 0.5
done

if [[ "$ready" != "1" ]]; then
  echo "smoke-mac: data_dir did not appear in $LOG_FILE within 60s" >&2
  [[ -f "$RUN_OUT" ]] && { echo "== normal-run.log ==" >&2; cat "$RUN_OUT" >&2; }
  [[ -f "$LOG_FILE" ]] && { echo "== marklore-gate.log ==" >&2; cat "$LOG_FILE" >&2; }
  exit 1
fi

sleep 5
if ! app_alive; then
  echo "smoke-mac: app exited unexpectedly within 5s after startup" >&2
  [[ -f "$RUN_OUT" ]] && { echo "== normal-run.log ==" >&2; cat "$RUN_OUT" >&2; }
  [[ -f "$LOG_FILE" ]] && { echo "== marklore-gate.log ==" >&2; cat "$LOG_FILE" >&2; }
  exit 1
fi

stop_app

echo "== normal-run.log =="
cat "$RUN_OUT" || true
[[ -d "$DATA_DIR" ]] || { echo "smoke-mac: missing $DATA_DIR" >&2; exit 1; }
[[ -f "$DATA_DIR/marklore.data" ]] || { echo "smoke-mac: missing $DATA_DIR/marklore.data" >&2; exit 1; }
[[ -s "$LOG_FILE" ]] || { echo "smoke-mac: missing or empty $LOG_FILE" >&2; exit 1; }
echo "== marklore-gate.log =="
cat "$LOG_FILE"

codesign --verify --deep --strict "$APP"
echo "smoke-mac: OK ($DMG_BASENAME)"
