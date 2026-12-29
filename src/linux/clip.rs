//! Writing a snippet the way a paste does, on Linux: Snippets owns the clipboard and hands
//! the text over when an application asks for it, which is the proof the paste has been
//! read. What the clipboard held before comes back 400 ms after that read (an application
//! may read more than once for one paste), or after 10 s if nobody read it. It never comes
//! back over something copied meanwhile: then the new copy stays.
//!
//! Two ways to own the clipboard: Wayland's data-control protocol where the compositor has
//! it (KDE, wlroots: `clip_wl`), else the X11 selection (an X11 session, and GNOME through
//! Xwayland: `clip_x11`). Each runs on a thread of its own, so a slow application never
//! makes the keys wait more than the short time a paste is given.
//!
//! Programs that read every change (clipboard managers) read before the paste key goes
//! out: those reads do not count. The text also carries KDE's "secret" hint, so Klipper
//! keeps it out of its history.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The application in front has read the paste: the old content comes back this much later.
pub const AFTER_READ: Duration = Duration::from_millis(400);
/// After the text is handed over, how long the application is given to put it in before
/// the next keys go out.
pub const INSERT: Duration = Duration::from_millis(40);
/// Nobody read it: the old content comes back anyway after this long.
pub const UNREAD: Duration = Duration::from_secs(10);
/// Past this much, the rest of a huge clipboard is not kept (it would stall the paste).
pub const SAVE_CAP: usize = 32 << 20;
/// Saving the old content never takes longer than this, all formats together.
pub const SAVE_TIME: Duration = Duration::from_millis(1200);

/// The text formats the snippet is offered in.
pub const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
    "TEXT",
];
/// KDE's clipboard history skips content that carries this, set to "secret".
pub const SECRET_HINT: &str = "x-kde-passwordManagerHint";

/// Offered with everything Snippets puts on the clipboard, so it knows its own offer when
/// the compositor shows it back (and never reads it as "what the clipboard held").
pub const OWN_MARK: &str = "application/x-snippets-own";

/// What the clipboard held: each format with its bytes.
pub type Saved = Vec<(String, Vec<u8>)>;

#[derive(Default)]
pub struct Times {
    /// When the current offer was made, and the last time any program read it.
    pub offered: Option<Instant>,
    pub last_read: Option<Instant>,
    /// When the paste key for it went out, and when it was read after that.
    pub pasted: Option<Instant>,
    pub read: Option<Instant>,
    /// When the paste's text had been handed over in full (the application inserts it
    /// after that, in its own time).
    pub handed: Option<Instant>,
}

/// Shared by Snippets' main thread and the clipboard thread.
pub struct Shared {
    pub times: Mutex<Times>,
    pub cv: Condvar,
    /// A program has read an offer before its paste key: one that reads every change (a
    /// clipboard manager) runs here, so pastes give it time first (see `Clip::settle`).
    pub watcher: std::sync::atomic::AtomicBool,
}

impl Shared {
    /// A program read the text on offer (called by the clipboard thread). True when it is
    /// the paste: it came after the paste key.
    pub fn was_read(&self) -> bool {
        let mut t = self.times.lock().unwrap();
        let now = Instant::now();
        t.last_read = Some(now);
        let paste = t.pasted.is_some_and(|p| t.offered.is_some_and(|o| p >= o));
        if paste && t.read.is_none() {
            t.read = Some(now);
            self.cv.notify_all();
        }
        if !paste {
            self.watcher.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        paste
    }

    /// The text for the paste has been handed over in full.
    pub fn handed_over(&self) {
        let mut t = self.times.lock().unwrap();
        if t.handed.is_none() {
            t.handed = Some(Instant::now());
            self.cv.notify_all();
        }
    }

    pub fn offered(&self) {
        let mut t = self.times.lock().unwrap();
        *t = Times { offered: Some(Instant::now()), ..Times::default() };
    }
}

pub enum Cmd {
    Put(String, Sender<bool>),
    /// Put the old content back now (quitting).
    Restore(Sender<()>),
}

pub struct Clip {
    pub shared: Arc<Shared>,
    tx: Sender<Cmd>,
    wake: Waker,
    pub kind: &'static str,
}

/// Wakes the clipboard thread from its wait (an eventfd it polls with its connection).
#[derive(Clone)]
pub struct Waker(pub i32);

impl Waker {
    pub fn new() -> Waker {
        Waker(unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })
    }

    pub fn wake(&self) {
        let one: u64 = 1;
        unsafe {
            libc::write(self.0, &one as *const u64 as *const _, 8);
        }
    }

    pub fn drain(&self) {
        let mut v: u64 = 0;
        unsafe {
            libc::read(self.0, &mut v as *mut u64 as *mut _, 8);
        }
    }
}

impl Clip {
    /// The first way that works here, or None (then snippets are typed key by key).
    pub fn start() -> Option<Clip> {
        let shared = Arc::new(Shared { times: Mutex::new(Times::default()), cv: Condvar::new(), watcher: Default::default() });
        let wake = Waker::new();
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let (tx, rx) = channel();
            match super::clip_wl::start(shared.clone(), rx, wake.clone()) {
                Ok(kind) => return Some(Clip { shared, tx, wake, kind }),
                Err(e) => super::log(&format!("clipboard: no Wayland data-control ({e})")),
            }
        }
        if std::env::var_os("DISPLAY").is_some() {
            let (tx, rx) = channel();
            match super::clip_x11::start(shared.clone(), rx, wake.clone()) {
                Ok(()) => return Some(Clip { shared, tx, wake, kind: "X11 selection" }),
                Err(e) => super::log(&format!("clipboard: no X11 selection ({e})")),
            }
        }
        None
    }

    /// Offer `text` on the clipboard, keeping what was there. False when the clipboard
    /// could not be had: the caller types the text instead.
    pub fn put(&self, text: &str) -> bool {
        let (tx, rx) = channel();
        if self.tx.send(Cmd::Put(text.to_string(), tx)).is_err() {
            return false;
        }
        self.wake.wake();
        rx.recv_timeout(SAVE_TIME + Duration::from_millis(800)).unwrap_or(false)
    }

    /// Wait until the programs that read every change have done so: at least 25 ms after
    /// the offer (150 ms once such a program has been seen), then 25 ms with no read,
    /// 300 ms at most. Reads after the paste key count as the paste, so theirs must come
    /// first.
    pub fn settle(&self) {
        let start = Instant::now();
        let seen = self.shared.watcher.load(std::sync::atomic::Ordering::Relaxed);
        let min = Duration::from_millis(if seen { 150 } else { 25 });
        loop {
            let quiet = {
                let t = self.shared.times.lock().unwrap();
                let since_offer = t.offered.map_or(Duration::MAX, |o| o.elapsed());
                let since_read = t.last_read.map_or(Duration::MAX, |r| r.elapsed());
                since_offer >= min && since_read >= Duration::from_millis(25)
            };
            if quiet || start.elapsed() >= Duration::from_millis(300) {
                return;
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// The paste key is going out now.
    pub fn pasted(&self) {
        self.shared.times.lock().unwrap().pasted = Some(Instant::now());
    }

    /// Wait for the application to read the paste, `max` at most. True when it did. The
    /// text is then handed over in full, and the application is given `INSERT` to put it
    /// in: it reads it in its own time (GTK and Qt do it asynchronously), and a key sent
    /// sooner could land before the text.
    pub fn wait_read(&self, max: Duration) -> bool {
        let t = self.shared.times.lock().unwrap();
        let (t, _) = self
            .shared
            .cv
            .wait_timeout_while(t, max, |t| t.handed.is_none())
            .unwrap();
        let read = t.read.is_some();
        let handed = t.handed.is_some();
        drop(t);
        if handed {
            std::thread::sleep(INSERT);
        }
        read
    }

    pub fn restore_now(&self) {
        let (tx, rx) = channel();
        if self.tx.send(Cmd::Restore(tx)).is_ok() {
            self.wake.wake();
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

/// When the old content is due back.
pub fn restore_due(t: &Times) -> Option<Instant> {
    match (t.read, t.offered) {
        (Some(r), _) => Some(r + AFTER_READ),
        (None, Some(o)) => Some(o + UNREAD),
        _ => None,
    }
}

/// The formats worth keeping from what the clipboard held: not the ones that only describe
/// the selection, and the text ones Snippets offers itself only once.
pub fn keep_type(t: &str) -> bool {
    !matches!(
        t,
        "TARGETS" | "MULTIPLE" | "TIMESTAMP" | "SAVE_TARGETS" | "DELETE" | "INCR" | "_NET_WM_NAME"
            | OWN_MARK
    ) && !t.starts_with("x-kde-")
        || t == SECRET_HINT
}

/// Read a pipe to its end, `deadline` at most, `cap` bytes at most (None past either).
pub fn read_pipe(fd: std::os::fd::OwnedFd, deadline: Instant, cap: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let mut f = std::fs::File::from(fd);
    unsafe {
        let flags = libc::fcntl(f.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(f.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let n = unsafe { libc::poll(&mut p, 1, left.as_millis().max(1) as i32) };
        if n <= 0 {
            return None;
        }
        match f.read(&mut buf) {
            Ok(0) => return Some(out),
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() > cap {
                    return None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Write bytes to an application's pipe and close it, on a thread of its own (a slow
/// reader must not hold up the clipboard thread).
pub fn write_pipe(fd: std::os::fd::OwnedFd, bytes: Vec<u8>, paste: Option<Arc<Shared>>) {
    std::thread::spawn(move || {
        use std::io::Write;
        let mut f = std::fs::File::from(fd);
        let _ = f.write_all(&bytes);
        drop(f);
        if let Some(s) = paste {
            s.handed_over();
        }
    });
}

/// The bytes offered for `mime`, while a snippet is on offer.
pub fn snippet_bytes(text: &str, mime: &str) -> Option<Vec<u8>> {
    if mime == SECRET_HINT {
        return Some(b"secret".to_vec());
    }
    if mime == "STRING" {
        // Latin-1, as X11 defines it
        return Some(text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect());
    }
    if TEXT_TYPES.contains(&mime) {
        return Some(text.as_bytes().to_vec());
    }
    None
}

pub fn offered_types() -> Vec<&'static str> {
    let mut v = TEXT_TYPES.to_vec();
    v.push(SECRET_HINT);
    v
}

pub fn recv_all(rx: &Receiver<Cmd>) -> Vec<Cmd> {
    let mut v = Vec::new();
    while let Ok(c) = rx.try_recv() {
        v.push(c);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reads_after_the_paste_key_count() {
        let s = Shared { times: Mutex::new(Times::default()), cv: Condvar::new(), watcher: Default::default() };
        s.offered();
        assert!(!s.was_read()); // a clipboard manager, before the key
        assert!(s.times.lock().unwrap().read.is_none());
        s.times.lock().unwrap().pasted = Some(Instant::now());
        assert!(s.was_read());
        let t = s.times.lock().unwrap();
        assert!(restore_due(&t).unwrap() >= t.read.unwrap() + AFTER_READ);
    }

    #[test]
    fn unread_comes_back_after_ten_seconds() {
        let s = Shared { times: Mutex::new(Times::default()), cv: Condvar::new(), watcher: Default::default() };
        s.offered();
        let t = s.times.lock().unwrap();
        assert_eq!(restore_due(&t), Some(t.offered.unwrap() + UNREAD));
    }

    #[test]
    fn formats() {
        assert!(keep_type("text/html") && keep_type("image/png") && keep_type(SECRET_HINT));
        assert!(!keep_type("TARGETS") && !keep_type("x-kde-onlyReplaceEmpty"));
        assert_eq!(snippet_bytes("é", "UTF8_STRING"), Some("é".as_bytes().to_vec()));
        assert_eq!(snippet_bytes("x", "image/png"), None);
        assert_eq!(snippet_bytes("x", SECRET_HINT), Some(b"secret".to_vec()));
    }
}
