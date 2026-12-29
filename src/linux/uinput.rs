//! Snippets' own keyboard: a uinput device. Every key Snippets lets through from the real
//! keyboards (which it holds, see `input`) and every key it types itself goes out here, in
//! order. The desktop writes the Caps Lock and Num Lock lights to it; they are passed on to
//! the real keyboards.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_LED: u16 = 0x11;
pub const SYN_REPORT: u16 = 0;

/// The name the device shows; also how `input` knows to leave it alone.
pub const NAME: &str = "Snippets keyboard";

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_LEDBIT: libc::c_ulong = 0x4004_5569;

const fn ui_get_sysname(len: usize) -> libc::c_ulong {
    (2 << 30) | ((len as libc::c_ulong) << 16) | 0x552c
}

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

/// One input event as the kernel takes it (struct input_event on 64-bit Linux).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawEvent {
    pub sec: i64,
    pub usec: i64,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl RawEvent {
    pub fn new(kind: u16, code: u16, value: i32) -> RawEvent {
        RawEvent { sec: 0, usec: 0, kind, code, value }
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(self as *const _ as *const u8, std::mem::size_of::<RawEvent>())
        }
    }
}

pub struct Uinput {
    file: File,
    /// `/sys/devices/virtual/input/inputN`: its event node is not one to read.
    pub sys: PathBuf,
    /// Pause after each key, so no application drops one sent too fast.
    pub gap: std::time::Duration,
}

impl Uinput {
    pub fn new() -> Result<Uinput, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/uinput")
            .map_err(|e| format!("cannot open /dev/uinput ({e}): run install.sh, then log in again"))?;
        let fd = file.as_raw_fd();
        unsafe {
            let ok = |r: libc::c_int| if r < 0 { Err(std::io::Error::last_os_error().to_string()) } else { Ok(()) };
            ok(libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int))?;
            // keys and the keyboard range of the kernel's codes, not the mouse buttons
            for code in (1..0x100).chain(0x160..0x2ff) {
                ok(libc::ioctl(fd, UI_SET_KEYBIT, code as libc::c_int))?;
            }
            ok(libc::ioctl(fd, UI_SET_EVBIT, EV_LED as libc::c_int))?;
            for led in 0..5 {
                ok(libc::ioctl(fd, UI_SET_LEDBIT, led as libc::c_int))?;
            }
            let mut setup = UinputSetup {
                id: InputId { bustype: 0x06, vendor: 0x5350, product: 0x0001, version: 1 },
                name: [0; 80],
                ff_effects_max: 0,
            };
            setup.name[..NAME.len()].copy_from_slice(NAME.as_bytes());
            ok(libc::ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup))?;
            ok(libc::ioctl(fd, UI_DEV_CREATE))?;
            let mut name = [0u8; 64];
            ok(libc::ioctl(fd, ui_get_sysname(name.len()), name.as_mut_ptr()))?;
            let len = name.iter().position(|b| *b == 0).unwrap_or(name.len());
            let sys = PathBuf::from("/sys/devices/virtual/input")
                .join(String::from_utf8_lossy(&name[..len]).as_ref());
            // the desktop needs a moment to see a new keyboard before keys from it count
            std::thread::sleep(std::time::Duration::from_millis(300));
            Ok(Uinput { file, sys, gap: std::time::Duration::from_micros(1500) })
        }
    }

    /// A second handle on the device, to read the lights the desktop sets.
    pub fn lights_reader(&self) -> Option<File> {
        let fd = unsafe { libc::dup(self.file.as_raw_fd()) };
        (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
    }

    fn send(&mut self, events: &[RawEvent]) {
        let mut bytes = Vec::with_capacity(events.len() * 24);
        for e in events {
            bytes.extend_from_slice(e.bytes());
        }
        for _ in 0..50 {
            match self.file.write(&bytes) {
                Ok(_) => return,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1))
                }
                Err(_) => return,
            }
        }
    }

    /// One key down (1), up (0) or repeated (2), with its report.
    pub fn key(&mut self, code: u16, value: i32) {
        self.send(&[RawEvent::new(EV_KEY, code, value), RawEvent::new(EV_SYN, SYN_REPORT, 0)]);
        if value != 2 {
            std::thread::sleep(self.gap);
        }
    }

    /// A key the user typed, sent on at once (no pause: the user sets the pace).
    pub fn pass(&mut self, code: u16, value: i32) {
        self.send(&[RawEvent::new(EV_KEY, code, value), RawEvent::new(EV_SYN, SYN_REPORT, 0)]);
    }

    pub fn tap(&mut self, code: u16) {
        self.key(code, 1);
        self.key(code, 0);
    }
}

impl Drop for Uinput {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

/// Read the light changes waiting on the device's second handle: (led, on).
pub fn read_lights(f: &mut File) -> Vec<(u16, bool)> {
    let mut out = Vec::new();
    let mut buf = [0u8; 24 * 16];
    while let Ok(n) = f.read(&mut buf) {
        if n == 0 {
            break;
        }
        for chunk in buf[..n].as_chunks::<24>().0 {
            let kind = u16::from_ne_bytes([chunk[16], chunk[17]]);
            let code = u16::from_ne_bytes([chunk[18], chunk[19]]);
            let value = i32::from_ne_bytes([chunk[20], chunk[21], chunk[22], chunk[23]]);
            if kind == EV_LED {
                out.push((code, value != 0));
            }
        }
    }
    out
}
