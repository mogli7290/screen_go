#!/usr/bin/env bash
set -euo pipefail

if [[ -n "${1:-}" ]]; then
  MODE="$1"
elif [[ -n "${NIRI_SOCKET:-}" ]]; then
  MODE="wlr"
else
  MODE="mirror"
fi

CODEC="${CODEC:-h264}"
PORT="${PORT:-7777}"
WIDTH="${WIDTH:-1280}"
HEIGHT="${HEIGHT:-800}"
FPS="${FPS:-60}"
QUALITY="${QUALITY:-85}"
OUTPUT="${OUTPUT:-}"

cd "$(dirname "$0")/.."

if [[ ! -x target/release/screen_host ]]; then
  echo "Building screen_host (release)..."
  cargo build --release --offline
fi

if [[ "$MODE" == "wlr" && ! -x target/release/wlr_capture ]]; then
  echo "Building wlr_capture (native Wayland screencopy)..."
  mkdir -p target/release
  wayland-scanner client-header tools/wlr-screencopy-unstable-v1.xml target/wlr-screencopy-unstable-v1-client-protocol.h
  wayland-scanner private-code tools/wlr-screencopy-unstable-v1.xml target/wlr-screencopy-unstable-v1-protocol.c
  gcc -O3 -Itarget tools/wlr_capture.c target/wlr-screencopy-unstable-v1-protocol.c -lwayland-client -o target/release/wlr_capture
fi

echo "Checking USB tablet..."
adb devices -l
adb reverse "tcp:${PORT}" "tcp:${PORT}"

echo "Opening http://127.0.0.1:${PORT} on tablet..."
adb shell am start -a android.intent.action.VIEW -d "http://127.0.0.1:${PORT}" >/dev/null || true

# For extended display on niri, capture the second output (dummy HDMI plug)
if [[ "$MODE" == "wlr" && -z "$OUTPUT" ]]; then
  # Detect second output automatically
  OUTPUT=$(niri msg outputs 2>/dev/null | grep -oE '\((eDP|DVI|HDMI|DP|Virtual|VGA)[^)]*\)' | tr -d '()' | grep -v '^eDP' | head -1 || true)
fi

OUTPUT_ARGS=()
if [[ -n "$OUTPUT" ]]; then
  OUTPUT_ARGS+=(--output "$OUTPUT")
fi

exec ./target/release/screen_host web \
  --bind "127.0.0.1:${PORT}" \
  --capture "$MODE" \
  --codec "$CODEC" \
  --width "$WIDTH" \
  --height "$HEIGHT" \
  --fps "$FPS" \
  --quality "$QUALITY" \
  "${OUTPUT_ARGS[@]}" \
  --uinput
