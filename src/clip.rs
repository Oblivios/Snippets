//! Writing a snippet the way a paste does: the text goes on the clipboard, one Ctrl+V puts
//! it in whole, and what the clipboard held before comes back once the paste has been read.
//!
//! The text is offered with delayed rendering: the clipboard only says "text is here", and
//! Windows asks us for it (`WM_RENDERFORMAT`) at the moment an application reads it. That
//! moment is the proof the paste has landed. A slow application (a busy chat window) can
//! take seconds to handle Ctrl+V: it still gets the snippet, never the old clipboard.
//!
//! The clipboard work never runs inside the keyboard hook (Windows drops a hook that is
//! slow to answer): a batch that pastes is queued and sent from the message loop. Keys
//! typed meanwhile are held back and go in after it (see `Held`).

use crate::inject::Batch;
use std::cell::RefCell;
use std::collections::VecDeque;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcessId, Sleep};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_PASTE_JOB: u32 = WM_APP + 2;
pub const T_RESTORE: usize = 3;
/// The application in front has read the paste: the old content goes back this much later
/// (it may read the clipboard more than once for one paste).
const AFTER_READ_MS: u32 = 400;
/// Nobody read it (the key went nowhere, or another program read it first and Windows
/// kept that copy): the old content goes back anyway after this long.
const UNREAD_MS: u32 = 10_000;
/// Before the Ctrl+V (see `settle`): never sooner than this after the offer (the clipboard
/// service looks at every change about 0.2 s after it), then this long with no program
/// holding the clipboard open, and never longer than the last.
const SETTLE_MIN_MS: u64 = 260;
const QUIET_MS: u64 = 60;
const SETTLE_MAX_MS: u64 = 450;

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}
/// Keys are never held longer than this without a batch going out, whatever goes wrong
/// with a paste.
const HOLD_MAX_MS: u64 = 1000;
const CF_UNICODETEXT: u32 = 13;
/// Past this much, the rest of a huge clipboard is not kept (it would stall the paste).
const SAVE_CAP: usize = 64 << 20;

/// A real key that came while a paste was on its way. It is held back and goes in after
/// the paste, in the order typed, as if typed then (see `app::drain`).
#[derive(Clone, Copy, Debug)]
pub struct Held {
    pub vk: u32,
    pub scan: u32,
    /// The hook's flags (bit 0: an extended key).
    pub flags: u32,
    pub down: bool,
}

struct State {
    hwnd: HWND,
    queue: VecDeque<Batch>,
    /// What the clipboard held before our first paste, waiting to be put back.
    saved: Option<Vec<(u32, Vec<u8>)>>,
    /// The clipboard's sequence number right after our last paste: if it moved since,
    /// someone copied something new and the old content must not come back over it.
    ours: u32,
    /// The text on offer, in UTF-16 with its final 0, until Windows asks for it.
    offer: Option<Vec<u16>>,
    /// When the offer was made, and whether a program that is not the paste's target has
    /// ever asked for it (a clipboard watcher): from then on, pastes wait (see `settle`).
    offered_at: u64,
    watcher_seen: bool,
    /// When the Ctrl+V for the offer went out (see `render`: a windowless reader after it).
    pasted_at: u64,
    /// A batch is being sent: later ones queue behind it, even from inside the wait.
    sending: bool,
    /// Since when real keys are held back (0: they are not), and the keys.
    holding_since: u64,
    held: VecDeque<Held>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State {
        hwnd: HWND::default(),
        queue: VecDeque::new(),
        saved: None,
        ours: 0,
        offer: None,
        offered_at: 0,
        watcher_seen: false,
        pasted_at: 0,
        sending: false,
        holding_since: 0,
        held: VecDeque::new(),
    });
}

/// Wait `ms`, answering what is sent to us meanwhile (the hook among it).
pub fn wait_answering(ms: u64) {
    let start = std::time::Instant::now();
    unsafe {
        loop {
            let left = ms.saturating_sub(start.elapsed().as_millis() as u64);
            if left == 0 {
                break;
            }
            MsgWaitForMultipleObjects(None, false, left as u32, QS_SENDMESSAGE);
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
        }
    }
}

pub fn init(hwnd: HWND) {
    ST.with(|s| s.borrow_mut().hwnd = hwnd);
}

/// Queue a batch for the message loop. Later batches queue behind it so the order holds,
/// and from now on the keys typed are held back until it has been sent.
pub fn defer(b: Batch) {
    let hwnd = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.queue.push_back(b);
        if s.holding_since == 0 {
            s.holding_since = unsafe { GetTickCount64() }.max(1);
        }
        s.hwnd
    });
    unsafe {
        let _ = PostMessageW(hwnd, WM_PASTE_JOB, WPARAM(0), LPARAM(0));
    }
}

pub fn busy() -> bool {
    ST.with(|s| {
        let s = s.borrow();
        s.sending || !s.queue.is_empty()
    })
}

/// Are real keys being held back?
pub fn holding() -> bool {
    ST.with(|s| s.borrow().holding_since != 0)
}

/// Held `HOLD_MAX_MS` with no batch going out: something went wrong with the paste. The
/// keys must not be lost: the hook lets them go.
pub fn stuck() -> bool {
    ST.with(|s| {
        let s = s.borrow();
        s.holding_since != 0 && unsafe { GetTickCount64() } - s.holding_since > HOLD_MAX_MS
    })
}

pub fn hold(k: Held) {
    ST.with(|s| s.borrow_mut().held.push_back(k));
}

/// The next key held back, once nothing is queued any more. None: all are in, the keys
/// are no longer held.
pub fn next_held() -> Option<Held> {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.sending || !s.queue.is_empty() {
            return None;
        }
        let k = s.held.pop_front();
        if k.is_none() {
            s.holding_since = 0;
        }
        k
    })
}

/// Let go of every held key at once, and stop holding (see `stuck`).
pub fn release_held() -> Vec<Held> {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.holding_since = 0;
        s.held.drain(..).collect()
    })
}

/// The message loop's side of `defer`.
pub fn run_queued() {
    if ST.with(|s| s.borrow().sending) {
        return; // already sending, further down the stack: it takes the queue in turn
    }
    while let Some(b) = ST.with(|s| s.borrow_mut().queue.pop_front()) {
        ST.with(|s| s.borrow_mut().sending = true);
        b.send_now();
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.sending = false;
            if s.holding_since != 0 {
                s.holding_since = unsafe { GetTickCount64() }.max(1); // it moves: not stuck
            }
        });
    }
}

/// The Ctrl+V for the current offer is being sent.
pub fn pasted() {
    ST.with(|s| s.borrow_mut().pasted_at = unsafe { GetTickCount64() });
}

/// After every clipboard change, programs open the clipboard to look at it: on a typical PC
/// Explorer (several times), the graphics card's software, iCUE (which reads every change
/// and, refused, tries again 3 or 4 times) and, about 0.2 s after, the clipboard service.
/// While one holds it open, an application's Ctrl+V finds it busy, and a plain box then
/// pastes nothing. So, once such a reader has been seen, the Ctrl+V waits: at least
/// `SETTLE_MIN_MS` after the offer, then until no window has held the clipboard for
/// `QUIET_MS`, `SETTLE_MAX_MS` at most. The clipboard is looked at about every millisecond
/// (the system timer is made that fine for the wait only, or a short open could slip
/// between two looks), and requests are answered meanwhile (that is what lets the
/// readers finish). Where no such reader runs, no wait.
pub fn settle() {
    let (seen, since) = ST.with(|s| {
        let s = s.borrow();
        (s.watcher_seen, s.offered_at)
    });
    if !seen {
        return;
    }
    unsafe {
        timeBeginPeriod(1);
        // the tick count moves in 15 ms steps: a finer clock for the wait itself
        let start = std::time::Instant::now();
        let before = GetTickCount64().saturating_sub(since);
        let mut free_since = start;
        loop {
            let now = std::time::Instant::now();
            if !GetOpenClipboardWindow().unwrap_or_default().is_invalid() {
                free_since = now;
            }
            let waited = before + (now - start).as_millis() as u64;
            let quiet = (now - free_since).as_millis() as u64;
            if (waited >= SETTLE_MIN_MS && quiet >= QUIET_MS) || waited >= SETTLE_MAX_MS {
                break;
            }
            MsgWaitForMultipleObjects(None, false, 1, QS_SENDMESSAGE);
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
        }
        timeEndPeriod(1);
    }
}

unsafe fn open(hwnd: HWND) -> bool {
    for _ in 0..8 {
        if OpenClipboard(hwnd).is_ok() {
            return true;
        }
        Sleep(10); // another program has it open for a moment
    }
    false
}

/// Formats whose handle is not plain memory (bitmaps, palettes, metafiles, owner and
/// private formats): they cannot be copied byte for byte. Windows rebuilds the common
/// ones (a bitmap from its DIB) when the rest comes back.
fn copyable(f: u32) -> bool {
    !matches!(f, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x200..=0x3FF)
}

unsafe fn save() -> Vec<(u32, Vec<u8>)> {
    let mut out = Vec::new();
    let mut total = 0usize;
    let mut f = EnumClipboardFormats(0);
    while f != 0 {
        if copyable(f) {
            if let Ok(h) = GetClipboardData(f) {
                let g = HGLOBAL(h.0);
                let n = GlobalSize(g);
                let p = GlobalLock(g);
                if n > 0 && !p.is_null() && total + n <= SAVE_CAP {
                    out.push((f, std::slice::from_raw_parts(p as *const u8, n).to_vec()));
                    total += n;
                }
                if !p.is_null() {
                    let _ = GlobalUnlock(g);
                }
            }
        }
        f = EnumClipboardFormats(f);
    }
    out
}

unsafe fn set(f: u32, bytes: &[u8]) {
    let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else {
        return;
    };
    let p = GlobalLock(g);
    if p.is_null() {
        let _ = GlobalFree(g);
        return;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p as *mut u8, bytes.len());
    let _ = GlobalUnlock(g);
    if SetClipboardData(f, HANDLE(g.0)).is_err() {
        let _ = GlobalFree(g);
    }
}

/// The clipboard's form of a text: Windows line breaks and a final 0.
fn wide(text: &str) -> Vec<u16> {
    let mut w: Vec<u16> = text.replace('\r', "").replace('\n', "\r\n").encode_utf16().collect();
    w.push(0);
    w
}

/// Put `text` on the clipboard, keeping what was there. False when the clipboard could
/// not be had: the caller types the text instead.
///
/// No borrow of the state is held across `EmptyClipboard`: when we already own the
/// clipboard, Windows calls `destroyed` from inside it.
pub fn put(text: &str) -> bool {
    let hwnd = ST.with(|s| s.borrow().hwnd);
    unsafe {
        if !open(hwnd) {
            return false;
        }
        // A paste still waiting for its restore: the clipboard holds our text, not
        // theirs, unless they copied something since.
        let keep = ST.with(|s| {
            let s = s.borrow();
            s.saved.is_some() && GetClipboardSequenceNumber() == s.ours
        });
        let saved = if keep { None } else { Some(save()) };
        let _ = EmptyClipboard();
        ST.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(saved) = saved {
                s.saved = Some(saved);
            }
            s.offer = Some(wide(text));
            s.offered_at = GetTickCount64();
        });
        // Only the promise of text: Windows asks for it when an application reads it.
        let _ = SetClipboardData(CF_UNICODETEXT, HANDLE::default());
        // Keep it out of Win+V history and the cloud clipboard: it is not a copy.
        let zero = 0u32.to_le_bytes();
        set(RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")), &zero);
        set(RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")), &zero);
        set(RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")), &zero);
        let _ = CloseClipboard();
        ST.with(|s| s.borrow_mut().ours = GetClipboardSequenceNumber());
        SetTimer(hwnd, T_RESTORE, UNREAD_MS, None);
    }
    true
}

/// Is the reader the paste's target? The application in front when it belongs to the
/// same process, sits inside its window (a store app's frame), or is a process it started
/// (a WebView2 app reads the clipboard from its browser process).
fn is_target(reader_pid: u32, front_pid: u32, reader_in_front: bool, reader_parent: u32) -> bool {
    reader_pid != 0 && (reader_pid == front_pid || reader_in_front || reader_parent == front_pid)
}

/// The process that started this one (0 when it cannot be told).
unsafe fn parent_of(pid: u32) -> u32 {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
        return 0;
    };
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut parent = 0;
    let mut ok = Process32FirstW(snap, &mut e).is_ok();
    while ok {
        if e.th32ProcessID == pid {
            parent = e.th32ParentProcessID;
            break;
        }
        ok = Process32NextW(snap, &mut e).is_ok();
    }
    let _ = CloseHandle(snap);
    parent
}

/// `WM_RENDERFORMAT`: an application is reading the clipboard right now and holds it
/// open, so the text is handed over without opening it. Only the paste's target gets it:
/// a program that reads every change (a clipboard watcher, a keyboard's lighting app)
/// gets nothing, so the text stays on offer for the application in front, and out of
/// that program's history. Once the target has read it, the old content comes back
/// shortly after.
pub unsafe fn render(format: u32) {
    if format != CF_UNICODETEXT {
        return;
    }
    let reader = GetOpenClipboardWindow().unwrap_or_default();
    let front = GetForegroundWindow();
    let (mut rp, mut fp) = (0u32, 0u32);
    if !reader.is_invalid() {
        GetWindowThreadProcessId(reader, Some(&mut rp));
    }
    GetWindowThreadProcessId(front, Some(&mut fp));
    let in_front = !reader.is_invalid() && GetAncestor(reader, GA_ROOT) == front;
    let target = is_target(rp, fp, in_front, if rp == 0 { 0 } else { parent_of(rp) });
    if target {
        hand_over();
        let hwnd = ST.with(|s| s.borrow().hwnd);
        SetTimer(hwnd, T_RESTORE, AFTER_READ_MS, None);
    } else if reader.is_invalid() {
        // Opened without a window: Chrome and the apps built on it (Electron) read that
        // way, so its process cannot be named. It gets the text. Once our Ctrl+V has gone
        // out it is taken as the paste; before, it proves nothing and the old content
        // waits for the 10 s mark.
        // The risk: every clipboard watcher seen so far (iCUE, Explorer, the graphics
        // card's software, the clipboard service) reads with a window. A watcher that
        // reads without one, after our Ctrl+V, while the application in front is slow to
        // read, would bring the old content back before that application reads it: the
        // old bug, in that one combination only.
        hand_over();
        let (hwnd, after) = ST.with(|s| {
            let s = s.borrow();
            (s.hwnd, s.pasted_at >= s.offered_at && s.offered_at != 0)
        });
        if after {
            SetTimer(hwnd, T_RESTORE, AFTER_READ_MS, None);
        }
    } else if rp != GetCurrentProcessId() {
        ST.with(|s| s.borrow_mut().watcher_seen = true);
    }
}

/// Put the text on offer on the clipboard, which the reader holds open.
unsafe fn hand_over() {
    let Some(w) = ST.with(|s| s.borrow().offer.clone()) else {
        return;
    };
    set(
        CF_UNICODETEXT,
        std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2),
    );
    // handing the text over may count as a change: it is still ours
    ST.with(|s| s.borrow_mut().ours = GetClipboardSequenceNumber());
}

/// `WM_RENDERALLFORMATS`: we are closing while the text is still only promised. Hand it
/// over for good, or the paste would come out empty.
pub unsafe fn render_all() {
    let hwnd = ST.with(|s| s.borrow().hwnd);
    if !open(hwnd) {
        return;
    }
    if GetClipboardOwner().unwrap_or_default() == hwnd {
        hand_over();
    }
    let _ = CloseClipboard();
}

/// `WM_DESTROYCLIPBOARD`: the clipboard is being emptied. By us (a new paste, a restore),
/// nothing to do. By someone else, it is a new copy: our text and the old content are
/// both out of date, and that copy stays.
pub fn destroyed() {
    ST.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return };
        // whoever empties it has it open
        if unsafe { GetOpenClipboardWindow().unwrap_or_default() } == s.hwnd {
            return;
        }
        s.offer = None;
        s.saved = None;
        unsafe {
            let _ = KillTimer(s.hwnd, T_RESTORE);
        }
    });
}

/// Give the clipboard back what it held before the paste.
pub fn restore() {
    let (hwnd, saved, ours) = ST.with(|s| {
        let mut s = s.borrow_mut();
        (s.hwnd, s.saved.take(), s.ours)
    });
    unsafe {
        let _ = KillTimer(hwnd, T_RESTORE);
        let Some(saved) = saved else { return };
        if GetClipboardSequenceNumber() != ours {
            return; // something new was copied meanwhile: that one stays
        }
        if !open(hwnd) {
            // another program holds it: keep the old content and try again in a moment
            ST.with(|s| s.borrow_mut().saved = Some(saved));
            SetTimer(hwnd, T_RESTORE, AFTER_READ_MS, None);
            return;
        }
        let _ = EmptyClipboard();
        ST.with(|s| s.borrow_mut().offer = None);
        for (f, bytes) in &saved {
            set(*f, bytes);
        }
        let _ = CloseClipboard();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_become_windows_ones() {
        let w = wide("a\nb\r\nc");
        assert_eq!(String::from_utf16_lossy(&w), "a\r\nb\r\nc\0");
    }

    #[test]
    fn held_keys_come_back_in_order_once_the_paste_is_sent() {
        let k = |vk| Held {
            vk,
            scan: 0,
            flags: 0,
            down: true,
        };
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.queue.push_back(Batch::new());
            s.holding_since = 1;
        });
        hold(k(0x41));
        hold(k(0x42));
        assert!(holding());
        assert!(next_held().is_none()); // the paste is still queued
        ST.with(|s| s.borrow_mut().queue.clear());
        assert_eq!(next_held().map(|h| h.vk), Some(0x41));
        assert_eq!(next_held().map(|h| h.vk), Some(0x42));
        assert!(holding()); // until the last one is in
        assert!(next_held().is_none());
        assert!(!holding());
    }

    #[test]
    fn only_the_window_in_front_counts_as_the_paste() {
        assert!(is_target(40, 40, false, 4)); // the app in front read it
        assert!(is_target(41, 40, true, 4)); // a store app inside its frame
        assert!(is_target(41, 40, false, 40)); // a WebView2 app's browser process
        assert!(!is_target(41, 40, false, 7)); // a clipboard watcher elsewhere
        assert!(!is_target(0, 0, false, 0)); // nobody we can name
    }
}

/// This one uses a real clipboard, in a window station of its own: the user's clipboard is
/// never touched. It changes the whole process, so it only runs when asked, alone:
/// `cargo test -- --ignored --test-threads=1`.
#[cfg(test)]
mod station_tests {
    use super::*;

    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, sa: *const u8) -> isize;
        fn SetProcessWindowStation(station: isize) -> i32;
        fn CreateDesktopW(
            name: *const u16,
            device: *const u16,
            mode: *const u8,
            flags: u32,
            access: u32,
            sa: *const u8,
        ) -> isize;
        fn SetThreadDesktop(desktop: isize) -> i32;
    }

    const ALL: u32 = 0x1000_0000; // GENERIC_ALL

    unsafe fn window() -> HWND {
        let style = (WINDOW_EX_STYLE(0), WS_POPUP);
        CreateWindowExW(style.0, w!("STATIC"), w!(""), style.1, 0, 0, 0, 0, None, None, None, None)
            .unwrap()
    }

    unsafe fn text_now(hwnd: HWND) -> Option<String> {
        assert!(open(hwnd));
        let t = GetClipboardData(CF_UNICODETEXT).ok().map(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            let n = (0..).take_while(|i| *p.add(*i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            s
        });
        let _ = CloseClipboard();
        t
    }

    #[test]
    #[ignore = "changes the window station of the whole test process: run it alone"]
    fn a_busy_clipboard_does_not_lose_the_old_content() {
        unsafe {
            let station = CreateWindowStationW(std::ptr::null(), 0, ALL, std::ptr::null());
            assert!(station != 0 && SetProcessWindowStation(station) != 0);
            let name: Vec<u16> = "t\0".encode_utf16().collect();
            let none = std::ptr::null();
            let desk = CreateDesktopW(name.as_ptr(), none, std::ptr::null(), 0, ALL, std::ptr::null());
            assert!(desk != 0 && SetThreadDesktop(desk) != 0);
            let hwnd = window();
            init(hwnd);
            assert!(open(hwnd));
            let _ = EmptyClipboard();
            let mine: Vec<u8> = "my own copy\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
            set(CF_UNICODETEXT, &mine);
            let _ = CloseClipboard();
            assert_eq!(text_now(hwnd).as_deref(), Some("my own copy"));

            assert!(put("a snippet"));
            // another program holds the clipboard open when the old content is due back
            let (tx, rx) = std::sync::mpsc::channel();
            let other = std::thread::spawn(move || {
                SetThreadDesktop(desk);
                let h = window();
                assert!(OpenClipboard(h).is_ok());
                tx.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(400));
                let _ = CloseClipboard();
            });
            rx.recv().unwrap();
            restore();
            other.join().unwrap();
            restore(); // what the timer does a moment later
            assert_eq!(text_now(hwnd).as_deref(), Some("my own copy"));
        }
    }
}
