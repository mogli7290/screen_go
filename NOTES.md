# screen_go - Detailed Notes

## What it does
Streams your laptop display to an Android tablet over USB (or WiFi). The tablet shows the screen as a second display (not mirroring). Touch and stylus input from the tablet is injected back to the laptop.

## Architecture

### Three main parts:

1. **Host (Rust)** - Runs on laptop
   - `crates/screen_host` - Core library
   - Captures screen via wlr_capture or grim
   - Encodes H.264 video via FFmpeg
   - Serves video over WebSocket
   - Receives touch/stylus events via uinput
   - CLI: `screen_host web --bind PORT --capture wlr`

2. **Client (Rust + Kotlin)** - Runs on tablet
   - `crates/screen_android` - Rust NDK library (cdylib)
   - Opens WebSocket connection to host
   - Decodes H.264 using Android MediaCodec (built-in)
   - Converts to Bitmap for UI
   - JNI bridge: `NativeBridge.kt` calls Rust functions
   - Sends touch events to host

3. **Android UI (Kotlin)** - `android/app/src/main/java/com/screengo/MainActivity.kt`
   - Touch event handling
   - Auto-connect (saves last host:port)
   - Quality preset buttons
   - UI drawing

### Wire protocol (`screen_proto`):
- 0x10: H.264 video (byte 1 = keyframe flag, rest = data)
- 0x01: JPEG image fallback
- 0x02: ping/pong (8-byte timestamp)
- Input events: action, tool type, x, y, pressure, timestamp

## How it works step by step

### 1. Start host on laptop
```bash
./target/release/screen_host web --bind 0.0.0.0:7777 \
  --capture wlr --codec h264 --width 1280 --height 800 \
  --fps 60 --quality 85 --uinput --output DVI-I-4
```
- `--bind 0.0.0.0:7777` - Listens on all interfaces port 7777
- `--capture wlr` - Use Wayland Live Reload capture
- `--codec h264` - H.264 video encoding
- `--uinput` - Enable virtual input device
- `--output DVI-I-4` - Capture this specific output (second display)

### 2. Start client on tablet
- Connect USB: `adb reverse tcp:7777 tcp:7777`
- Open ScreenGo app
- Enter `127.0.0.1:7777` or laptop IP
- Tap Connect

### 3. Video stream
- Host captures screen → encodes H.264 → sends over WebSocket
- Client receives → decodes via MediaCodec → displays on tablet
- Tablet shows laptop as second display

### 4. Touch input
- User touches tablet screen
- MainActivity.kt sends touch event to Rust JNI
- Rust sends via WebSocket to host
- Host injects event via uinput (virtual stylus)
- Laptop cursor moves to tablet position

### 5. Second display mode
- `--output DVI-I-4` captures the external monitor output
- Laptop has two outputs: eDP-1 (internal) + DVI-I-4 (external)
- Tablet shows the external output
- Mouse can move between laptop screen and tablet

## Environment

### Paths:
- Android SDK: `$HOME/android-sdk`
- NDK: `$HOME/android-sdk/ndk/26.1.10909125`
- JDK 21: `$HOME/jdk21`
- Gradle: `$HOME/gradle/gradle-8.4`
- Project: `/home/mogli/projects/screen_go`

### Build env vars:
```bash
export JAVA_HOME=$HOME/jdk21
export ANDROID_SDK_ROOT=$HOME/android-sdk
export ANDROID_HOME=$ANDROID_SDK_ROOT
export ANDROID_NDK_HOME=$ANDROID_SDK_ROOT/ndk/26.1.10909125
export PATH=$HOME/jdk21/bin:$HOME/gradle/gradle-8.4/bin:$PATH
```

## Files you may edit

### To change quality/FPS:
- `tools/portal_capture.py` - x264 preset, profile, CRF, bitrate
- `tools/wlr_capture.c` - capture timeout, full copy mode
- `android/app/src/main/java/com/screengo/MainActivity.kt` - KEY_LOW_LATENCY, KEY_FRAME_RATE

### To change display output:
- `scripts/start_usb.sh` - `--output NAME` flag
- Run `niri msg outputs` to list available outputs

### To fix crashes:
- Missing `.so` library → rebuild Rust NDK
- Wrong pointer index → use index 0, not pointer ID
- Main thread blocked → send JNI calls to background thread

## Quick start checklist

1. Build host: `cargo build --release -p screen_host`
2. Build APK: `cd android && gradle assembleDebug`
3. Install APK: `adb install -r app/build/outputs/apk/debug/app-debug.apk`
4. Connect USB: `adb reverse tcp:7777 tcp:7777`
5. Start host: `./target/release/screen_host web --bind 127.0.0.1:7777 --capture wlr ...`
6. Open app on tablet
7. Enter IP, tap Connect

## Troubleshooting

### Black screen on tablet:
- Wait 3-5 seconds for first key frame
- Check host is running (`pgrep screen_host`)
- Verify `--output NAME` matches actual output name
- Run `niri msg outputs` to list outputs

### App Not Responding (ANR):
- Fixed: Move JNI calls to background thread
- Fixed: Use pointer index 0, not ID
- Fixed: Missing native function

### Wireless not working:
- Host must bind to `0.0.0.0:7777` not just `127.0.0.1:7777`
- Tablet and laptop must be on same network
- Run `adb reverse tcp:7777 tcp:7777` on tablet

## Git branches

- `main` - Stable base, unchanged
- `dev` - All features and fixes (current work)
- `feature/multi-touch` - Multi-touch scroll (merged into dev)