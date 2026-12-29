//! System capability probe for Fedora Wayland hosts.

use std::fs;
use std::path::Path;
use std::process::Command;

pub fn run_probe() {
    println!("=== screen_host probe ===");

    // CPU model & cores
    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
        if let Some(line) = cpuinfo.lines().find(|l| l.starts_with("model name")) {
            let model = line.split(':').nth(1).unwrap_or("unknown").trim();
            println!("CPU            : {model}");
        }
        let threads = cpuinfo.lines().filter(|l| l.starts_with("processor")).count();
        println!("CPU threads    : {threads}");
    }

    // Wayland / Desktop
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into());
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "unset".into());
    println!("Session        : {session} ({desktop}, WAYLAND_DISPLAY={wayland})");

    // VA-API driver check
    let dri_nonfree = Path::new("/usr/lib64/dri-nonfree/iHD_drv_video.so").exists();
    let dri_freeworld = Path::new("/usr/lib64/dri-freeworld/iHD_drv_video.so").exists();
    let dri_fedora = Path::new("/usr/lib64/dri/iHD_drv_video.so").exists();
    if dri_nonfree || dri_freeworld {
        println!("Intel VA-API   : FULL driver found (H.264/HEVC HW encode ready)");
    } else if dri_fedora {
        println!("Intel VA-API   : Fedora stripped driver only (JPEG HW encode only; no H.264)");
    } else {
        println!("Intel VA-API   : iHD_drv_video.so not found");
    }

    // Runtime libs check
    check_so("libpipewire-0.3", "/usr/lib64/libpipewire-0.3.so.0");
    check_so("libva", "/usr/lib64/libva.so.2");
    check_so("libopenh264", "/usr/lib64/libopenh264.so.8");

    // /dev/uinput check
    let uinput_path = Path::new("/dev/uinput");
    if uinput_path.exists() {
        let writable = fs::OpenOptions::new().write(true).open(uinput_path).is_ok();
        println!(
            "/dev/uinput    : present ({})",
            if writable { "writable" } else { "needs permission/udev rule" }
        );
    } else {
        println!("/dev/uinput    : missing");
    }

    // adb check
    let adb_ok = Command::new("adb")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    println!("adb            : {}", if adb_ok { "installed" } else { "missing" });

    println!();
    println!("Recommended encoder path:");
    if dri_nonfree || dri_freeworld {
        println!("  1) VA-API H.264 Constrained Baseline (zero-copy DMA-BUF -> iGPU)");
        println!("  2) QOI lossless BGRX for small crisp text dirty rects");
    } else {
        println!("  1) QOI lossless BGRX dirty rects (crisp text, low CPU right now)");
        println!("  2) OpenH264 SW fallback (libopenh264.so.8 already installed)");
        println!("  TIP: On Intel Skylake (6th gen), installing RPM Fusion nonfree");
        println!("       intel-media-driver unlocks full HW H.264 encode (~2% CPU).");
        println!("       See docs/FEDORA_SETUP.md.");
    }
}

fn check_so(name: &str, path: &str) {
    let ok = Path::new(path).exists();
    println!("{name:<14} : {}", if ok { "present" } else { "missing" });
}
