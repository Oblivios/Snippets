//! The Linux side of Snippets, for Wayland and X11 alike: it reads the keyboards and mice
//! from the kernel (`input`), hands the keys to the typing logic (`core::Typist`), and does
//! what it decides: keys sent through its own keyboard (`uinput`), the clipboard paste with
//! its restore (`clip`), the list window (`list`). Also the tray icon (`tray`).
//!
//! One thread decides and writes (`run_forever`'s loop). Everything else (the devices, the
//! clipboard, the list window, the tray, the settings file) runs on threads of its own and
//! talks to it through one channel (`Msg`), so the state needs no lock and the keys stay in
//! the order they were typed: a key that comes while a paste is on its way waits in the
//! channel and goes in after it.

mod atspi;
mod clip;
mod clip_wl;
mod clip_x11;
mod focus;
mod input;
mod keys;
pub mod list;
mod list_wl;
pub mod paint;
mod tray;
mod uinput;
mod xkb;

use crate::config;
use crate::core::{
    self, Action, Erase, Event, Key, List, ListKey, Platform, Probe, Put, Tail, Timer, Typed, Typist,
    Write,
};
use crate::files::{self, Files, Stats};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How long a paste is given to be read before the keys typed meanwhile go on.
const PASTE_WAIT: Duration = Duration::from_millis(800);
/// The main thread stuck this long on one thing: give the keyboards back (by ending; the
/// service starts Snippets again).
const STUCK: Duration = Duration::from_secs(4);

pub enum Msg {
    Input(input::Got),
    /// The settings file was read again (see `files::Files`).
    Loaded,
    Tray(tray::Cmd),
    List(list::Back),
}

pub fn log(m: &str) {
    eprintln!("snippets: {m}");
}

static TERM: AtomicBool = AtomicBool::new(false);
/// Test hook (SNIPPETS_TEST_HOOKS=1 only): SIGUSR1 makes the main loop hang, to see the
/// watchdog give the keyboards back.
static HANG: AtomicBool = AtomicBool::new(false);

extern "C" fn on_usr1(_: libc::c_int) {
    HANG.store(true, Ordering::Relaxed);
}

/// The time keys take from the kernel to Snippets' keyboard (and, of that, from Snippets
/// reading them to sending them on): logged every 200 keys.
#[derive(Default)]
struct Latency(Vec<u32>, Vec<u32>);

impl Latency {
    fn add(&mut self, (kernel, read): input::Stamp) {
        let now = SystemTime::now();
        let us = |t: SystemTime| now.duration_since(t).map_or(0, |d| d.as_micros() as u32);
        self.0.push(us(kernel));
        self.1.push(us(read));
        if self.0.len() >= 200 {
            let pick = |v: &mut Vec<u32>, q: f64| {
                v.sort_unstable();
                v[((v.len() - 1) as f64 * q) as usize] as f64 / 1000.0
            };
            let (mut a, mut b) = (std::mem::take(&mut self.0), std::mem::take(&mut self.1));
            log(&format!(
                "latency over {} keys: median {:.2} ms, 99th percentile {:.2} ms, max {:.2} ms \
                 (from Snippets reading it: median {:.2}, 99th {:.2})",
                a.len(),
                pick(&mut a, 0.5),
                pick(&mut a, 0.99),
                pick(&mut a, 1.0),
                pick(&mut b, 0.5),
                pick(&mut b, 0.99)
            ));
        }
    }
}
/// Since when (ms since start) the main thread works on one message; 0 when waiting.
static BUSY: AtomicU64 = AtomicU64::new(0);
static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Still working, not stuck (a long text typed key by key).
fn alive() {
    if BUSY.load(Ordering::Relaxed) != 0 {
        BUSY.store(ms(), Ordering::Relaxed);
    }
}

extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::Relaxed);
}

fn watchdog() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(250));
        let since = BUSY.load(Ordering::Relaxed);
        if since != 0 && ms().saturating_sub(since) > STUCK.as_millis() as u64 {
            log("stuck for 4 s: ending, so the keyboards are free again");
            std::process::exit(70);
        }
    });
}

/// Where a lock file says one Snippets runs for this user.
pub fn lock_path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/tmp".into());
    Path::new(&dir).join("snippets.lock")
}

/// Take the lock; None when another Snippets holds it.
fn lock() -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path())
        .ok()?;
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    (r == 0).then_some(f)
}

/// Is a Snippets running for this user (the settings page asks)?
pub fn instance_running() -> bool {
    use std::os::fd::AsRawFd;
    let Ok(f) = std::fs::File::open(lock_path()) else { return false };
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if r == 0 {
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        false
    } else {
        true
    }
}

fn now_iso() -> String {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// The desktop's keyboard layout and where it was read, for the settings page.
pub fn desktop_layout() -> String {
    let (names, from) = xkb::detect();
    format!("{}, from {from}", names.label())
}

/// The keyboard layout to read keys with: the settings', else the desktop's.
fn load_keymap(setting: &str) -> Option<xkb::Keymap> {
    let (names, from) = match xkb::Names::parse(setting) {
        Some(n) => (n, "settings"),
        None => xkb::detect(),
    };
    match xkb::Keymap::new(&names) {
        Ok(k) => {
            log(&format!("keyboard layout {} (from {from})", names.label()));
            Some(k)
        }
        Err(e) => {
            log(&format!("keyboard layout {}: {e}", names.label()));
            xkb::Keymap::new(&xkb::Names::parse("us")?).ok()
        }
    }
}

struct Lin {
    typist: Typist,
    out: uinput::Uinput,
    clip: Option<clip::Clip>,
    focus: focus::Focus,
    /// The window in front for the event being decided (asked once per event).
    active: focus::Active,
    keymap: Option<xkb::Keymap>,
    layout_setting: String,
    /// Keys down now on the held keyboards, by kernel code.
    down: HashSet<u16>,
    caps: bool,
    /// Keys whose press Snippets kept: their repeats and release are kept too.
    kept: HashSet<u16>,
    /// Writes waiting for the key that asked for them, and every modifier, to be let go
    /// (keyboards not held, see `free_key`).
    deferred: Vec<Action>,
    deferred_key: Option<u16>,
    /// Accessibility: the program in focus where nothing else says, the caret on X11.
    atspi: Option<atspi::Atspi>,
    /// The `grab_keyboard` setting, for the input thread.
    grab: Arc<AtomicBool>,
    /// How long keys take to go through, when SNIPPETS_LATENCY is set.
    latency: Option<Latency>,
    /// Right Alt is AltGr here: the logic is told Ctrl is down with it, as Windows does.
    altgr_ctrl: bool,
    timers: HashMap<Timer, Instant>,
    /// Events the actions gave back, to decide on after them.
    queue: VecDeque<Event>,
    list: list::List,
    tx: Sender<Msg>,
    config_path: PathBuf,
    dir: PathBuf,
    config_error: String,
    loaded: String,
    started: String,
    stats: Stats,
    files: Option<Files>,
    tray: Option<tray::Tray>,
    tray_look: Option<tray::Look>,
    quit: bool,
}

struct LinProbe<'a> {
    down: &'a HashSet<u16>,
    caps: bool,
    altgr_ctrl: bool,
    keymap: Option<&'a xkb::Keymap>,
    active: &'a focus::Active,
    list: List,
    skip: &'a [String],
    /// The control with the focus, where AT-SPI says (0 elsewhere).
    control: isize,
}

impl Probe for LinProbe<'_> {
    fn now(&mut self) -> u64 {
        ms()
    }

    fn window(&mut self) -> isize {
        self.active.id
    }

    fn focus(&mut self, _window: isize) -> isize {
        self.control
    }

    fn mods(&mut self) -> [bool; 8] {
        let mut m = keys::MODIFIER_CODES.map(|c| self.down.contains(&c));
        if self.altgr_ctrl && m[5] {
            m[2] = true;
        }
        m
    }

    fn char_of(&mut self, key: Key, scan: u32, shift: bool, altgr: bool) -> Typed {
        let code = if scan > 0 { scan as u16 } else { keys::code_of(key).unwrap_or(0) };
        match self.keymap {
            Some(k) => k.char_of(code, shift, altgr, self.caps),
            None => Typed::Nothing,
        }
    }

    fn list(&mut self) -> List {
        self.list
    }

    fn app(&mut self, _window: isize) -> String {
        let a = self.active;
        if !config::skips(self.skip, &a.app) && a.is_one_of(self.skip) {
            return a.class.clone(); // known by its window class only
        }
        a.app.clone()
    }
}

impl Lin {
    fn decide(&mut self, ev: Event) -> core::Out {
        let engine = self.typist.engine();
        let skip = engine.cfg.settings.skip_apps.clone();
        let mut p = LinProbe {
            down: &self.down,
            caps: self.caps,
            altgr_ctrl: self.altgr_ctrl,
            keymap: self.keymap.as_ref(),
            active: &self.active,
            list: self.list.state(),
            skip: &skip,
            control: self.atspi.as_ref().map_or(0, |a| a.control()),
        };
        let out = self.typist.handle(ev, &mut p);
        for s in &out.used {
            if let Some(sn) = engine.cfg.snippets.get(*s) {
                self.stats.bump(&sn.id, now_iso());
            }
        }
        out
    }

    /// Decide, do, and decide on what the doing gave back, in order.
    fn feed(&mut self, ev: Event) -> bool {
        self.active = self.focus.active();
        let out = self.decide(ev);
        let swallow = out.swallow;
        self.perform(out.actions);
        swallow
    }

    fn perform(&mut self, actions: Vec<Action>) {
        core::perform(self, actions);
        while let Some(ev) = self.queue.pop_front() {
            let out = self.decide(ev);
            core::perform(self, out.actions);
        }
    }

    fn forget(&mut self) {
        let out = self.typist.forget();
        self.perform(out.actions);
    }

    // ── keys ─────────────────────────────────────────────────────────────────────────

    fn got(&mut self, g: input::Got) {
        match g {
            input::Got::Click => {
                let on_list = self.list.pointer_inside();
                self.feed(Event::Click { on_list });
            }
            input::Got::Lost => {
                log("keys were lost: what was typed is forgotten");
                self.forget();
            }
            input::Got::Down(_) => {
                self.down.clear();
                self.forget();
            }
            input::Got::Key { code, value, held, at } => self.key(code, value, held, at),
        }
    }

    fn is_modifier(code: u16) -> bool {
        keys::MODIFIER_CODES.contains(&code)
    }

    fn key(&mut self, code: u16, value: i32, held: bool, at: input::Stamp) {
        if held {
            self.held_key(code, value, at);
        } else {
            self.free_key(code, value);
        }
    }

    /// Send a key on to the application, at once (and time it, when asked).
    fn pass(&mut self, code: u16, value: i32, at: input::Stamp) {
        self.out.pass(code, value);
        if let Some(l) = self.latency.as_mut() {
            l.add(at);
        }
    }

    /// A key from a keyboard Snippets holds: it reaches the application only if sent on.
    fn held_key(&mut self, code: u16, value: i32, at: input::Stamp) {
        let key = keys::key_of(code);
        let altgr = code == keys::KEY_RIGHTALT && self.altgr_ctrl;
        match value {
            1 => {
                self.down.insert(code);
                if code == keys::KEY_CAPSLOCK {
                    self.caps = !self.caps;
                }
                if altgr {
                    self.active = self.focus.active();
                    let _ = self.decide(Event::Key { key: Key::LEFT_CTRL, scan: 0, down: true });
                }
                self.active = self.focus.active();
                let out = self.decide(Event::Key { key, scan: code as u32, down: true });
                if out.swallow {
                    self.kept.insert(code);
                } else {
                    self.pass(code, 1, at);
                }
                self.perform(out.actions);
            }
            0 => {
                self.down.remove(&code);
                // the release goes out first: a Ctrl let go must be up before the write
                // its release asks for
                if !self.kept.remove(&code) {
                    self.pass(code, 0, at);
                }
                self.feed(Event::Key { key, scan: code as u32, down: false });
                if altgr {
                    self.feed(Event::Key { key: Key::LEFT_CTRL, scan: 0, down: false });
                }
            }
            _ => {
                if self.kept.contains(&code) {
                    // a key Snippets kept: its repeats are kept too. A held arrow or
                    // Backspace in the big list goes on moving it (or erasing the search).
                    let nav = matches!(
                        key,
                        Key::UP | Key::DOWN | Key::PAGE_UP | Key::PAGE_DOWN | Key::BACKSPACE
                    );
                    if self.list.state() == List::Big && nav {
                        self.active = self.focus.active();
                        let out = self.decide(Event::Key { key, scan: code as u32, down: true });
                        self.perform(out.actions);
                    }
                    return;
                }
                self.pass(code, 2, at);
                if !Self::is_modifier(code) {
                    // the desktop repeats it at its own pace: what is typed is unknown
                    self.forget();
                }
            }
        }
    }

    /// A key from a keyboard Snippets does not hold (`grab_keyboard` off, or another program
    /// holds it): the application has it already. Snippets still writes, after the fact:
    /// what the key itself did is counted in what is erased; a write waits until every
    /// modifier is let go (keys it does not hold cannot be lifted, and a held Ctrl would make
    /// a Backspace erase a whole word); and what needs a key kept from the application is
    /// not done (Enter never writes, a misclick list does not open, the big list is for the
    /// mouse and any key closes it).
    fn free_key(&mut self, code: u16, value: i32) {
        let key = keys::key_of(code);
        match value {
            1 => {
                self.down.insert(code);
            }
            0 => {
                self.down.remove(&code);
            }
            _ => {
                if !Self::is_modifier(code) {
                    self.deferred.clear();
                    self.deferred_key = None;
                    self.forget();
                }
                return;
            }
        }
        let altgr = code == keys::KEY_RIGHTALT && self.altgr_ctrl;
        if Self::is_modifier(code) {
            if altgr && value == 1 {
                self.feed(Event::Key { key: Key::LEFT_CTRL, scan: 0, down: true });
            }
            self.feed(Event::Key { key, scan: code as u32, down: value == 1 });
            if altgr && value == 0 {
                self.feed(Event::Key { key: Key::LEFT_CTRL, scan: 0, down: false });
            }
            if value == 0 {
                self.flush_deferred();
            }
            return;
        }
        if value == 0 {
            if self.deferred_key == Some(code) {
                self.deferred_key = None;
                self.flush_deferred();
            }
            return;
        }
        // a new key: a write still waiting is out of date (the key is in the application
        // already, so the count of what to erase is wrong): it is dropped, nothing is written
        self.deferred.clear();
        self.deferred_key = None;
        if code == keys::KEY_CAPSLOCK {
            self.caps = !self.caps;
        }
        if self.list.state() == List::Big {
            self.list.hide();
            self.forget();
            return;
        }
        if key == Key::ENTER {
            self.forget();
            return;
        }
        self.active = self.focus.active();
        let did = self.effect(key, code);
        let out = self.decide(Event::Key { key, scan: code as u32, down: true });
        let actions = if out.swallow { self.after_the_fact(out.actions, did) } else { out.actions };
        // Writes wait for this key to be let go: while a key is still down, the desktop
        // takes the same key sent by Snippets (a Backspace, the Space after a snippet) as
        // already pressed and drops it.
        let (later, now): (Vec<Action>, Vec<Action>) = actions
            .into_iter()
            .partition(|a| matches!(a, Action::Write(_) | Action::OpenList { .. }));
        if !later.is_empty() {
            self.deferred.extend(later);
            self.deferred_key = Some(code);
        }
        self.perform(now);
    }

    /// Do the writes that waited, once their key and every modifier are up.
    fn flush_deferred(&mut self) {
        if self.deferred_key.is_none() && !self.any_modifier() && !self.deferred.is_empty() {
            let actions: Vec<Action> = std::mem::take(&mut self.deferred);
            self.perform(actions);
        }
    }

    /// The caret on the screen, for the compact list: X11 only (on Wayland a program does
    /// not know where its window is, so it cannot say where its caret is on the screen).
    fn caret(&self) -> Option<(i32, i32, i32, i32)> {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return None;
        }
        let got = self.atspi.as_ref()?.caret();
        if std::env::var_os("SNIPPETS_DEBUG").is_some() {
            log(&format!("caret from AT-SPI: {got:?}, window {}", self.active.id));
        }
        let ((x, y, w, h), screen) = got?;
        let r = if screen {
            (x, y, w, h)
        } else {
            // inside the window: X11 says where the window is
            let focus::Focus::X11(f) = &self.focus else { return None };
            let (wx, wy, _, _) = f.geometry(self.active.id as u32)?;
            (wx + x, wy + y, w, h)
        };
        atspi::caret_ok(r).then_some(r)
    }

    fn any_modifier(&self) -> bool {
        keys::MODIFIER_CODES.iter().any(|c| self.down.contains(c))
    }

    /// What a key the application already has did there: +1 a character typed, -1 one
    /// erased (Backspace), 0 nothing (a shortcut, a dead key, a key that types nothing).
    fn effect(&self, key: Key, code: u16) -> i32 {
        let d = |c: u16| self.down.contains(&c);
        let ctrl = d(keys::KEY_LEFTCTRL) || d(keys::KEY_RIGHTCTRL);
        let altgr = self.altgr_ctrl && d(keys::KEY_RIGHTALT);
        let alt = d(keys::KEY_LEFTALT) || (d(keys::KEY_RIGHTALT) && !self.altgr_ctrl);
        let win = d(keys::KEY_LEFTMETA) || d(keys::KEY_RIGHTMETA);
        if ctrl || alt || win {
            return 0;
        }
        match key {
            Key::BACKSPACE => -1,
            Key::SPACE | Key::TAB => 1,
            _ => {
                let shift = d(keys::KEY_LEFTSHIFT) || d(keys::KEY_RIGHTSHIFT);
                match self.keymap.as_ref().map(|k| k.char_of(code, shift, altgr, self.caps)) {
                    Some(Typed::Char(c)) if !c.is_control() => 1,
                    _ => 0,
                }
            }
        }
    }

    /// The actions for a key the logic would have kept, made right for one the application
    /// already has (see `free_key`).
    fn after_the_fact(&mut self, actions: Vec<Action>, did: i32) -> Vec<Action> {
        let adjust = |n: usize| (n as i32 + did).max(0) as usize;
        let mut first = true;
        let mut out = Vec::new();
        let mut dropped = false;
        for a in actions {
            match a {
                Action::Write(mut w) => {
                    if first {
                        if let Erase::Back(n) = &mut w.erase {
                            *n = adjust(*n);
                        }
                        first = false;
                    }
                    // keys Snippets does not hold cannot be lifted: it waits for them instead
                    w.lift.clear();
                    out.push(Action::Write(w));
                }
                Action::OpenList { preset: Some(_), .. } => dropped = true,
                Action::OpenList { delete, preset: None, note, restore } => {
                    let delete = if first { adjust(delete) } else { delete };
                    first = false;
                    out.push(Action::OpenList { delete, preset: None, note, restore });
                }
                a => out.push(a),
            }
        }
        if dropped {
            // the logic took the misclick off what was typed; it is still there
            out.extend(self.typist.forget().actions);
        }
        out
    }

    // ── writing ──────────────────────────────────────────────────────────────────────

    /// The real code to send for a key the logic names, None for the Ctrl it was only
    /// told about (AltGr).
    fn real(&self, k: Key) -> Option<u16> {
        let code = keys::code_of(k)?;
        if self.altgr_ctrl && code == keys::KEY_LEFTCTRL && !self.down.contains(&keys::KEY_LEFTCTRL) {
            return None;
        }
        Some(code)
    }

    /// Type one character with the keyboard layout. False when no key makes it.
    fn type_char(&mut self, c: char, enter_newline: bool) -> bool {
        match c {
            '\r' => return true,
            '\n' => {
                if enter_newline {
                    self.out.tap(keys::KEY_ENTER);
                } else {
                    self.out.key(keys::KEY_LEFTSHIFT, 1);
                    self.out.tap(keys::KEY_ENTER);
                    self.out.key(keys::KEY_LEFTSHIFT, 0);
                }
                return true;
            }
            '\t' => {
                self.out.tap(keys::KEY_TAB);
                return true;
            }
            _ => {}
        }
        let Some(k) = self.keymap.as_ref() else { return false };
        let Some(mut s) = k.stroke(c) else { return false };
        if self.caps && k.char_of(s.code, s.shift, s.altgr, true) != Typed::Char(c) {
            s.shift = !s.shift; // Caps Lock is on: a letter wants the other Shift
        }
        if s.shift {
            self.out.key(keys::KEY_LEFTSHIFT, 1);
        }
        if s.altgr {
            self.out.key(keys::KEY_RIGHTALT, 1);
        }
        self.out.tap(s.code);
        if s.altgr {
            self.out.key(keys::KEY_RIGHTALT, 0);
        }
        if s.shift {
            self.out.key(keys::KEY_LEFTSHIFT, 0);
        }
        true
    }

    fn typeable(&self, text: &str) -> bool {
        text.chars()
            .all(|c| "\r\n\t".contains(c) || self.keymap.as_ref().is_some_and(|k| k.stroke(c).is_some()))
    }

    /// Type a text key by key; what no key makes is left out (said in the log).
    fn type_text(&mut self, text: &str, enter_newline: bool) {
        for c in text.chars() {
            if !self.type_char(c, enter_newline) {
                log(&format!("no key makes {c:?} on this layout: left out"));
            }
            alive();
        }
    }

    /// The paste keys for the program in front: Ctrl+Shift+V in a terminal.
    fn paste_keys(&self) -> (bool, u16) {
        let engine = self.typist.engine();
        let s = &engine.cfg.settings;
        let shift = s.always_shift_paste || self.active.is_one_of(&s.shift_paste_apps);
        let v = self
            .keymap
            .as_ref()
            .and_then(|k| k.stroke('v'))
            .map_or(keys::KEY_V, |s| s.code);
        (shift, v)
    }

    /// One paste of `text`, with the clipboard put back after. False when the clipboard
    /// cannot be had.
    fn paste(&mut self, text: &str) -> bool {
        let Some(clip) = self.clip.as_ref() else { return false };
        if !clip.put(text) {
            log("clipboard could not be had: typing instead");
            return false;
        }
        clip.settle();
        let (shift, v) = self.paste_keys();
        if std::env::var_os("SNIPPETS_DEBUG").is_some() {
            log(&format!(
                "paste with {} into {:?} / {:?}",
                if shift { "Ctrl+Shift+V" } else { "Ctrl+V" },
                self.active.app,
                self.active.class
            ));
        }
        clip.pasted();
        self.out.key(keys::KEY_LEFTCTRL, 1);
        if shift {
            self.out.key(keys::KEY_LEFTSHIFT, 1);
        }
        self.out.tap(v);
        if shift {
            self.out.key(keys::KEY_LEFTSHIFT, 0);
        }
        self.out.key(keys::KEY_LEFTCTRL, 0);
        let start = Instant::now();
        let read = self.clip.as_ref().is_some_and(|c| c.wait_read(PASTE_WAIT));
        if read {
            log(&format!("paste read after {} ms", start.elapsed().as_millis()));
        } else {
            log("paste not read yet: the keys typed since go on, the old clipboard comes back in 10 s");
        }
        true
    }

    // ── files and state ──────────────────────────────────────────────────────────────

    fn apply(&mut self, read: Result<config::Config, String>) {
        match read {
            Ok(cfg) => {
                self.grab.store(cfg.settings.grab_keyboard, Ordering::Relaxed);
                if cfg.settings.keyboard_layout != self.layout_setting || self.keymap.is_none() {
                    self.layout_setting = cfg.settings.keyboard_layout.clone();
                    self.keymap = load_keymap(&self.layout_setting);
                    self.altgr_ctrl = self.keymap.as_ref().is_some_and(|k| k.ralt_is_altgr);
                }
                let out = self.typist.set_config(cfg);
                self.perform(out.actions);
                self.config_error.clear();
                self.loaded = now_iso();
            }
            Err(e) => {
                log(&format!("settings file: {e}"));
                self.config_error = e;
            }
        }
        self.write_state(true);
        self.tray_update();
    }

    fn write_file(&self, name: &str, text: String) {
        let path = self.dir.join(name);
        match &self.files {
            Some(f) => f.write(path, text),
            None => files::write_atomic(&path, &text),
        }
    }

    fn write_state(&self, running: bool) {
        let text = files::State {
            running,
            started: &self.started,
            config: &self.config_path,
            config_error: &self.config_error,
            loaded: &self.loaded,
            snippets: self.typist.engine().cfg.snippets.len(),
            paused: self.typist.paused(),
        }
        .text();
        self.write_file("state.json", text);
    }

    fn save_stats(&mut self) {
        if let Some(text) = self.stats.changed() {
            self.write_file("stats.json", text);
        }
    }

    fn tray_update(&mut self) {
        let Some(t) = &self.tray else { return };
        let engine = self.typist.engine();
        let off = self.typist.paused() || !engine.cfg.settings.enabled;
        let look = tray::Look {
            paused: off,
            snippets: engine.cfg.snippets.len(),
            written: self.stats.total,
            problem: !self.config_error.is_empty(),
        };
        if self.tray_look != Some(look) {
            t.update(look);
            self.tray_look = Some(look);
        }
    }

    fn tray_cmd(&mut self, c: tray::Cmd) {
        match c {
            tray::Cmd::Pause => {
                let out = self.typist.set_paused(!self.typist.paused());
                self.perform(out.actions);
                self.write_state(true);
                self.tray_update();
            }
            tray::Cmd::Settings => crate::settings::open_from_tray(&self.config_path),
            tray::Cmd::Reload => {
                // the layout too: it may have been changed in the desktop's settings
                self.keymap = load_keymap(&self.layout_setting);
                self.altgr_ctrl = self.keymap.as_ref().is_some_and(|k| k.ralt_is_altgr);
                if let Some(f) = &self.files {
                    f.reload();
                }
            }
            tray::Cmd::Quit => {
                let _ = std::fs::write(self.dir.join("stopped"), now_iso());
                self.quit = true;
            }
        }
    }

    fn list_back(&mut self, b: list::Back) {
        match b {
            list::Back::Chose(i) => {
                self.list.hide();
                self.feed(Event::ListChose(i));
            }
            list::Back::Wheel(d) => self.list.wheel(d),
        }
    }

    fn next_timer(&self) -> Option<Instant> {
        self.timers.values().min().copied()
    }

    fn due_timers(&mut self) {
        let now = Instant::now();
        let due: Vec<Timer> = self.timers.iter().filter(|(_, at)| **at <= now).map(|(t, _)| *t).collect();
        for t in due {
            self.timers.remove(&t);
            self.feed(Event::Timer(t));
        }
    }
}

impl Platform for Lin {
    fn write(&mut self, w: Write) {
        let lift: Vec<u16> = w.lift.iter().filter_map(|k| self.real(*k)).collect();
        for c in &lift {
            self.out.key(*c, 0);
        }
        match w.erase {
            Erase::Nothing => {}
            Erase::Back(n) => {
                for _ in 0..n {
                    self.out.tap(keys::KEY_BACKSPACE);
                }
            }
            Erase::Select(_) => {
                // never asked for here (`look_for_written` always says not found), and
                // nothing can select text safely on Linux: write nothing
                self.queue.push_back(Event::SwitchFailed);
                if !w.lift.is_empty() {
                    self.queue.push_back(Event::JobEnd);
                }
                return;
            }
        }
        match w.put {
            Put::Paste { text, enter_newline } => {
                if !self.paste(&text) {
                    self.type_text(&text, enter_newline);
                }
            }
            Put::Type(text) => {
                if !self.typeable(&text) && self.paste(&text) {
                } else {
                    self.type_text(&text, false);
                }
            }
        }
        match w.tail {
            Tail::None => {}
            Tail::Char(c) => {
                if !self.type_char(c, false) {
                    let _ = self.paste(&c.to_string());
                }
            }
            Tail::Key(k) => {
                if let Some(code) = keys::code_of(k) {
                    self.out.tap(code);
                }
            }
        }
        if !w.lift.is_empty() {
            self.queue.push_back(Event::JobEnd);
        }
    }

    fn press(&mut self, keys: Vec<Key>) {
        for k in keys {
            if let Some(code) = self.real(k) {
                // only if it is still held: it may have been let go meanwhile
                if self.down.contains(&code) {
                    self.out.key(code, 1);
                }
            }
        }
    }

    fn open_list(&mut self, delete: usize, preset: Option<Vec<usize>>, note: Option<String>, restore: Option<String>) {
        for _ in 0..delete {
            self.out.tap(keys::KEY_BACKSPACE);
        }
        let engine = self.typist.engine();
        self.list.open(engine, self.stats.uses.clone(), preset, note, restore, self.active.id);
    }

    fn list_key(&mut self, k: ListKey) {
        match self.list.key(k) {
            list::Outcome::None => {}
            list::Outcome::Commit(i) => self.queue.push_back(Event::ListChose(i)),
            list::Outcome::Cancel(t) => self.queue.push_back(Event::ListCancelled(t)),
        }
    }

    fn show_choice(&mut self, cands: Vec<usize>, typed: String, note: Option<&'static str>) {
        let caret = self.caret();
        let Some(sel) = self.typist.choice_sel() else { return };
        let engine = self.typist.engine();
        self.list
            .open_compact(engine, self.stats.uses.clone(), cands, sel, typed, note.map(str::to_string), caret);
    }

    fn show_note(&mut self, cands: Vec<usize>, sel: usize, typed: String, note: &'static str) {
        let caret = self.caret();
        let engine = self.typist.engine();
        self.list
            .open_compact(engine, self.stats.uses.clone(), cands, sel, typed, Some(note.to_string()), caret);
    }

    fn note_choice(&mut self, note: &'static str) {
        self.list.set_note(Some(note.to_string()));
    }

    fn move_choice(&mut self, sel: usize) {
        self.list.select(sel);
    }

    fn hide_list(&mut self) {
        self.list.hide();
    }

    fn start_timer(&mut self, t: Timer, ms: u32) {
        self.timers.insert(t, Instant::now() + Duration::from_millis(ms as u64));
    }

    fn stop_timer(&mut self, t: Timer) {
        self.timers.remove(&t);
    }

    fn look_for_written(&mut self) {
        // Nothing on Linux can confirm the text before the caret: a re-tap over a text
        // Backspaces cannot take back safely writes nothing, and the list says so.
        self.queue.push_back(Event::NotFound);
    }
}

/// X11 gives a new keyboard the server's default layout, not the one the session set
/// (`setxkbmap` changes only the keyboards there were then). KDE and GNOME set theirs on
/// every new keyboard; elsewhere Snippets' keyboard would type with the wrong layout. So it
/// gets a copy of the session's keymap now, before any key goes through it.
fn x11_keymap_to_ours() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let mut id = String::new();
    for _ in 0..20 {
        if let Ok(o) = Command::new("xinput").args(["list", "--id-only", uinput::NAME]).output() {
            id = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                break;
            }
            id.clear();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if id.is_empty() {
        log("X11: Snippets' keyboard not found with xinput: it keeps the server's default layout");
        return;
    }
    let Ok(map) = Command::new("xkbcomp").args(["-xkb", &display, "-"]).stderr(Stdio::null()).output() else {
        log("X11: xkbcomp is missing: Snippets' keyboard keeps the server's default layout");
        return;
    };
    let put = Command::new("xkbcomp")
        .args(["-i", &id, "-", &display])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .and_then(|mut c| {
            if let Some(mut i) = c.stdin.take() {
                i.write_all(&map.stdout)?;
            }
            c.wait()
        });
    match put {
        Ok(st) if st.success() && !map.stdout.is_empty() => log("X11: Snippets' keyboard has the session's keymap"),
        _ => log("X11: could not give Snippets' keyboard the session's keymap"),
    }
}

pub fn run_forever(config_path: PathBuf) -> Result<(), String> {
    let _lock = lock().ok_or("Snippets is already running")?;
    let _ = EPOCH.get_or_init(Instant::now);
    unsafe {
        libc::signal(libc::SIGTERM, on_term as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_term as extern "C" fn(libc::c_int) as libc::sighandler_t);
        if std::env::var("SNIPPETS_TEST_HOOKS").as_deref() == Ok("1") {
            libc::signal(libc::SIGUSR1, on_usr1 as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
    }
    let dir = config_path.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let out = uinput::Uinput::new()?;
    // held from the start unless the settings say otherwise (known before any key is read)
    let grab = Arc::new(AtomicBool::new(
        config::load(&config_path).map_or(true, |c| c.settings.grab_keyboard),
    ));
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some() {
        x11_keymap_to_ours();
    }
    let (tx, rx) = channel::<Msg>();
    input::start(out.sys.clone(), out.lights_reader(), tx.clone(), grab.clone());
    let clip = clip::Clip::start();
    log(&format!(
        "clipboard: {}",
        clip.as_ref().map_or("none (snippets are typed key by key)", |c| c.kind)
    ));
    let mut focus = focus::Focus::start();
    // AT-SPI: the program in focus where the desktop says nothing (GNOME on Wayland), the
    // caret on X11
    let x11 = std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some();
    let unknown = matches!(focus, focus::Focus::Unknown);
    let atspi = if unknown || x11 {
        let told = Arc::new(std::sync::Mutex::new(focus::Active::default()));
        match atspi::Atspi::start(unknown.then(|| told.clone())) {
            Ok(a) => {
                if unknown {
                    focus = focus::Focus::Told(told, "AT-SPI");
                }
                log("accessibility (AT-SPI): listening");
                Some(a)
            }
            Err(e) => {
                log(&format!("accessibility (AT-SPI): none ({e})"));
                None
            }
        }
    } else {
        None
    };
    log(&format!("window in front: {}", focus.how()));
    let list = list::List::new(&dir, tx.clone());
    let mut lin = Lin {
        typist: Typist::new(),
        out,
        clip,
        focus,
        active: focus::Active::default(),
        keymap: None,
        layout_setting: "\u{0}".into(),
        down: HashSet::new(),
        caps: false,
        kept: HashSet::new(),
        deferred: Vec::new(),
        deferred_key: None,
        atspi,
        grab: grab.clone(),
        latency: std::env::var_os("SNIPPETS_LATENCY").map(|_| Latency::default()),
        altgr_ctrl: false,
        timers: HashMap::new(),
        queue: VecDeque::new(),
        list,
        tx: tx.clone(),
        config_path: config_path.clone(),
        stats: Stats::load(&dir),
        dir,
        config_error: String::new(),
        loaded: String::new(),
        started: now_iso(),
        files: None,
        tray: None,
        tray_look: None,
        quit: false,
    };
    let seen = files::mtime(&config_path);
    lin.apply(config::load(&config_path));
    let wake = tx.clone();
    lin.files = Some(Files::start(
        config_path,
        seen,
        Duration::from_millis(1500),
        Box::new(move || {
            let _ = wake.send(Msg::Loaded);
        }),
    ));
    lin.tray = tray::Tray::start(tx.clone());
    lin.tray_update();
    watchdog();
    let _ = &lin.tx;
    let mut stats_at = Instant::now();
    log("running");
    while !lin.quit && !TERM.load(Ordering::Relaxed) {
        let wait = lin
            .next_timer()
            .map_or(Duration::from_millis(500), |t| t.saturating_duration_since(Instant::now()))
            .min(Duration::from_millis(500));
        let msg = rx.recv_timeout(wait);
        BUSY.store(ms(), Ordering::Relaxed);
        if HANG.load(Ordering::Relaxed) {
            log("test hook: the main loop hangs now");
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        match msg {
            Ok(Msg::Input(g)) => lin.got(g),
            Ok(Msg::Loaded) => {
                while let Some(read) = lin.files.as_ref().and_then(|f| f.loaded()) {
                    lin.apply(read);
                }
            }
            Ok(Msg::Tray(c)) => lin.tray_cmd(c),
            Ok(Msg::List(b)) => lin.list_back(b),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        lin.due_timers();
        if stats_at.elapsed() >= Duration::from_millis(1500) {
            stats_at = Instant::now();
            lin.save_stats();
            lin.tray_update();
        }
        BUSY.store(0, Ordering::Relaxed);
    }
    log("stopping");
    lin.list.hide();
    if let Some(c) = &lin.clip {
        c.restore_now();
    }
    if let Some(f) = lin.files.take() {
        f.stop();
    }
    lin.save_stats();
    lin.write_state(false);
    Ok(())
}
