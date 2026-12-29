//! The list window. It never takes the keyboard focus: the keys come from the hook and
//! the text is written into the window you were typing in, which stays active throughout.

use crate::draw::{self, Gfx, Layout, Surface, View, MARGIN, MAX_ROWS};
use crate::engine::{Engine, Hit};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

pub enum Outcome {
    None,
    /// Write this snippet (index in the config).
    Commit(usize),
    /// Closed without choosing; put this text back if there is any.
    Cancel(Option<String>),
}

pub use crate::files::Uses;

struct Popup {
    hwnd: HWND,
    gfx: Gfx,
    surf: Option<Surface>,
    open: bool,
    /// The small list of the completion shortcut: rows only, near the caret, no search
    /// and no mouse. The app drives it (see `core::Typist`).
    compact: bool,
    /// What was typed before the shortcut: lit in each row, as search hits are.
    mark: String,
    /// The small list's panel height, in logical pixels.
    compact_h: f32,
    scale: f32,
    pos: POINT,
    engine: Option<Rc<Engine>>,
    uses: Uses,
    query: String,
    preset: Option<Vec<usize>>,
    note: Option<String>,
    restore: Option<String>,
    /// The window that was in front when the list opened: the one we write into.
    target: isize,
    hits: Vec<Hit>,
    sel: usize,
    top: usize,
    caret_on: bool,
    layout: Layout,
    /// Width of the list side. Dragged with the mouse, kept in `ui.json` for next time.
    split: f32,
    split_hot: bool,
    /// While dragging: how far the pointer is from the line it grabbed.
    drag: Option<f32>,
    ui_file: PathBuf,
}

thread_local! {
    static POPUP: RefCell<Option<Popup>> = const { RefCell::new(None) };
}

const BLINK: usize = 7;
/// How close to the line, in logical pixels, the pointer has to be to grab it.
const GRAB: f32 = 6.0;

fn load_split(file: &PathBuf) -> f32 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["split"].as_f64())
        .map(|w| (w as f32).clamp(draw::SPLIT_MIN, draw::SPLIT_MAX))
        .unwrap_or(draw::SPLIT_DEFAULT)
}

pub unsafe fn init(hinstance: HINSTANCE, dir: &std::path::Path) -> Result<()> {
    let class = w!("SnippetsPopup");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: hinstance,
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        ..Default::default()
    };
    RegisterClassW(&wc);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        class,
        w!("Snippets"),
        WS_POPUP,
        0,
        0,
        10,
        10,
        None,
        None,
        hinstance,
        None,
    )?;
    let ui_file = dir.join("ui.json");
    let p = Popup {
        hwnd,
        gfx: Gfx::new()?,
        surf: None,
        open: false,
        compact: false,
        mark: String::new(),
        compact_h: 0.0,
        scale: 1.0,
        pos: POINT::default(),
        engine: None,
        uses: HashMap::new(),
        query: String::new(),
        preset: None,
        note: None,
        restore: None,
        target: 0,
        hits: Vec::new(),
        sel: 0,
        top: 0,
        caret_on: true,
        layout: Layout::default(),
        split: load_split(&ui_file),
        split_hot: false,
        drag: None,
        ui_file,
    };
    POPUP.with(|c| *c.borrow_mut() = Some(p));
    Ok(())
}

/// The panel's place on screen (left, top, right, bottom, as f32 bits), whether the big
/// list is open (the wheel scrolls it), and whether its divider is being dragged: written
/// here, read by the mouse hook, which runs on a thread of its own.
static AREA: [AtomicU32; 4] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
static WHEELS: AtomicBool = AtomicBool::new(false);
static DRAGGING: AtomicBool = AtomicBool::new(false);

fn inside(area: [f32; 4], pt: POINT) -> bool {
    let (x, y) = (pt.x as f32, pt.y as f32);
    x >= area[0] && x < area[2] && y >= area[1] && y < area[3]
}

/// Does the wheel turned at `pt` scroll the big list? Any thread may ask.
pub fn wheel_here(pt: POINT) -> bool {
    if !WHEELS.load(Ordering::Acquire) {
        return false;
    }
    let area = [0, 1, 2, 3].map(|i| f32::from_bits(AREA[i].load(Ordering::Relaxed)));
    DRAGGING.load(Ordering::Relaxed) || inside(area, pt)
}

pub fn is_open() -> bool {
    POPUP.with(|c| {
        c.try_borrow()
            .map(|p| p.as_ref().map_or(false, |p| p.open))
            .unwrap_or(false)
    })
}

/// Is this screen point on the panel (not its shadow)? Always yes while the divider is
/// being dragged: the pointer may leave the panel, the list must not close for it.
pub fn contains(pt: POINT) -> bool {
    POPUP.with(|c| {
        let Ok(p) = c.try_borrow() else { return false };
        let Some(p) = p.as_ref() else { return false };
        let [x, y, w, h] = p.layout.panel;
        let (fx, fy) = (
            (pt.x - p.pos.x) as f32 / p.scale,
            (pt.y - p.pos.y) as f32 / p.scale,
        );
        p.open && (p.drag.is_some() || (fx >= x && fx < x + w && fy >= y && fy < y + h))
    })
}

pub fn is_compact() -> bool {
    POPUP.with(|c| {
        c.try_borrow()
            .map(|p| p.as_ref().map_or(false, |p| p.open && p.compact))
            .unwrap_or(false)
    })
}

fn with<R>(f: impl FnOnce(&mut Popup) -> R) -> Option<R> {
    POPUP.with(|c| {
        let mut b = c.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

impl Popup {
    fn search(&mut self) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.hits = match (&self.preset, self.query.is_empty()) {
            (Some(list), true) => list
                .iter()
                .map(|&i| Hit {
                    snippet: i,
                    score: 0,
                    ranges: Vec::new(),
                })
                .collect(),
            _ => engine.search(&self.query),
        };
        self.sel = 0;
        self.top = 0;
    }

    fn keep_visible(&mut self) {
        let rows = if self.compact && self.compact_h > 0.0 {
            draw::compact_rows(self.compact_h)
        } else {
            MAX_ROWS
        };
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + rows {
            self.top = self.sel + 1 - rows;
        }
    }

    /// Where the panel is, for the mouse hook's thread (see `wheel_here`).
    fn publish(&self) {
        let [x, y, w, h] = self.layout.panel;
        let (px, py, s) = (self.pos.x as f32, self.pos.y as f32, self.scale);
        let area = [px + x * s, py + y * s, px + (x + w) * s, py + (y + h) * s];
        for (a, v) in AREA.iter().zip(area) {
            a.store(v.to_bits(), Ordering::Relaxed);
        }
        DRAGGING.store(self.drag.is_some(), Ordering::Relaxed);
        WHEELS.store(self.open && !self.compact, Ordering::Release);
    }

    unsafe fn present(&mut self) {
        let (Some(engine), Some(surf)) = (self.engine.clone(), self.surf.as_ref()) else {
            return;
        };
        let note = if self.query.is_empty() {
            self.note.as_deref()
        } else {
            None
        };
        let view = View {
            query: &self.query,
            caret_on: self.caret_on,
            hits: &self.hits,
            sel: self.sel,
            top: self.top,
            engine: &engine,
            uses: &self.uses,
            note,
            split: self.split,
            split_hot: self.split_hot || self.drag.is_some(),
            compact: self.compact,
            mark: &self.mark,
            panel_h: self.compact_h,
        };
        let Ok(layout) = self.gfx.paint(surf, self.scale, &view, false) else {
            return;
        };
        self.layout = layout;
        let size = SIZE {
            cx: surf.w,
            cy: surf.h,
        };
        let zero = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
        let _ = UpdateLayeredWindow(
            self.hwnd,
            None,
            Some(&self.pos),
            Some(&size),
            surf.dc,
            Some(&zero),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        self.publish();
    }

    unsafe fn show(&mut self) {
        self.open = true;
        self.present();
        let _ = SetWindowPos(
            self.hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        SetTimer(self.hwnd, BLINK, 530, None);
    }

    unsafe fn hide(&mut self) {
        self.open = false;
        if self.drag.take().is_some() {
            let _ = ReleaseCapture();
            self.save_split(); // closed in the middle of a drag: the width still counts
        }
        self.split_hot = false;
        let _ = KillTimer(self.hwnd, BLINK);
        let _ = ShowWindow(self.hwnd, SW_HIDE);
        self.surf = None;
        self.publish();
    }

    /// The width is not a setting the page edits: it is where you left the line, so Snippets
    /// keeps it itself, beside the settings.
    fn save_split(&self) {
        let v = serde_json::json!({"split": self.split.round() as i32});
        let tmp = self.ui_file.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.ui_file);
        }
    }

    /// The middle of the screen you are typing on, a fifth of the way down.
    unsafe fn place(&mut self) {
        let fg = GetForegroundWindow();
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        self.scale = dx as f32 / 96.0;
        let w = ((draw::PANEL_W + 2.0 * MARGIN) * self.scale).ceil() as i32;
        let h = ((draw::PANEL_H + 2.0 * MARGIN) * self.scale).ceil() as i32;
        let work = mi.rcWork;
        let m = (MARGIN * self.scale) as i32;
        let x = work.left + (work.right - work.left - w) / 2;
        let y = work.top + ((work.bottom - work.top) as f32 * 0.2) as i32 - m;
        // keep the panel itself on the screen (the shadow may hang over the edge)
        let x = x.clamp(
            work.left - m + 8,
            (work.right - w + m - 8).max(work.left - m + 8),
        );
        let y = y.clamp(
            work.top - m + 8,
            (work.bottom - h + m - 8).max(work.top - m + 8),
        );
        self.pos = POINT { x, y };
        self.surf = Surface::new(w, h).ok();
    }

    /// The small list: just under the caret, or above it when there is no room below,
    /// always inside the work area of the caret's screen. With no caret known, the middle
    /// of the screen the window in front is on.
    unsafe fn place_compact(&mut self, caret: Option<(POINT, POINT)>) {
        let mon = match caret {
            Some((_, b)) => MonitorFromPoint(b, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST),
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        self.scale = dx as f32 / 96.0;
        let work_h = (mi.rcWork.bottom - mi.rcWork.top) as f32 / self.scale;
        let Some(engine) = self.engine.clone() else {
            return;
        };
        // at most 60% of the screen's height, so the list never hides the whole window
        let panel_h = self
            .gfx
            .compact_height(&engine, &self.hits, self.split, work_h * 0.6);
        self.compact_h = panel_h;
        let w = ((draw::PANEL_W + 2.0 * MARGIN) * self.scale).ceil() as i32;
        let h = ((panel_h + 2.0 * MARGIN) * self.scale).ceil() as i32;
        let work = mi.rcWork;
        let m = (MARGIN * self.scale) as i32;
        let gap = (6.0 * self.scale) as i32;
        let ph = (panel_h * self.scale).ceil() as i32;
        let (x, y) = match caret {
            Some((top, bottom)) => {
                let x = bottom.x - m - (12.0 * self.scale) as i32;
                let y = if bottom.y + gap + ph <= work.bottom {
                    bottom.y + gap - m
                } else {
                    top.y - gap - ph - m
                };
                (x, y)
            }
            None => (
                work.left + (work.right - work.left - w) / 2,
                work.top + (work.bottom - work.top - h) / 2,
            ),
        };
        // the panel itself stays on that screen (its shadow may hang over the edge)
        let x = x.clamp(work.left - m, (work.right - w + m).max(work.left - m));
        let y = y.clamp(work.top - m, (work.bottom - h + m).max(work.top - m));
        self.pos = POINT { x, y };
        self.surf = Surface::new(w, h).ok();
    }

    /// The pointer, in logical pixels inside the window.
    fn point(&self, lp: LPARAM) -> (f32, f32) {
        (
            (lp.0 & 0xFFFF) as i16 as f32 / self.scale,
            ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale,
        )
    }

    fn on_split(&self, lp: LPARAM) -> bool {
        let (px, py) = self.point(lp);
        let [_, y, _, h] = self.layout.panel;
        (px - self.layout.split_x).abs() <= GRAB && py >= y && py < y + h
    }

    fn row_at(&self, lp: LPARAM) -> Option<usize> {
        let (px, py) = self.point(lp);
        self.layout
            .rows
            .iter()
            .find(|(_, r)| px >= r[0] && px < r[0] + r[2] && py >= r[1] && py < r[1] + r[3])
            .map(|(i, _)| *i)
    }
}

pub fn open(
    engine: Rc<Engine>,
    uses: Uses,
    preset: Option<Vec<usize>>,
    note: Option<String>,
    restore: Option<String>,
) {
    with(|p| unsafe {
        p.engine = Some(engine);
        p.uses = uses;
        p.query.clear();
        p.preset = preset;
        p.note = note;
        p.restore = restore;
        p.target = GetForegroundWindow().0 as isize;
        p.compact = false;
        p.caret_on = true;
        p.split_hot = false;
        p.drag = None;
        p.search();
        p.place();
        p.show();
    });
}

/// Where the caret of the window in front is, on screen: its top and its bottom. The
/// system caret first; then the one the application tells accessibility tools about
/// (Chrome and Electron draw their own caret and only say where it is that way).
pub fn caret() -> Option<(POINT, POINT)> {
    use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
    unsafe {
        let fg = GetForegroundWindow();
        let mut gi = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let tid = GetWindowThreadProcessId(fg, None);
        let known = tid != 0 && GetGUIThreadInfo(tid, &mut gi).is_ok();
        if known && !gi.hwndCaret.is_invalid() && gi.rcCaret.bottom > gi.rcCaret.top {
            let mut a = POINT {
                x: gi.rcCaret.left,
                y: gi.rcCaret.top,
            };
            let mut b = POINT {
                x: gi.rcCaret.left,
                y: gi.rcCaret.bottom,
            };
            let _ = ClientToScreen(gi.hwndCaret, &mut a);
            let _ = ClientToScreen(gi.hwndCaret, &mut b);
            return Some((a, b));
        }
        let target = if known && !gi.hwndFocus.is_invalid() {
            gi.hwndFocus
        } else {
            fg
        };
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        AccessibleObjectFromWindow(target, OBJID_CARET.0 as u32, &IAccessible::IID, &mut raw)
            .ok()?;
        if raw.is_null() {
            return None;
        }
        let acc = IAccessible::from_raw(raw);
        let (mut l, mut t, mut w, mut h) = (0, 0, 0, 0);
        acc.accLocation(&mut l, &mut t, &mut w, &mut h, &VARIANT::from(0i32))
            .ok()?;
        if h <= 0 || (l == 0 && t == 0) {
            return None; // no caret to show (no text field has the focus)
        }
        Some((POINT { x: l, y: t }, POINT { x: l, y: t + h }))
    }
}

/// The completion shortcut's small list, on `sel`, under `caret` (see `caret`). It
/// writes nothing itself: the app does, when Ctrl is let go (or Enter).
pub fn open_compact(
    engine: Rc<Engine>,
    uses: Uses,
    cands: Vec<usize>,
    sel: usize,
    typed: String,
    caret: Option<(POINT, POINT)>,
    note: Option<String>,
) {
    with(|p| unsafe {
        p.engine = Some(engine);
        p.uses = uses;
        p.query.clear();
        p.mark = typed;
        p.preset = Some(cands);
        p.note = note;
        p.restore = None;
        p.target = GetForegroundWindow().0 as isize;
        p.compact = true;
        p.split_hot = false;
        p.drag = None;
        p.search();
        p.sel = sel.min(p.hits.len().saturating_sub(1));
        p.place_compact(caret);
        p.keep_visible();
        p.show();
    });
}

/// The small list's one-line note (above the text, where "It writes" is).
pub fn set_note(note: Option<String>) {
    with(|p| unsafe {
        if p.open && p.compact {
            p.note = note;
            p.present();
        }
    });
}

/// Move the small list to `sel`.
pub fn select(sel: usize) {
    with(|p| unsafe {
        if !p.open || !p.compact {
            return;
        }
        p.sel = sel.min(p.hits.len().saturating_sub(1));
        p.keep_visible();
        p.present();
    });
}

/// Close without a word. Used when you click elsewhere or switch window.
pub fn close() {
    with(|p| unsafe { p.hide() });
}

pub fn cancel() -> Outcome {
    with(|p| unsafe {
        p.hide();
        Outcome::Cancel(p.restore.take())
    })
    .unwrap_or(Outcome::None)
}

/// Arrows, Page Up/Down, Enter and Tab.
pub fn nav(vk: u32) -> Outcome {
    with(|p| unsafe {
        let n = p.hits.len();
        match vk {
            0x0D | 0x09 => {
                if let Some(h) = p.hits.get(p.sel) {
                    let sn = h.snippet;
                    p.hide();
                    return Outcome::Commit(sn);
                }
                return Outcome::None;
            }
            0x26 if n > 0 => p.sel = if p.sel == 0 { n - 1 } else { p.sel - 1 },
            0x28 if n > 0 => p.sel = if p.sel + 1 >= n { 0 } else { p.sel + 1 },
            0x21 if n > 0 => p.sel = p.sel.saturating_sub(MAX_ROWS),
            0x22 if n > 0 => p.sel = (p.sel + MAX_ROWS).min(n - 1),
            _ => {}
        }
        p.keep_visible();
        p.caret_on = true;
        p.present();
        Outcome::None
    })
    .unwrap_or(Outcome::None)
}

pub fn push_char(c: char) {
    with(|p| unsafe {
        if p.query.chars().count() < 80 {
            p.query.push(c);
        }
        p.caret_on = true;
        p.search();
        p.present();
    });
}

pub fn backspace(whole: bool) {
    with(|p| unsafe {
        if whole {
            p.query.clear();
        } else {
            p.query.pop();
        }
        p.caret_on = true;
        p.search();
        p.present();
    });
}

pub fn wheel(delta: i16) {
    with(|p| unsafe {
        let max_top = p.hits.len().saturating_sub(MAX_ROWS);
        p.top = if delta > 0 {
            p.top.saturating_sub(1)
        } else {
            (p.top + 1).min(max_top)
        };
        p.sel = p.sel.clamp(
            p.top,
            (p.top + MAX_ROWS).min(p.hits.len()).saturating_sub(1),
        );
        p.present();
    });
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER if wp.0 == BLINK => {
            with(|p| {
                if !p.open {
                    return;
                }
                // You went to another window: the list has no one to write to any more.
                if GetForegroundWindow().0 as isize != p.target {
                    p.hide();
                    return;
                }
                if p.compact {
                    return; // no search field, nothing blinks
                }
                // The pointer may have left the window straight off the line.
                if p.split_hot && p.drag.is_none() {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let (fx, fy) = (
                        (pt.x - p.pos.x) as f32 / p.scale,
                        (pt.y - p.pos.y) as f32 / p.scale,
                    );
                    let [_, y, _, h] = p.layout.panel;
                    p.split_hot = (fx - p.layout.split_x).abs() <= GRAB && fy >= y && fy < y + h;
                }
                p.caret_on = !p.caret_on;
                p.present();
            });
            return LRESULT(0);
        }
        WM_SETCURSOR | WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP if is_compact() => {
            return LRESULT(0); // the small list is not for the mouse
        }
        WM_SETCURSOR => {
            // Over the line, the pointer says "drag me".
            if with(|p| p.open && (p.split_hot || p.drag.is_some())).unwrap_or(false) {
                if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                    SetCursor(c);
                    return LRESULT(1);
                }
            }
        }
        WM_LBUTTONDOWN => {
            with(|p| {
                if p.open && p.on_split(lp) {
                    let (px, _) = p.point(lp);
                    p.drag = Some(px - p.layout.split_x);
                    SetCapture(p.hwnd);
                    p.present();
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            with(|p| {
                if !p.open {
                    return;
                }
                if let Some(off) = p.drag {
                    let (px, _) = p.point(lp);
                    let w = (px - off - p.layout.panel[0]).clamp(draw::SPLIT_MIN, draw::SPLIT_MAX);
                    if (w - p.split).abs() >= 0.5 {
                        p.split = w;
                        p.present();
                    }
                    return;
                }
                let hot = p.on_split(lp);
                let mut dirty = hot != p.split_hot;
                p.split_hot = hot;
                if !hot {
                    if let Some(i) = p.row_at(lp) {
                        if i != p.sel {
                            p.sel = i;
                            dirty = true;
                        }
                    }
                }
                if dirty {
                    p.present();
                }
            });
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            with(|p| {
                if p.drag.is_none() && p.split_hot {
                    p.split_hot = false;
                    if p.open {
                        p.present();
                    }
                }
            });
        }
        WM_LBUTTONUP => {
            let picked = with(|p| {
                if p.drag.take().is_some() {
                    let _ = ReleaseCapture();
                    p.save_split();
                    p.split_hot = p.on_split(lp);
                    p.present();
                    return None;
                }
                let i = p.row_at(lp)?;
                let sn = p.hits.get(i)?.snippet;
                p.hide();
                Some(sn)
            })
            .flatten();
            if let Some(sn) = picked {
                crate::app::outcome(Outcome::Commit(sn));
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// `--shot`: the popup as a PNG, on a plain backdrop, without opening any window.
pub unsafe fn shot(
    engine: &Engine,
    uses: &Uses,
    dir: &std::path::Path,
    query: &str,
    sel: usize,
    scale: f32,
    out: &str,
) -> Result<()> {
    let gfx = Gfx::new()?;
    let hits = engine.search(query);
    let w = ((draw::PANEL_W + 2.0 * MARGIN) * scale).ceil() as i32;
    let h = ((draw::PANEL_H + 2.0 * MARGIN) * scale).ceil() as i32;
    let surf = Surface::new(w, h)?;
    let view = View {
        query,
        caret_on: true,
        hits: &hits,
        sel: sel.min(hits.len().saturating_sub(1)),
        top: 0,
        engine,
        uses,
        note: None,
        split: load_split(&dir.join("ui.json")),
        split_hot: false,
        compact: false,
        mark: "",
        panel_h: 0.0,
    };
    gfx.paint(&surf, scale, &view, true)?;
    let _ = GdiFlush();
    save_png(out, w as u32, h as u32, surf.pixels())
}

/// `--shot compact`: the completion list for what `typed` completes to, as a PNG.
pub unsafe fn shot_compact(
    engine: &Engine,
    uses: &Uses,
    dir: &std::path::Path,
    typed: &str,
    sel: usize,
    scale: f32,
    out: &str,
) -> Result<()> {
    let gfx = Gfx::new()?;
    let buf: Vec<char> = typed.chars().collect();
    let cands = engine
        .completion(&buf, 0)
        .map(|(_, c)| c)
        .unwrap_or_default();
    let hits: Vec<Hit> = cands
        .iter()
        .map(|&i| Hit {
            snippet: i,
            score: 0,
            ranges: Vec::new(),
        })
        .collect();
    let split = load_split(&dir.join("ui.json"));
    // as on a 1080p screen: 60% of its work area
    let panel_h = gfx.compact_height(engine, &hits, split, 1032.0 * 0.6);
    let sel = sel.min(hits.len().saturating_sub(1));
    let rows = draw::compact_rows(panel_h);
    let w = ((draw::PANEL_W + 2.0 * MARGIN) * scale).ceil() as i32;
    let h = ((panel_h + 2.0 * MARGIN) * scale).ceil() as i32;
    let surf = Surface::new(w, h)?;
    let view = View {
        query: "",
        caret_on: false,
        hits: &hits,
        sel,
        top: (sel + 1).saturating_sub(rows),
        engine,
        uses,
        note: None,
        split,
        split_hot: false,
        compact: true,
        mark: typed,
        panel_h,
    };
    gfx.paint(&surf, scale, &view, true)?;
    let _ = GdiFlush();
    save_png(out, w as u32, h as u32, surf.pixels())
}

unsafe fn save_png(path: &str, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let wic: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = wic.CreateStream()?;
    stream.InitializeFromFilename(&HSTRING::from(path), GENERIC_WRITE.0)?;
    let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let mut frame: Option<IWICBitmapFrameEncode> = None;
    enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
    let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
    frame.Initialize(None)?;
    frame.SetSize(w, h)?;
    let mut format = GUID_WICPixelFormat32bppBGRA;
    frame.SetPixelFormat(&mut format)?;
    frame.WritePixels(h, w * 4, bgra)?;
    frame.Commit()?;
    enc.Commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_scrolls_only_over_the_panel() {
        let area = [100.0, 50.0, 940.0, 650.0];
        assert!(inside(area, POINT { x: 100, y: 50 }));
        assert!(inside(area, POINT { x: 939, y: 649 }));
        assert!(!inside(area, POINT { x: 940, y: 300 }));
        assert!(!inside(area, POINT { x: 500, y: 49 }));
    }
}
