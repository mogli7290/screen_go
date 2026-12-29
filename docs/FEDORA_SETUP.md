# Fedora 44 Setup (Intel i7-6600U / HD 520 / GNOME Wayland)

Your `vainfo` showed Fedora's patent-stripped Intel driver (`/usr/lib64/dri/iHD_drv_video.so`),
which only exposes **JPEG** hardware encode. Your 6th-gen **Skylake i7-6600U** actually has full
**hardware H.264 & HEVC encoding** in silicon—you just need the nonfree Intel driver from RPM Fusion.

## 1. Unlock Hardware H.264 Encode (Biggest CPU Win)

```bash
sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm \
                 https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-$(rpm -E %fedora).noarch.rpm
sudo dnf swap mesa-va-drivers mesa-va-drivers-freeworld
sudo dnf install intel-media-driver
```

Verify afterwards:

```bash
vainfo | grep -i h264
```

You should see `VAProfileH264ConstrainedBaseline : VAEntrypointEncSlice` (or `EncSliceLP`).

## 2. Install Dev Headers for PipeWire + VA-API + OpenH264 (Phase 2)

```bash
sudo dnf install pipewire-devel libva-devel libdrm-devel clang clang-devel openh264-devel opus-devel
```

## 3. Wired Android USB Connection (LineageOS)

On the tablet: enable **Developer Options → USB debugging**, plug in USB, then:

```bash
adb devices
adb reverse tcp:7777 tcp:7777
```

## 4. Android NDK Build Setup (for the 3 GB Tablet Client)

Once Android SDK/NDK is installed:

```bash
rustup target add aarch64-linux-android armv7-linux-androideabi
cargo install cargo-ndk
```

Check your tablet's exact ABI over USB before building so we ship only one tiny `.so`:

```bash
adb shell getprop ro.product.cpu.abi
```
