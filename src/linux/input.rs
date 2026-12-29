//! Reading the keyboards and mice (`/dev/input/event*`), on a thread of its own.
//!
//! Keyboards are held (EVIOCGRAB): only Snippets gets their keys, and it lets each one go
//! on through its own keyboard (`uinput`) unless it keeps it (the Space of Ctrl+Space, the
//! keys of the list). A keyboard is taken only once no key is down on it, or the desktop
//! would keep a key pressed for ever. Mice and touchpads are only read: a click or a touch
//! means the caret may have moved. New devices are seen within a second; Snippets' own
//! keyboard is never read.

use super::keys;
use super::uinput::{self, RawEvent};
use evdev::raw_stream::RawDevice;
use evdev::{EventType, InputEvent, KeyCode};
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub type Stamp = (std::time::SystemTime, std::time::SystemTime);

#[derive(Debug, Clone, PartialEq)]
pub enum Got {
    /// A key from a keyboard: down 1, up 0, repeat 2. `held`: Snippets holds that keyboard,
    /// so the key reaches nothing unless it is sent on. `at`: when the kernel saw it, and
    /// when this thread read it.
    Key { code: u16, value: i32, held: bool, at: Stamp },
    /// A button or a touch went down on a mouse, touchpad or screen.
    Click,
    /// Events were lost (the kernel's buffer ran over): what was typed is unknown.
    Lost,
    /// A keyboard was taken or let go: which keys are down, by kernel code.
    Down(Vec<u16>),
}

struct Dev {
    dev: RawDevice,
    keyboard: bool,
    /// Held by us now.
    held: bool,
    /// May be held (a plain keyboard that nothing else holds): held while the setting wants
    /// it, once no key is down on it.
    can: bool,
    name: String,
}

fn is_ours(path: &Path, own: &Path) -> bool {
    let Some(node) = path.file_name() else { return false };
    let dev = Path::new("/sys/class/input").join(node).join("device");
    match (std::fs::canonicalize(dev), std::fs::canonicalize(own)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn nonblocking(f: &impl AsRawFd) {
    unsafe {
        let fd = f.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
}

fn has_keys(dev: &RawDevice, codes: &[u16]) -> bool {
    dev.supported_keys()
        .is_some_and(|k| codes.iter().all(|c| k.contains(KeyCode::new(*c))))
}

fn down_keys(dev: &RawDevice) -> Vec<u16> {
    dev.get_key_state()
        .map(|s| s.iter().map(|k| k.code()).filter(|c| *c < keys::BTN_LEFT).collect())
        .unwrap_or_default()
}

static TOLD_NO_RIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn open(path: &Path) -> Option<Dev> {
    let dev = match RawDevice::open(path) {
        Ok(d) => d,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied
                && !TOLD_NO_RIGHT.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                super::log(
                    "cannot read the keyboards (not in the group input yet: run install.sh, then log in \
                     again): Snippets does nothing until then, typing is not affected",
                );
            }
            return None;
        }
    };
    let name = dev.name().unwrap_or("").to_string();
    if name == uinput::NAME {
        return None;
    }
    let letters: Vec<u16> = (keys::KEY_A..=keys::KEY_Z).collect();
    let keyboard = has_keys(&dev, &letters) && has_keys(&dev, &[keys::KEY_SPACE, keys::KEY_ENTER]);
    let pointer = dev
        .supported_keys()
        .is_some_and(|k| k.iter().any(|c| keys::is_click(c.code())));
    if !keyboard && !pointer {
        return None;
    }
    // A keyboard that is also a pointer would need its moves sent on too: only read it.
    let ev = dev.supported_events();
    let mixed = ev.contains(EventType::RELATIVE) || ev.contains(EventType::ABSOLUTE);
    nonblocking(&dev);
    Some(Dev { dev, keyboard, held: false, can: keyboard && !mixed, name })
}

/// Start the thread. `own` is Snippets' keyboard (`Uinput::sys`), `lights` its second
/// handle (the desktop's Caps Lock light goes on to the real keyboards). `grab`: the
/// `grab_keyboard` setting, followed as it changes (a keyboard is taken or let go only while
/// no key is down on it, so no key is ever left pressed).
pub fn start(
    own: PathBuf,
    mut lights: Option<File>,
    tx: Sender<super::Msg>,
    grab: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut devs: HashMap<PathBuf, Dev> = HashMap::new();
            let mut last_scan = Instant::now() - Duration::from_secs(10);
            let send = |g: Got| tx.send(super::Msg::Input(g)).is_ok();
            let mut told_refused = false;
            loop {
                let want = grab.load(std::sync::atomic::Ordering::Relaxed);
                if last_scan.elapsed() >= Duration::from_secs(1) {
                    last_scan = Instant::now();
                    scan(&mut devs, &own);
                }
                // take (or let go of) the keyboards no key is down on
                let mut waiting = false;
                for (path, d) in devs.iter_mut() {
                    let should = d.can && want;
                    if should == d.held {
                        continue;
                    }
                    if !down_keys(&d.dev).is_empty() {
                        waiting = true;
                        continue;
                    }
                    if should {
                        match d.dev.grab() {
                            Ok(()) => {
                                d.held = true;
                                super::log(&format!("keyboard held: {} ({})", d.name, path.display()));
                            }
                            Err(e) => {
                                d.can = false;
                                if !told_refused {
                                    told_refused = true;
                                    super::log(&format!(
                                        "keyboard {} cannot be held ({e}: another program holds it): Snippets \
                                         works on it without holding it",
                                        d.name
                                    ));
                                }
                            }
                        }
                    } else {
                        let _ = d.dev.ungrab();
                        d.held = false;
                        super::log(&format!("keyboard let go (grab_keyboard is off): {}", d.name));
                    }
                }
                let mut fds: Vec<libc::pollfd> = Vec::new();
                let mut order: Vec<PathBuf> = Vec::new();
                for (path, d) in &devs {
                    fds.push(libc::pollfd { fd: d.dev.as_raw_fd(), events: libc::POLLIN, revents: 0 });
                    order.push(path.clone());
                }
                if let Some(l) = &lights {
                    fds.push(libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 });
                }
                let timeout = if waiting { 30 } else { 1000 };
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
                if n <= 0 {
                    continue;
                }
                let mut gone = Vec::new();
                for (i, path) in order.iter().enumerate() {
                    let rev = fds[i].revents;
                    if rev == 0 {
                        continue;
                    }
                    let Some(d) = devs.get_mut(path) else { continue };
                    if rev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        gone.push(path.clone());
                        continue;
                    }
                    let events: Vec<InputEvent> = match d.dev.fetch_events() {
                        Ok(it) => it.collect(),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                        Err(_) => {
                            gone.push(path.clone());
                            continue;
                        }
                    };
                    let read = std::time::SystemTime::now();
                    for e in events {
                        let (kind, code, value) = (e.event_type(), e.code(), e.value());
                        if kind == EventType::SYNCHRONIZATION && code == 3 {
                            if !send(Got::Lost) {
                                return;
                            }
                        } else if kind == EventType::KEY {
                            let g = if keys::is_click(code) {
                                if value != 1 {
                                    continue;
                                }
                                Got::Click
                            } else if d.keyboard {
                                Got::Key { code, value, held: d.held, at: (e.timestamp(), read) }
                            } else {
                                continue;
                            };
                            if !send(g) {
                                return;
                            }
                        }
                    }
                }
                if let Some(l) = lights.as_mut() {
                    if fds.last().is_some_and(|f| f.revents & libc::POLLIN != 0) {
                        let changes = uinput::read_lights(l);
                        for d in devs.values_mut().filter(|d| d.held) {
                            let evs: Vec<InputEvent> = changes
                                .iter()
                                .map(|(led, on)| InputEvent::new(EventType::LED.0, *led, *on as i32))
                                .collect();
                            let _ = d.dev.send_events(&evs);
                        }
                    }
                }
                for path in gone {
                    if let Some(d) = devs.remove(&path) {
                        super::log(&format!("device gone: {} ({})", d.name, path.display()));
                        if d.held && !send(Got::Down(Vec::new())) {
                            return;
                        }
                    }
                }
            }
        })
        .expect("input thread");
}

fn scan(devs: &mut HashMap<PathBuf, Dev>, own: &Path) {
    let Ok(dir) = std::fs::read_dir("/dev/input") else { return };
    for entry in dir.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("event") || devs.contains_key(&path) {
            continue;
        }
        if is_ours(&path, own) {
            continue;
        }
        if let Some(d) = open(&path) {
            super::log(&format!(
                "device: {} ({}) {}",
                d.name,
                path.display(),
                if d.can { "keyboard" } else if d.keyboard { "keyboard, read only" } else { "pointer" }
            ));
            devs.insert(path, d);
        }
    }
}

/// An event to send on through Snippets' keyboard, unchanged.
pub fn raw(code: u16, value: i32) -> RawEvent {
    RawEvent::new(uinput::EV_KEY, code, value)
}
