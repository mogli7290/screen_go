# screen_go

Free screen-streaming tool that works without Google Play Services or Chrome.

## What it does

Streams your laptop display to an Android tablet over USB (via `adb reverse`). The tablet shows the screen as a second display (not mirroring). Touch and stylus input from the tablet is injected back.

## Build requirements

- Fedora 44 (or Linux with Wayland)
- Rust toolchain (`cargo`)
- Android SDK under `$HOME/android-sdk`
- NDK 26.1.10909125 (in `$HOME/android-sdk/ndk/26.1.10909125`)
- JDK 21 under `$HOME/jdk21`
- Gradle 8.4 under `$HOME/gradle/gradle-8.4`

## Quick start

```bash
# 1. Build the host (Rust)
cargo build --release -p screen_host

# 2. Build the Android APK
cd android
export JAVA_HOME=$HOME/jdk21
export ANDROID_SDK_ROOT=$HOME/android-sdk
export ANDROID_HOME=$ANDROID_SDK_ROOT
export ANDROID_NDK_HOME=$ANDROID_SDK_ROOT/ndk/26.1.10909125
export PATH=$HOME/jdk21/bin:$HOME/gradle/gradle-8.4/bin:$PATH
gradle assembleDebug

# 3. Install the APK on the tablet
adb install -r app/build/outputs/apk/debug/app-debug.apk

# 4. Start the host (sets up adb reverse tunnel)
./scripts/start_usb.sh

# 5. On the tablet, open ScreenGo app
#    Type: 127.0.0.1:7777
#    Tap: Connect
```

## Usage

- Default: captures the second display (DVI-I-4) at 1280x800, 60 fps, quality 85.
- To capture a specific output: `OUTPUT="eDP-1" ./scripts/start_usb.sh` (sets the output to your laptop screen, mirroring mode).
- To customize: see `scripts/start_usb.sh` for environment variables (`WIDTH`, `HEIGHT`, `FPS`, `QUALITY`, `CODEC`, `MODE`).

## Quality / FPS improvements included

- `tools/portal_capture.py`: x264 preset `ultrafast` → `veryfast`, profile `baseline` → `main`, scaling `bicubic`, CRF floor 12, bitrate caps 20M/4M.
- `tools/wlr_capture.c`: Always full copy (no `copy_with_damage`), 4 ms `frame_ready` timeout, duplicates last frame when compositor idle → sustained 50-55+ fps even on static screens.
- `android/app/src/main/java/com/screengo/MainActivity.kt`: `KEY_LOW_LATENCY`, `KEY_MAX_INPUT_SIZE` 4 MB, `KEY_FRAME_RATE` 60.
- `scripts/start_usb.sh`: Default quality 85 (CRF ~13).

## GitHub

Repository: https://github.com/mogli7290/screen_go

## License

MIT (or whatever license you use - fill in).