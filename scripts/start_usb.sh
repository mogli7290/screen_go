#!/usr/bin/env bash
set -euo pipefail

MODE="${1:-mirror}"
CODEC="${CODEC:-h264}"
PORT="${PORT:-7777}"
WIDTH="${WIDTH:-1280}"
HEIGHT="${HEIGHT:-800}"
FPS="${FPS:-60}"
QUALITY="${QUALITY:-60}"

cd "$(dirname "$0")/.."

if [[ ! -x target/release/screen_host ]]; then
  echo "Building screen_host (release)..."
  cargo build --release --offline
fi

echo "Checking USB tablet..."
adb devices -l
adb reverse "tcp:${PORT}" "tcp:${PORT}"

echo "Opening http://127.0.0.1:${PORT} on tablet..."
adb shell am start -a android.intent.action.VIEW -d "http://127.0.0.1:${PORT}" >/dev/null || true

exec ./target/release/screen_host web \
  --bind "127.0.0.1:${PORT}" \
  --capture "$MODE" \
  --codec "$CODEC" \
  --width "$WIDTH" \
  --height "$HEIGHT" \
  --fps "$FPS" \
  --quality "$QUALITY" \
  --uinput
