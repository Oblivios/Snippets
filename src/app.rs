//! The Windows side of Snippets: it reads the keyboard and the mouse, hands what happened
//! to the typing logic (`core::Typist`), and does what it decides (`Win`): keys sent, a
//! plain box written directly, the clipboard paste with its restore, the selection through
//! UI Automation, the list window. Also the tray icon.
//!
//! One thread does the deciding and the writing. The keyboard hook, the timers, the tray
//! icon and the popup all live on its message loop, so the state needs no lock. The hook
//! only records the key and hands it on (`on_key`). The mouse hook runs on a thread of its
//! own, and the settings file is watched and the other files written on another
//! (`files::Files`), so a slow disk never makes a key wait.

use crate::clip;
use crate::config;
use crate::core::{
    self, Action, Erase, Event, Key, List, ListKey, Out, Platform, Probe, Put, Refused, Tail,
    Timer, Typed, Typist, Write, MODIFIERS,
};
use crate::files::{self, Files, Stats};
use crate::inject::{self, Batch, MAGIC};
use crate::popup::{self, Outcome};
use crate::uia;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const WM_TRAY: u32 = WM_APP + 1;
/// The use counts go to disk this often, when they changed.
const T_POLL: usize = 1;
/// How often the settings file is looked at.
const POLL_MS: u64 = 1500;
const T_PENDING: usize = 2;
const T_LIST: usize = 4;
const T_NOTE: usize = 5;
/// Look, from the message loop, whether what Ctrl+Space wrote can be found to switch it.
const WM_CHECK_OVER: u32 = WM_APP + 3;
/// From the mouse hook's thread: a click (see `clicked`), the wheel over the big list.
const WM_CLICKED: u32 = WM_APP + 4;
const WM_WHEEL: u32 = WM_APP + 5;
/// From the files thread: the settings file was read again (see `files::Files`).
const WM_LOADED: u32 = WM_APP + 6;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// The main window, for the threads that post to it.
static MAIN: AtomicIsize = AtomicIsize::new(0);
/// Clicks the mouse hook has seen and this thread not yet handled, and where the last one
/// was (x in the high half, y in the low one).
static CLICKS: AtomicU32 = AtomicU32::new(0);
static CLICK_AT: AtomicU64 = AtomicU64::new(0);

fn pack(pt: POINT) -> u64 {
    ((pt.x as u32 as u64) << 32) | pt.y as u32 as u64
}

fn unpack(v: u64) -> POINT {
    POINT {
        x: (v >> 32) as u32 as i32,
        y: v as u32 as i32,
    }
}

fn main_hwnd() -> HWND {
    HWND(MAIN.load(Ordering::Relaxed) as _)
}

struct App {
    hwnd: HWND,
    config_path: PathBuf,
    dir: PathBuf,
    typist: Typist,
    config_error: String,
    loaded: String,
    started: String,
    stats: Stats,
    /// The thread that watches the settings file and writes the others (none while
    /// starting and once stopping: then they are written here).
    files: Option<Files>,
    icon_on: HICON,
    icon_off: HICON,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn now_iso() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// The control that has the keyboard focus in this window (0 when Windows will not say).
/// A new text box in the same window means the caret is somewhere else.
unsafe fn focus_of(fg: HWND) -> isize {
    let mut gi = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let tid = GetWindowThreadProcessId(fg, None);
    if tid == 0 || GetGUIThreadInfo(tid, &mut gi).is_err() {
        return 0;
    }
    gi.hwndFocus.0 as isize
}

thread_local! {
    /// The last window asked about, its process, and that program's file name.
    static APP_OF: RefCell<(isize, u32, String)> = const { RefCell::new((0, 0, String::new())) };
}

/// The file name of the program that owns this window ("RustDesk.exe"), empty when
/// Windows will not say. Kept for the last window: it is asked for every key.
fn app_of(window: isize) -> String {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(window as _), Some(&mut pid));
    }
    APP_OF.with(|c| {
        let mut last = c.borrow_mut();
        if last.0 != window || last.1 != pid {
            *last = (window, pid, exe_name(pid));
        }
        last.2.clone()
    })
}

fn exe_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        if ok.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or("").to_string()
    }
}

/// What the typing logic asks of Windows while it decides.
struct WinProbe;

impl Probe for WinProbe {
    fn now(&mut self) -> u64 {
        unsafe { GetTickCount64() }
    }

    fn window(&mut self) -> isize {
        unsafe { GetForegroundWindow().0 as isize }
    }

    fn focus(&mut self, window: isize) -> isize {
        unsafe { focus_of(HWND(window as _)) }
    }

    fn mods(&mut self) -> [bool; 8] {
        MODIFIERS.map(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
    }

    fn char_of(&mut self, key: Key, scan: u32, shift: bool, altgr: bool) -> Typed {
        let mut ks = [0u8; 256];
        if shift {
            ks[0x10] = 0x80;
        }
        if altgr {
            ks[0x11] = 0x80;
            ks[0x12] = 0x80;
            ks[0xA2] = 0x80;
            ks[0xA5] = 0x80;
        }
        let mut out = [0u16; 8];
        let n = unsafe {
            if GetKeyState(0x14) & 1 != 0 {
                ks[0x14] = 1;
            }
            let tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
            // flag 4: leave the keyboard's own state alone, or dead keys would break for the app
            ToUnicodeEx(key.0 as u32, scan, &ks, &mut out, 4, GetKeyboardLayout(tid))
        };
        if n < 0 {
            return Typed::Dead(
                char::decode_utf16(out[..1].iter().copied())
                    .next()
                    .and_then(|r| r.ok()),
            );
        }
        if n == 0 {
            return Typed::Nothing;
        }
        match char::decode_utf16(out[..n as usize].iter().copied())
            .next()
            .and_then(|r| r.ok())
        {
            Some(c) => Typed::Char(c),
            None => Typed::Nothing,
        }
    }

    fn app(&mut self, window: isize) -> String {
        app_of(window)
    }

    fn list(&mut self) -> List {
        if popup::is_compact() {
            List::Compact
        } else if popup::is_open() {
            List::Big
        } else {
            List::Closed
        }
    }
}

fn timer_id(t: Timer) -> usize {
    match t {
        Timer::Pending => T_PENDING,
        Timer::List => T_LIST,
        Timer::Note => T_NOTE,
    }
}

/// Windows key codes are the shared numbering (see `core::Key`).
fn vks(keys: &[Key]) -> Vec<u16> {
    keys.iter().map(|k| k.0).collect()
}

/// One write, as the keys and the paste Windows is sent in one job (see `inject`).
fn batch(w: Write) -> Batch {
    let lift = vks(&w.lift);
    let mut b = Batch::new();
    b.release(&lift);
    match w.erase {
        Erase::Nothing => {}
        Erase::Back(n) => b.backspaces(n),
        Erase::Select(text) => b.over(&text),
    }
    if let Some((old, refused)) = w.replaces {
        b.replacing(&old, refused);
    }
    match w.put {
        Put::Paste {
            text,
            enter_newline,
        } => {
            b.paste(&text, enter_newline);
        }
        Put::Type(text) => {
            b.text(&text, false);
        }
    }
    match w.tail {
        Tail::None => {}
        Tail::Char(c) => {
            b.text(&c.to_string(), false);
        }
        Tail::Key(k) => b.tap(k.0),
    }
    b.mark_end(&lift);
    b
}

/// What the typing logic's actions are on Windows.
struct Win;

impl Platform for Win {
    fn write(&mut self, w: Write) {
        batch(w).send();
    }

    fn press(&mut self, keys: Vec<Key>) {
        let mut b = Batch::new();
        b.press(&vks(&keys));
        b.send();
    }

    fn open_list(
        &mut self,
        delete: usize,
        preset: Option<Vec<usize>>,
        note: Option<String>,
        restore: Option<String>,
    ) {
        let mut b = Batch::new();
        b.backspaces(delete);
        b.send();
        if let Some((engine, uses)) = app(|a| (a.typist.engine(), a.stats.uses.clone())) {
            popup::open(engine, uses, preset, note, restore);
        }
    }

    fn list_key(&mut self, k: ListKey) {
        match k {
            ListKey::Nav(k) => outcome(popup::nav(k.0 as u32)),
            ListKey::Char(c) => popup::push_char(c),
            ListKey::Back { whole } => popup::backspace(whole),
            ListKey::Cancel => outcome(popup::cancel()),
            ListKey::Close => popup::close(),
        }
    }

    fn show_choice(&mut self, cands: Vec<usize>, typed: String, note: Option<&'static str>) {
        // Asking an application where its caret is lets keys through meanwhile: the
        // choice may have moved on, or ended, by the time the answer comes.
        let caret = popup::caret();
        let now = app(|a| {
            let sel = a.typist.choice_sel()?;
            Some((a.typist.engine(), a.stats.uses.clone(), sel))
        })
        .flatten();
        if let Some((engine, uses, sel)) = now {
            popup::open_compact(engine, uses, cands, sel, typed, caret, note.map(str::to_string));
        }
    }

    fn show_note(&mut self, cands: Vec<usize>, sel: usize, typed: String, note: &'static str) {
        let Some((engine, uses)) = app(|a| (a.typist.engine(), a.stats.uses.clone())) else {
            return;
        };
        let caret = popup::caret();
        popup::open_compact(engine, uses, cands, sel, typed, caret, Some(note.to_string()));
    }

    fn note_choice(&mut self, note: &'static str) {
        popup::set_note(Some(note.to_string()));
    }

    fn move_choice(&mut self, sel: usize) {
        popup::select(sel);
    }

    fn hide_list(&mut self) {
        popup::close();
    }

    fn start_timer(&mut self, t: Timer, ms: u32) {
        unsafe {
            SetTimer(main_hwnd(), timer_id(t), ms, None);
        }
    }

    fn stop_timer(&mut self, t: Timer) {
        unsafe {
            let _ = KillTimer(main_hwnd(), timer_id(t));
        }
    }

    fn look_for_written(&mut self) {
        unsafe {
            let _ = PostMessageW(main_hwnd(), WM_CHECK_OVER, WPARAM(0), LPARAM(0));
        }
    }
}

impl App {
    /// The snippet was written: count it.
    fn count(&mut self, snippet: usize) {
        let engine = self.typist.engine();
        if let Some(sn) = engine.cfg.snippets.get(snippet) {
            self.stats.bump(&sn.id, now_iso());
        }
    }

    // ── files ────────────────────────────────────────────────────────────────────────

    /// The settings file, read (at start, or by the files thread): new settings, or why
    /// they are wrong (the last good ones stay in use).
    fn apply(&mut self, read: std::result::Result<config::Config, String>) -> Vec<Action> {
        let mut actions = Vec::new();
        match read {
            Ok(cfg) => {
                actions = self.typist.set_config(cfg).actions;
                self.config_error.clear();
                self.loaded = now_iso();
            }
            Err(e) => self.config_error = e,
        }
        self.write_state(true);
        self.tray(NIM_MODIFY);
        actions
    }

    /// Written by the files thread, or here when there is none.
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

    // ── tray ─────────────────────────────────────────────────────────────────────────

    fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        let engine = self.typist.engine();
        let off = self.typist.paused() || !engine.cfg.settings.enabled;
        let tip = if !self.config_error.is_empty() {
            "Snippets: the settings file has a problem, the last good one is in use".to_string()
        } else if off {
            "Snippets: paused".to_string()
        } else {
            format!(
                "Snippets: {} ready, {} written",
                engine.cfg.snippets.len(),
                self.stats.total
            )
        };
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: if off { self.icon_off } else { self.icon_on },
            ..Default::default()
        };
        for (i, u) in tip.encode_utf16().take(127).enumerate() {
            nid.szTip[i] = u;
        }
        unsafe {
            let _ = Shell_NotifyIconW(action, &nid);
        }
    }
}

// ── running the decisions ────────────────────────────────────────────────────────────

fn app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|c| {
        let mut b = c.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

/// Let the typing logic decide on `ev` (and count what it wrote, in the same go). None
/// when it is busy further down the stack (a key that comes in while an application is
/// asked where its caret is): the key then goes on as usual.
fn decide(ev: Event) -> Option<Out> {
    app(|a| {
        let out = a.typist.handle(ev, &mut WinProbe);
        for s in &out.used {
            a.count(*s);
        }
        out
    })
}

/// Do what it decided. Never while deciding: some of it asks the logic again.
fn perform(actions: Vec<Action>) {
    core::perform(&mut Win, actions);
}

fn feed(ev: Event) {
    if let Some(out) = decide(ev) {
        perform(out.actions);
    }
}

/// Send the queued batches, then the keys held back meanwhile, in the order typed. A held
/// key goes through the same decisions as if it had just been typed, after the paste: so
/// what was typed, the wait on `.cb`, the space after a snippet and Backspace's undo all
/// stay right. One that starts another paste waits behind it like the rest.
fn drain() {
    loop {
        clip::run_queued();
        let Some(k) = clip::next_held() else { return };
        replay(k);
    }
}

fn replay(k: clip::Held) {
    let out = decide(Event::Key {
        key: Key(k.vk as u16),
        scan: k.scan,
        down: k.down,
    })
    .unwrap_or_default();
    if !out.swallow {
        inject::replay(&k);
    }
    perform(out.actions);
}

/// A switch to the next choice could not find what we wrote, when it came to it (see
/// `uia`): nothing was touched. The list shows the note for a moment.
pub fn cannot_switch() {
    feed(Event::SwitchFailed);
}

/// A plain box refused the write (see `direct`): nothing was written, so what we believed
/// is on screen is not. The list shows the note for a moment.
pub fn not_written(r: Option<Refused>) {
    if let Some(r) = r {
        feed(Event::Refused(r));
    }
}

/// What the popup ended with: write the chosen snippet, or put back what was typed.
pub fn outcome(o: Outcome) {
    match o {
        Outcome::None => {}
        Outcome::Commit(snippet) => feed(Event::ListChose(snippet)),
        Outcome::Cancel(text) => feed(Event::ListCancelled(text)),
    }
}

/// A real key, as the hook saw it. Held back behind a paste on its way, or decided now.
/// True: it is ours, the application must not get it.
fn on_key(k: clip::Held) -> bool {
    if clip::stuck() {
        for h in clip::release_held() {
            replay(h);
        }
    }
    if clip::holding() {
        // a paste is on its way: this key goes in after it
        clip::hold(k);
        return true;
    }
    let out = decide(Event::Key {
        key: Key(k.vk as u16),
        scan: k.scan,
        down: k.down,
    })
    .unwrap_or_default();
    perform(out.actions);
    out.swallow
}

unsafe extern "system" fn kb_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    clicked();
    if code >= 0 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let injected = k.flags.0 & 0x10 != 0;
        if injected && k.dwExtraInfo == inject::MAGIC_END {
            feed(Event::JobEnd);
            return LRESULT(1);
        }
        if !(injected && k.dwExtraInfo == MAGIC) {
            let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
            let key = clip::Held {
                vk: k.vkCode,
                scan: k.scanCode,
                flags: k.flags.0,
                down,
            };
            if on_key(key) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// The mouse hook runs on a thread of its own and only notes and posts: every mouse move
/// on the PC waits for it, so it must never wait for this thread (a tray menu, a paste,
/// a slow application asked where its caret is).
unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wp.0 as u32;
        if msg != WM_MOUSEMOVE {
            let m = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let main = HWND(MAIN.load(Ordering::Relaxed) as _);
            match msg {
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                    CLICK_AT.store(pack(m.pt), Ordering::Relaxed);
                    CLICKS.fetch_add(1, Ordering::Release);
                    let _ = PostMessageW(main, WM_CLICKED, WPARAM(0), LPARAM(0));
                }
                WM_MOUSEWHEEL if popup::wheel_here(m.pt) => {
                    let delta = (m.mouseData >> 16) as i16;
                    let _ = PostMessageW(main, WM_WHEEL, WPARAM(delta as u16 as usize), LPARAM(0));
                    return LRESULT(1);
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// The clicks seen since last asked. Handled before any key that came after them (the
/// keyboard hook asks first), else as soon as their message arrives.
fn clicked() {
    if CLICKS.swap(0, Ordering::Acquire) == 0 {
        return;
    }
    let pt = unpack(CLICK_AT.load(Ordering::Relaxed));
    feed(Event::Click {
        on_list: popup::contains(pt),
    });
}

fn mouse_thread() {
    std::thread::spawn(|| unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let hinstance: HINSTANCE = module.into();
        let Ok(_hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinstance, 0) else {
            return;
        };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
    });
}

/// Every key typed anywhere waits for the keyboard hook, so this process must never wait
/// its turn. The scheduled task starts programs below normal priority, with low memory
/// priority (their pages are the first taken away) and Windows may throttle a process
/// with no window in front: on a busy PC that left the hook seconds late. So: above
/// normal priority, normal memory priority, no power throttling, whoever started it.
pub fn keep_responsive() {
    use windows::Win32::System::Threading::*;
    unsafe {
        let me = GetCurrentProcess();
        let _ = SetPriorityClass(me, ABOVE_NORMAL_PRIORITY_CLASS);
        let mem = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_NORMAL,
        };
        let _ = SetProcessInformation(
            me,
            ProcessMemoryPriority,
            &mem as *const _ as *const _,
            std::mem::size_of_val(&mem) as u32,
        );
        let power = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            me,
            ProcessPowerThrottling,
            &power as *const _ as *const _,
            std::mem::size_of_val(&power) as u32,
        );
    }
}

unsafe fn tray_menu(hwnd: HWND) {
    let Some((paused, count, error)) = app(|a| {
        (
            a.typist.paused(),
            a.typist.engine().cfg.snippets.len(),
            !a.config_error.is_empty(),
        )
    }) else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else { return };
    let title = format!(
        "Snippets {VERSION}, {count} ready{}",
        if error {
            " (settings file has a problem)"
        } else {
            ""
        }
    );
    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(title));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        1,
        if paused { w!("Resume") } else { w!("Pause") },
    );
    let _ = AppendMenuW(menu, MF_STRING, 2, w!("Settings..."));
    let _ = AppendMenuW(menu, MF_STRING, 3, w!("Read the settings again"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, 4, w!("Quit"));
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    match cmd.0 {
        1 => {
            let actions = app(|a| {
                let out = a.typist.set_paused(!a.typist.paused());
                a.write_state(true);
                a.tray(NIM_MODIFY);
                out.actions
            });
            if let Some(actions) = actions {
                perform(actions);
            }
        }
        2 => {
            if let Some(path) = app(|a| a.config_path.clone()) {
                crate::settings::open_from_tray(&path);
            }
        }
        3 => {
            // read by the files thread, which hands it back (`WM_LOADED`)
            app(|a| {
                if let Some(f) = &a.files {
                    f.reload();
                }
            });
        }
        4 => {
            // The watchdog task would start us again within a minute: leave a note that
            // this stop was asked for. `--start` (the settings page's Start button) removes it.
            app(|a| {
                let _ = std::fs::write(a.dir.join("stopped"), now_iso());
            });
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    main_msg(hwnd, msg, wp, lp)
}

unsafe fn main_msg(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLICKED => {
            clicked();
            LRESULT(0)
        }
        WM_WHEEL => {
            if popup::is_open() && !popup::is_compact() {
                popup::wheel(wp.0 as u16 as i16);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_POLL => {
            app(|a| a.save_stats());
            LRESULT(0)
        }
        WM_LOADED => {
            let actions = app(|a| {
                let mut actions = Vec::new();
                while let Some(read) = a.files.as_ref().and_then(|f| f.loaded()) {
                    actions.extend(a.apply(read));
                }
                actions
            });
            if let Some(actions) = actions {
                perform(actions);
            }
            LRESULT(0)
        }
        clip::WM_PASTE_JOB => {
            drain();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == clip::T_RESTORE => {
            clip::restore();
            LRESULT(0)
        }
        WM_RENDERFORMAT => {
            clip::render(wp.0 as u32);
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            clip::render_all();
            LRESULT(0)
        }
        WM_DESTROYCLIPBOARD => {
            clip::destroyed();
            LRESULT(0)
        }
        WM_CHECK_OVER => {
            let text = app(|a| a.typist.over_text()).flatten();
            if let Some(text) = text {
                // a plain box is written into directly; anything else through UI Automation
                if !crate::direct::find(&text) && !uia::find_written(&text) {
                    feed(Event::NotFound);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_NOTE => {
            let _ = KillTimer(hwnd, T_NOTE);
            feed(Event::Timer(Timer::Note));
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_LIST => {
            if let Some(out) = decide(Event::Timer(Timer::List)) {
                let _ = KillTimer(hwnd, T_LIST);
                perform(out.actions);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_PENDING => {
            let _ = KillTimer(hwnd, T_PENDING);
            feed(Event::Timer(Timer::Pending));
            LRESULT(0)
        }
        WM_TRAY => {
            let event = (lp.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP || event == WM_CONTEXTMENU {
                tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            clip::restore();
            app(|a| {
                // its writes first, then the last ones here
                if let Some(f) = a.files.take() {
                    f.stop();
                }
                a.save_stats();
                a.write_state(false);
                a.tray(NIM_DELETE);
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            app(|a| a.tray(NIM_ADD)); // Explorer restarted: the icon has to be put back
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn make_icon(paused: bool) -> Result<HICON> {
    let size = 32;
    let gfx = crate::draw::Gfx::new()?;
    let surf = crate::draw::Surface::new(size, size)?;
    gfx.paint_icon(&surf, paused)?;
    let _ = GdiFlush();
    // icons want plain alpha, Direct2D gave us colour already multiplied by it
    let mut px = surf.pixels().to_vec();
    for i in (0..px.len() - px.len() % 4).step_by(4) {
        let p = &mut px[i..i + 4];
        let a = p[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    let color = CreateBitmap(size, size, 1, 32, Some(px.as_ptr() as *const _));
    let mask = CreateBitmap(size, size, 1, 1, None);
    let info = ICONINFO {
        fIcon: TRUE,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = CreateIconIndirect(&info);
    let _ = DeleteObject(color);
    let _ = DeleteObject(mask);
    icon
}


pub fn run_forever(config_path: PathBuf) -> Result<()> {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("SnippetsMain");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: hinstance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Snippets"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )?;
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        let dir = config_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        // UI Automation and the caret lookup talk to other programs through COM
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        popup::init(hinstance, &dir)?;
        MAIN.store(hwnd.0 as isize, Ordering::Relaxed);
        let mut a = App {
            hwnd,
            config_path: config_path.clone(),
            stats: Stats::load(&dir),
            dir,
            typist: Typist::new(),
            config_error: String::new(),
            loaded: String::new(),
            started: now_iso(),
            files: None,
            icon_on: make_icon(false)?,
            icon_off: make_icon(true)?,
        };
        a.typist.sync_mods(&mut WinProbe);
        a.tray(NIM_ADD);
        let seen = files::mtime(&config_path);
        let actions = a.apply(config::load(&config_path));
        APP.with(|c| *c.borrow_mut() = Some(a));
        perform(actions);
        clip::init(hwnd);
        // From now on the settings file is looked at, and the files written, elsewhere.
        let main = hwnd.0 as isize;
        let watcher = Files::start(
            config_path,
            seen,
            std::time::Duration::from_millis(POLL_MS),
            Box::new(move || {
                let _ = PostMessageW(HWND(main as _), WM_LOADED, WPARAM(0), LPARAM(0));
            }),
        );
        app(|a| a.files = Some(watcher));
        // No working-set trim here: every key goes through this process, and a key that
        // has to page its memory back in first is felt as a lag in whatever is typed.
        keep_responsive();

        let _kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), hinstance, 0)?;
        mouse_thread();
        SetTimer(hwnd, T_POLL, 1500, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_point_survives_the_trip() {
        for pt in [POINT { x: 0, y: 0 }, POINT { x: -1920, y: 1080 }, POINT { x: 3839, y: -5 }] {
            let back = unpack(pack(pt));
            assert_eq!((back.x, back.y), (pt.x, pt.y));
        }
    }

    #[test]
    fn a_write_becomes_the_same_batch() {
        let w = Write {
            lift: vec![Key::LEFT_CTRL],
            erase: Erase::Back(3),
            replaces: Some((
                "see".into(),
                Refused {
                    cands: vec![1],
                    idx: 0,
                    typed: "see".into(),
                    note: core::NOT_WRITTEN,
                },
            )),
            put: Put::Paste {
                text: "see you at noon !".into(),
                enter_newline: false,
            },
            tail: Tail::Key(Key::SPACE),
        };
        let b = batch(w);
        assert_eq!(b.summary(), (3, Some("see you at noon !".into())));
        // given up half way: only the marker goes, never the Space that follows the text
        assert_eq!(b.given_up(), 2);
        let w = Write {
            lift: vec![],
            erase: Erase::Select("two\nlines".into()),
            replaces: None,
            put: Put::Type("x".into()),
            tail: Tail::None,
        };
        let b = batch(w);
        assert_eq!(b.summary(), (0, None));
        assert_eq!(b.given_up(), 0);
        assert_eq!(b.selects().as_deref(), Some("two\nlines"));
    }
}
