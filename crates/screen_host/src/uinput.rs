//! Minimal Linux `/dev/uinput` virtual stylus / tablet injector.
//!
//! Uses direct Linux ioctl ABI from `<linux/uinput.h>` with zero external crates.
//! Translates normalized `u16` (`0..=65535`) coordinates from the tablet client
//! into kernel-level `ABS_X`, `ABS_Y`, `ABS_PRESSURE`, `BTN_TOOL_PEN`, and `BTN_TOUCH`
//! events with optional One-Euro jitter smoothing and velocity-based pressure.

use screen_proto::input::{InputEvent, OneEuroFilter, TouchAction, VelocityPressure};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;

const UINPUT_MAX_NAME_SIZE: usize = 80;
const UINPUT_IOCTL_BASE: u32 = b'U' as u32;

const fn ioc(dir: u32, ty: u32, nr: u32, size: u32) -> libc_ulong {
    ((dir << 30) | (ty << 8) | nr | (size << 16)) as libc_ulong
}
const _IOC_WRITE: u32 = 1;

#[allow(non_camel_case_types)]
type libc_ulong = u64;
#[allow(non_camel_case_types)]
type libc_int = i32;

const UI_DEV_CREATE: libc_ulong = ioc(0, UINPUT_IOCTL_BASE, 1, 0);
const UI_DEV_DESTROY: libc_ulong = ioc(0, UINPUT_IOCTL_BASE, 2, 0);
const UI_DEV_SETUP: libc_ulong = ioc(
    _IOC_WRITE,
    UINPUT_IOCTL_BASE,
    3,
    core::mem::size_of::<UInputSetup>() as u32,
);
const UI_ABS_SETUP: libc_ulong = ioc(
    _IOC_WRITE,
    UINPUT_IOCTL_BASE,
    4,
    core::mem::size_of::<UInputAbsSetup>() as u32,
);
const UI_SET_EVBIT: libc_ulong = ioc(_IOC_WRITE, UINPUT_IOCTL_BASE, 100, 4);
const UI_SET_KEYBIT: libc_ulong = ioc(_IOC_WRITE, UINPUT_IOCTL_BASE, 101, 4);
const UI_SET_ABSBIT: libc_ulong = ioc(_IOC_WRITE, UINPUT_IOCTL_BASE, 103, 4);
const UI_SET_RELBIT: libc_ulong = ioc(_IOC_WRITE, UINPUT_IOCTL_BASE, 102, 4);

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0;
const REL_WHEEL: u16 = 0x08;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;

const BTN_TOOL_PEN: u16 = 0x140;
const BTN_TOUCH: u16 = 0x14a;
const BTN_LEFT: u16 = 0x110;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_PRESSURE: u16 = 0x18;
const BUS_USB: u16 = 0x03;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UInputSetup {
    id: InputId,
    name: [u8; UINPUT_MAX_NAME_SIZE],
    ff_effects_max: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UInputAbsSetup {
    code: u16,
    absinfo: InputAbsInfo,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KernelInputEvent {
    tv_sec: i64,
    tv_usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

unsafe extern "C" {
    fn ioctl(fd: libc_int, request: libc_ulong, ...) -> libc_int;
}

fn check_ioctl(ret: libc_int) -> io::Result<()> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub struct UInputStylus {
    file: File,
    filter_x: OneEuroFilter,
    filter_y: OneEuroFilter,
    pressure_est: VelocityPressure,
}

impl UInputStylus {
    pub fn create(name: &str) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).open("/dev/uinput")?;
        let fd = file.as_raw_fd();

        unsafe {
            check_ioctl(ioctl(fd, UI_SET_EVBIT, EV_SYN as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_EVBIT, EV_KEY as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_EVBIT, EV_ABS as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_EVBIT, EV_REL as libc_int))?;

            check_ioctl(ioctl(fd, UI_SET_KEYBIT, BTN_TOOL_PEN as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_KEYBIT, BTN_LEFT as libc_int))?;

            check_ioctl(ioctl(fd, UI_SET_ABSBIT, ABS_X as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_ABSBIT, ABS_Y as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_ABSBIT, ABS_PRESSURE as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_RELBIT, REL_X as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_RELBIT, REL_Y as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_RELBIT, REL_WHEEL as libc_int))?;
            check_ioctl(ioctl(fd, UI_SET_RELBIT, REL_HWHEEL as libc_int))?;

            let abs_info = InputAbsInfo {
                value: 0,
                minimum: 0,
                maximum: 65535,
                fuzz: 0,
                flat: 0,
                resolution: 100,
            };

            for code in [ABS_X, ABS_Y, ABS_PRESSURE] {
                let abs = UInputAbsSetup {
                    code,
                    absinfo: abs_info,
                };
                check_ioctl(ioctl(fd, UI_ABS_SETUP, &abs as *const UInputAbsSetup))?;
            }

            let mut dev_name = [0u8; UINPUT_MAX_NAME_SIZE];
            let bytes = name.as_bytes();
            let copy_len = bytes.len().min(UINPUT_MAX_NAME_SIZE - 1);
            dev_name[..copy_len].copy_from_slice(&bytes[..copy_len]);

            let setup = UInputSetup {
                id: InputId {
                    bustype: BUS_USB,
                    vendor: 0x1209, // Generic pid.codes test vendor
                    product: 0x5347, // 'SG'
                    version: 1,
                },
                name: dev_name,
                ff_effects_max: 0,
            };

            check_ioctl(ioctl(fd, UI_DEV_SETUP, &setup as *const UInputSetup))?;
            check_ioctl(ioctl(fd, UI_DEV_CREATE))?;
        }

        Ok(Self {
            file,
            filter_x: OneEuroFilter::stylus_default(),
            filter_y: OneEuroFilter::stylus_default(),
            pressure_est: VelocityPressure::new(2.0),
        })
    }

    pub fn inject(&mut self, ev: &InputEvent) -> io::Result<()> {
        let dt_s = if ev.dt_us > 0 {
            (ev.dt_us as f32) * 1e-6
        } else {
            1.0 / 120.0
        };

        let (sx, sy, pressure) = match ev.action {
            TouchAction::Down => {
                self.filter_x.reset();
                self.filter_y.reset();
                self.pressure_est.reset();
                let x = self.filter_x.filter(ev.x as f32, dt_s);
                let y = self.filter_y.filter(ev.y as f32, dt_s);
                let p = if ev.flags & InputEvent::FLAG_SIMULATED_PRESSURE != 0 {
                    self.pressure_est.update(ev.x, ev.y, ev.dt_us)
                } else {
                    ev.pressure
                };
                (x, y, p)
            }
            TouchAction::Move | TouchAction::HoverMove => {
                let x = self.filter_x.filter(ev.x as f32, dt_s);
                let y = self.filter_y.filter(ev.y as f32, dt_s);
                let p = if ev.action == TouchAction::HoverMove {
                    0
                } else if ev.flags & InputEvent::FLAG_SIMULATED_PRESSURE != 0 {
                    self.pressure_est.update(ev.x, ev.y, ev.dt_us)
                } else {
                    ev.pressure
                };
                (x, y, p)
            }
            TouchAction::Up | TouchAction::Cancel => {
                let x = ev.x as f32;
                let y = ev.y as f32;
                (x, y, 0)
            }
        };

        let xi = sx.round().clamp(0.0, 65535.0) as i32;
        let yi = sy.round().clamp(0.0, 65535.0) as i32;
        let pi = pressure as i32;

        match ev.action {
            TouchAction::Down => {
                self.emit(EV_KEY, BTN_TOOL_PEN, 1)?;
                self.emit(EV_KEY, BTN_TOUCH, 1)?;
                self.emit(EV_ABS, ABS_X, xi)?;
                self.emit(EV_ABS, ABS_Y, yi)?;
                self.emit(EV_ABS, ABS_PRESSURE, pi)?;
            }
            TouchAction::Move => {
                self.emit(EV_ABS, ABS_X, xi)?;
                self.emit(EV_ABS, ABS_Y, yi)?;
                self.emit(EV_ABS, ABS_PRESSURE, pi)?;
            }
            TouchAction::HoverMove => {
                self.emit(EV_KEY, BTN_TOOL_PEN, 1)?;
                self.emit(EV_ABS, ABS_X, xi)?;
                self.emit(EV_ABS, ABS_Y, yi)?;
                self.emit(EV_ABS, ABS_PRESSURE, 0)?;
            }
            TouchAction::Up | TouchAction::Cancel => {
                self.emit(EV_ABS, ABS_PRESSURE, 0)?;
                self.emit(EV_KEY, BTN_TOUCH, 0)?;
                self.emit(EV_KEY, BTN_TOOL_PEN, 0)?;
            }
        }
        self.emit(EV_SYN, SYN_REPORT, 0)
    }

    pub fn scroll(&mut self, dx: i32, dy: i32) -> io::Result<()> {
        // Scale pixel deltas to scroll wheel notches (Niri needs larger values)
        let sx = (dx * 10).clamp(-1270, 1270);
        let sy = (dy * 10).clamp(-1270, 1270);
        if sx != 0 {
            self.emit(EV_REL, REL_HWHEEL, sx)?;
        }
        if sy != 0 {
            self.emit(EV_REL, REL_WHEEL, sy)?;
        }
        if sx != 0 || sy != 0 {
            self.emit(EV_SYN, SYN_REPORT, 0)?;
        }
        Ok(())
    }

    #[inline]
    fn emit(&mut self, type_: u16, code: u16, value: i32) -> io::Result<()> {
        let ev = KernelInputEvent {
            tv_sec: 0,
            tv_usec: 0,
            type_,
            code,
            value,
        };
        let bytes = unsafe {
            core::slice::from_raw_parts(
                &ev as *const KernelInputEvent as *const u8,
                core::mem::size_of::<KernelInputEvent>(),
            )
        };
        self.file.write_all(bytes)
    }
}

impl Drop for UInputStylus {
    fn drop(&mut self) {
        unsafe {
            let _ = ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}
