//! Touchscreen input read straight from evdev and handed to Slint as pointer events.
//!
//! The Q2's GT911 is declared 800×480 in the device tree, so the kernel announces that range,
//! but the display is 480×272. libinput scales by the announced range and taps land up and
//! to the left. QIDI's own screen reads raw coordinates, so we do the same, with a
//! calibration that can be changed in the settings file.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::settings::TouchCalibration;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0x00;
const BTN_TOUCH: u16 = 0x14a;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

/// `struct input_event` on 64-bit Linux: timeval (16 bytes), type, code, value.
const EVENT_SIZE: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchEvent {
    Down(f32, f32),
    Move(f32, f32),
    Up(f32, f32),
}

/// The first I2C touchscreen under /dev/input/by-path.
pub fn find_device() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("Q2SCREEN_TOUCH") {
        return std::fs::File::open(&path).ok().map(|_| path.into());
    }
    std::fs::read_dir("/dev/input/by-path").ok()?.flatten().map(|e| e.path()).find(|p| {
        let s = p.to_string_lossy();
        s.contains("i2c") && s.ends_with("-event")
    })
}

#[repr(C)]
#[derive(Default, Debug)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// EVIOCGABS(abs) = _IOR('E', 0x40 + abs, struct input_absinfo)
fn abs_info(f: &File, abs: u16) -> Option<AbsInfo> {
    let mut info = AbsInfo::default();
    let req = (2u64 << 30) | ((std::mem::size_of::<AbsInfo>() as u64) << 16) | (0x45 << 8) | (0x40 + abs as u64);
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, &mut info as *mut AbsInfo) };
    (r == 0).then_some(info)
}

/// Read the device on its own thread forever, calling `on_event` with screen pixels.
pub fn spawn(path: &Path, cal: TouchCalibration, on_event: Arc<dyn Fn(TouchEvent) + Send + Sync>) {
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("touch".into())
        .spawn(move || {
            let mut f = match File::open(&path) {
                Ok(f) => f,
                Err(e) => {
                    log::error!("touchscreen {}: {e}", path.display());
                    return;
                }
            };
            for (name, code) in [("X", ABS_MT_POSITION_X), ("Y", ABS_MT_POSITION_Y)] {
                if let Some(i) = abs_info(&f, code) {
                    log::info!("touch {name}: kernel range {}..{}", i.minimum, i.maximum);
                }
            }
            log::info!("touch calibration: {cal:?}");
            let mut reader = Reader::new(cal);
            let mut buf = [0u8; EVENT_SIZE * 32];
            loop {
                let n = match f.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        log::error!("touchscreen {} closed", path.display());
                        return;
                    }
                    Ok(n) => n,
                };
                for ev in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                    let ty = u16::from_ne_bytes([ev[16], ev[17]]);
                    let code = u16::from_ne_bytes([ev[18], ev[19]]);
                    let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                    if let Some(out) = reader.feed(ty, code, value) {
                        on_event(out);
                    }
                }
            }
        })
        .ok();
}

/// Turns raw evdev events into one touch point (the first finger).
struct Reader {
    cal: TouchCalibration,
    raw: (i32, i32),
    slot: i32,
    touching: bool,
    was_touching: bool,
    last: (f32, f32),
    down_raw: (i32, i32),
}

impl Reader {
    fn new(cal: TouchCalibration) -> Self {
        Self { cal, raw: (0, 0), slot: 0, touching: false, was_touching: false, last: (-1.0, -1.0), down_raw: (0, 0) }
    }

    fn feed(&mut self, ty: u16, code: u16, value: i32) -> Option<TouchEvent> {
        match (ty, code) {
            (EV_ABS, ABS_MT_SLOT) => self.slot = value,
            (EV_ABS, ABS_MT_POSITION_X) if self.slot == 0 => self.raw.0 = value,
            (EV_ABS, ABS_MT_POSITION_Y) if self.slot == 0 => self.raw.1 = value,
            // Single-touch axes, for panels that only report those
            (EV_ABS, ABS_X) => self.raw.0 = value,
            (EV_ABS, ABS_Y) => self.raw.1 = value,
            (EV_ABS, ABS_MT_TRACKING_ID) if self.slot == 0 => self.touching = value >= 0,
            (EV_KEY, BTN_TOUCH) => self.touching = value != 0,
            (EV_SYN, SYN_REPORT) => return self.report(),
            _ => {}
        }
        None
    }

    fn report(&mut self) -> Option<TouchEvent> {
        let (x, y) = self.cal.map(self.raw.0, self.raw.1);
        let out = match (self.was_touching, self.touching) {
            (false, true) => {
                self.down_raw = self.raw;
                Some(TouchEvent::Down(x, y))
            }
            (true, true) if (x, y) != self.last => Some(TouchEvent::Move(x, y)),
            (true, false) => {
                // Calibration aid: every tap is logged in raw and screen coordinates.
                log::info!(
                    "tap raw ({}, {}) -> screen ({:.0}, {:.0})",
                    self.down_raw.0,
                    self.down_raw.1,
                    self.last.0,
                    self.last.1
                );
                Some(TouchEvent::Up(self.last.0, self.last.1))
            }
            _ => None,
        };
        self.was_touching = self.touching;
        if self.touching {
            self.last = (x, y);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(r: &mut Reader, x: i32, y: i32) -> Vec<TouchEvent> {
        let mut out = vec![];
        for (t, c, v) in [
            (EV_ABS, ABS_MT_TRACKING_ID, 7),
            (EV_ABS, ABS_MT_POSITION_X, x),
            (EV_ABS, ABS_MT_POSITION_Y, y),
            (EV_KEY, BTN_TOUCH, 1),
            (EV_SYN, SYN_REPORT, 0),
            (EV_ABS, ABS_MT_TRACKING_ID, -1),
            (EV_KEY, BTN_TOUCH, 0),
            (EV_SYN, SYN_REPORT, 0),
        ] {
            out.extend(r.feed(t, c, v));
        }
        out
    }

    #[test]
    fn tap_maps_to_pixels() {
        let mut r = Reader::new(TouchCalibration::default());
        assert_eq!(tap(&mut r, 100, 200), vec![TouchEvent::Down(100.0, 200.0), TouchEvent::Up(100.0, 200.0)]);
    }

    #[test]
    fn calibration_scales_and_inverts() {
        let cal = TouchCalibration { max_x: 800, max_y: 480, invert_y: true, ..Default::default() };
        // 800x480 range onto 480x272, Y flipped
        assert_eq!(cal.map(400, 120), (240.0, 204.0));
    }
}
