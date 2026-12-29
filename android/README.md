# screen_go Android client (native app)

A minimal native Android app that connects to `screen_host web` and decodes
H.264 with the device's built-in MediaCodec. It does not use the browser, so
it works on tablets without Google Apps.

## Requirements
- Android Studio (or command line `gradle`) with Android SDK (API 24+).
- Android NDK (any recent version) for the Rust core.
- Rust toolchain + `cargo-ndk` (already in this repo's tooling).

## Build the Rust NDK core
```bash
cd crates/screen_android
cargo ndk -t aarch64-linux-android -o ../../android/app/src/main/jniLibs build --release
# Repeat for other ABIs if needed: armv7-linux-androideabi, x86_64-linux-android
```

## Build the APK
```bash
cd android
./gradlew assembleDebug
```
The APK is at `android/app/build/outputs/apk/debug/app-debug.apk`.

## Run
1. On the Fedora host: `screen_host web --bind 127.0.0.1:7777 --capture wlr --codec h264 --uinput`
2. On the tablet: `adb reverse tcp:7777 tcp:7777`
3. Install and launch the APK. Enter `127.0.0.1:7777` and tap Connect.

## Notes
- The app uses Android's hardware H.264 decoder (MediaCodec), which is part of
  Android itself, not Google Play Services. It works on AOSP/LineageOS.
- Touch and stylus events are sent back to the host through /dev/uinput.
- This scaffold is untested in this environment (no Android SDK/NDK present).
  It compiles in Rust (`cargo check` passes) but the Kotlin/Gradle side has not
  been built here.
EOF