//! The list on Linux: what it shows and how its keys move it (on the main thread, like
//! everything the typing logic drives), and the window that shows it (a thread of its own).
//!
//! The window never takes the keyboard focus: the keys keep coming from the kernel and the
//! text is written into the window you were typing in. Where Wayland offers layer-shell
//! (KDE Plasma, wlroots) it is an overlay surface (`list_wl`); elsewhere (X11, GNOME
//! through Xwayland) an override-redirect X11 window.

use super::paint::{self, Fonts, Layout, View, MAX_ROWS};
use super::Msg;
use crate::core::{Key, List as State, ListKey};
use crate::engine::{Engine, Hit};
use crate::files::Uses;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub enum Outcome {
    None,
    Commit(usize),
    Cancel(Option<String>),
}

/// What the window tells the main thread.
pub enum Back {
    /// A row was clicked (the big list): write that snippet.
    Chose(usize),
    /// The wheel turned over the big list (up: positive).
    Wheel(i32),
}

pub(super) enum Cmd {
    /// `caret`: the caret on the screen (x, y, width, height), to open under it.
    Show { bgra: Vec<u8>, w: u32, h: u32, scale: f32, caret: Option<(i32, i32, i32, i32)> },
    Hide,
}

pub struct List {
    open: bool,
    compact: bool,
    engine: Option<Rc<Engine>>,
    uses: Uses,
    query: String,
    preset: Option<Vec<usize>>,
    note: Option<String>,
    restore: Option<String>,
    mark: String,
    hits: Vec<Hit>,
    sel: usize,
    top: usize,
    compact_h: f32,
    /// Where the caret is, for the compact list (X11, from AT-SPI), when known.
    caret: Option<(i32, i32, i32, i32)>,
    split: f32,
    fonts: Option<Fonts>,
    tried_fonts: bool,
    tx: Option<(Sender<Cmd>, super::clip::Waker)>,
    inside: Arc<AtomicBool>,
    layout: Arc<Mutex<(Layout, f32)>>,
    /// The scale pictures are drawn at (f32 bits): the window side may change it.
    scale: Arc<AtomicU32>,
}

fn load_split(file: &Path) -> f32 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["split"].as_f64())
        .map(|w| (w as f32).clamp(paint::SPLIT_MIN, paint::SPLIT_MAX))
        .unwrap_or(paint::SPLIT_DEFAULT)
}

impl List {
    pub fn new(dir: &Path, back: Sender<Msg>) -> List {
        let inside = Arc::new(AtomicBool::new(false));
        let layout = Arc::new(Mutex::new((Layout::default(), 1.0)));
        let (tx, rx) = channel();
        let wake = super::clip::Waker::new();
        let scale = Arc::new(AtomicU32::new(1f32.to_bits()));
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some() && super::list_wl::offered();
        let ok = if wayland {
            match super::list_wl::start(rx, wake.clone(), back, inside.clone(), layout.clone(), scale.clone()) {
                Ok(()) => {
                    super::log("list: Wayland layer-shell");
                    true
                }
                Err(e) => {
                    super::log(&format!("list: layer-shell failed ({e}), the list cannot be shown"));
                    false
                }
            }
        } else {
            scale.store(window::scale().to_bits(), Ordering::Relaxed);
            let ok = window::start(rx, wake.clone(), back, inside.clone(), layout.clone());
            if ok {
                super::log("list: X11 window");
            } else {
                super::log("list: no X11 display, the list cannot be shown (Snippets still writes)");
            }
            ok
        };
        List {
            open: false,
            compact: false,
            engine: None,
            uses: Uses::new(),
            query: String::new(),
            preset: None,
            note: None,
            restore: None,
            mark: String::new(),
            hits: Vec::new(),
            sel: 0,
            top: 0,
            compact_h: 0.0,
            caret: None,
            split: load_split(&PathBuf::from(dir).join("ui.json")),
            fonts: None,
            tried_fonts: false,
            tx: ok.then_some((tx, wake)),
            inside,
            layout,
            scale,
        }
    }

    fn send(&self, c: Cmd) {
        if let Some((tx, wake)) = &self.tx {
            if tx.send(c).is_ok() {
                wake.wake();
            }
        }
    }

    pub fn state(&self) -> State {
        match (self.open, self.compact) {
            (false, _) => State::Closed,
            (true, true) => State::Compact,
            (true, false) => State::Big,
        }
    }

    pub fn pointer_inside(&self) -> bool {
        self.open && self.inside.load(Ordering::Relaxed)
    }

    fn search(&mut self) {
        let Some(engine) = self.engine.clone() else { return };
        self.hits = match (&self.preset, self.query.is_empty()) {
            (Some(list), true) => list
                .iter()
                .map(|&i| Hit { snippet: i, score: 0, ranges: Vec::new() })
                .collect(),
            _ => engine.search(&self.query),
        };
        self.sel = 0;
        self.top = 0;
    }

    fn keep_visible(&mut self) {
        let rows = if self.compact && self.compact_h > 0.0 { paint::compact_rows(self.compact_h) } else { MAX_ROWS };
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + rows {
            self.top = self.sel + 1 - rows;
        }
    }

    fn fonts(&mut self) -> Option<&Fonts> {
        if !self.tried_fonts {
            self.tried_fonts = true;
            self.fonts = Fonts::load();
            if self.fonts.is_none() {
                super::log("list: no font found (fc-match), the list cannot be drawn");
            }
        }
        self.fonts.as_ref()
    }

    fn present(&mut self) {
        if !self.open {
            return;
        }
        let Some(engine) = self.engine.clone() else { return };
        let scale = f32::from_bits(self.scale.load(Ordering::Relaxed));
        if self.fonts().is_none() {
            return;
        }
        let fonts = self.fonts.as_ref().expect("fonts");
        let view = View {
            query: &self.query,
            caret_on: true,
            hits: &self.hits,
            sel: self.sel,
            top: self.top,
            engine: &engine,
            uses: &self.uses,
            note: self.note.as_deref(),
            split: self.split,
            compact: self.compact,
            mark: &self.mark,
            panel_h: self.compact_h,
        };
        let Some((pm, layout)) = paint::paint(fonts, scale, &view, false) else { return };
        if let Ok(mut l) = self.layout.lock() {
            *l = (layout, scale);
        }
        // premultiplied RGBA to the BGRA X11 wants
        let mut bgra = pm.take();
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let (w, h) = paint::size(&view, scale);
        let caret = if self.compact { self.caret } else { None };
        self.send(Cmd::Show { bgra, w, h, scale, caret });
    }

    pub fn open(
        &mut self,
        engine: Rc<Engine>,
        uses: Uses,
        preset: Option<Vec<usize>>,
        note: Option<String>,
        restore: Option<String>,
        _window: isize,
    ) {
        self.engine = Some(engine);
        self.uses = uses;
        self.query.clear();
        self.mark.clear();
        self.preset = preset;
        self.note = note;
        self.restore = restore;
        self.compact = false;
        self.open = true;
        self.search();
        self.present();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_compact(
        &mut self,
        engine: Rc<Engine>,
        uses: Uses,
        cands: Vec<usize>,
        sel: usize,
        typed: String,
        note: Option<String>,
        caret: Option<(i32, i32, i32, i32)>,
    ) {
        self.caret = caret;
        self.engine = Some(engine.clone());
        self.uses = uses;
        self.query.clear();
        self.mark = typed;
        self.preset = Some(cands);
        self.note = note;
        self.restore = None;
        self.compact = true;
        self.open = true;
        self.search();
        self.sel = sel.min(self.hits.len().saturating_sub(1));
        let cap = 560.0;
        self.fonts();
        self.compact_h = match &self.fonts {
            Some(f) => paint::compact_height(f, &engine, &self.hits, self.split, cap),
            None => 300.0,
        };
        self.keep_visible();
        self.present();
    }

    pub fn set_note(&mut self, note: Option<String>) {
        if self.open && self.compact {
            self.note = note;
            self.present();
        }
    }

    pub fn select(&mut self, sel: usize) {
        if !self.open || !self.compact {
            return;
        }
        self.sel = sel.min(self.hits.len().saturating_sub(1));
        self.keep_visible();
        self.present();
    }

    pub fn hide(&mut self) {
        if self.open {
            self.open = false;
            self.inside.store(false, Ordering::Relaxed);
            self.send(Cmd::Hide);
        }
    }

    pub fn key(&mut self, k: ListKey) -> Outcome {
        match k {
            ListKey::Nav(k) => self.nav(k),
            ListKey::Char(c) => {
                if self.query.chars().count() < 80 {
                    self.query.push(c);
                }
                self.search();
                self.present();
                Outcome::None
            }
            ListKey::Back { whole } => {
                if whole {
                    self.query.clear();
                } else {
                    self.query.pop();
                }
                self.search();
                self.present();
                Outcome::None
            }
            ListKey::Cancel => {
                self.hide();
                Outcome::Cancel(self.restore.take())
            }
            ListKey::Close => {
                self.hide();
                Outcome::None
            }
        }
    }

    fn nav(&mut self, k: Key) -> Outcome {
        let n = self.hits.len();
        match k {
            Key::ENTER | Key::TAB => {
                if let Some(h) = self.hits.get(self.sel) {
                    let sn = h.snippet;
                    self.hide();
                    return Outcome::Commit(sn);
                }
                return Outcome::None;
            }
            Key::UP if n > 0 => self.sel = if self.sel == 0 { n - 1 } else { self.sel - 1 },
            Key::DOWN if n > 0 => self.sel = if self.sel + 1 >= n { 0 } else { self.sel + 1 },
            Key::PAGE_UP if n > 0 => self.sel = self.sel.saturating_sub(MAX_ROWS),
            Key::PAGE_DOWN if n > 0 => self.sel = (self.sel + MAX_ROWS).min(n - 1),
            _ => {}
        }
        self.keep_visible();
        self.present();
        Outcome::None
    }

    pub fn wheel(&mut self, delta: i32) {
        if !self.open || self.compact {
            return;
        }
        let max_top = self.hits.len().saturating_sub(MAX_ROWS);
        self.top = if delta > 0 { self.top.saturating_sub(1) } else { (self.top + 1).min(max_top) };
        self.sel = self.sel.clamp(self.top, (self.top + MAX_ROWS).min(self.hits.len()).saturating_sub(1));
        self.present();
    }

    pub fn is_compact(&self) -> bool {
        self.compact
    }
}

/// The picture of the list for the settings page (`--shot`), as PNG.
pub fn shot(engine: &Engine, uses: &Uses, dir: &Path, query: &str, sel: usize, scale: f32, compact: bool) -> Result<Vec<u8>, String> {
    let fonts = Fonts::load().ok_or("no font found")?;
    let split = load_split(&dir.join("ui.json"));
    let (hits, mark, panel_h) = if compact {
        let buf: Vec<char> = query.chars().collect();
        let (_, cands) = engine.completion(&buf, 0).ok_or("nothing completes that")?;
        let hits: Vec<Hit> = cands.into_iter().map(|i| Hit { snippet: i, score: 0, ranges: Vec::new() }).collect();
        let h = paint::compact_height(&fonts, engine, &hits, split, 560.0);
        (hits, query.to_string(), h)
    } else {
        (engine.search(query), String::new(), 0.0)
    };
    let view = View {
        query: if compact { "" } else { query },
        caret_on: true,
        hits: &hits,
        sel: sel.min(hits.len().saturating_sub(1)),
        top: 0,
        engine,
        uses,
        note: None,
        split,
        compact,
        mark: &mark,
        panel_h,
    };
    let (pm, _) = paint::paint(&fonts, scale, &view, true).ok_or("cannot draw")?;
    pm.encode_png().map_err(|e| e.to_string())
}

mod window {
    use super::*;
    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::*;
    use x11rb::protocol::Event;
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    /// The desktop's scale for X11 programs (Xft.dpi / 96), 1 when it does not say.
    pub fn scale() -> f32 {
        let Ok((conn, screen)) = x11rb::connect(None) else { return 1.0 };
        let root = conn.setup().roots[screen].root;
        let Some(r) = conn
            .get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 100_000)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return 1.0;
        };
        let text = String::from_utf8_lossy(&r.value).into_owned();
        dpi_scale(&text)
    }

    /// Where the list's window goes so its panel opens just under the caret (above it when
    /// there is no room below), kept on the monitor. The panel sits `MARGIN` inside the
    /// window (its shadow's room).
    pub fn under_caret(
        (cx, cy, _cw, ch): (i32, i32, i32, i32),
        (w, h): (i32, i32),
        scale: f32,
        (mx, my, mw, mh): (i32, i32, i32, i32),
    ) -> (i32, i32) {
        let m = (paint::MARGIN * scale) as i32;
        let gap = (6.0 * scale) as i32;
        let x = (cx - m - (24.0 * scale) as i32).clamp(mx - m, (mx + mw - w + m).max(mx - m));
        let below = cy + ch + gap - m;
        let y = if below + h - m <= my + mh { below } else { cy - gap - (h - m) };
        (x, y.max(my - m))
    }

    pub fn dpi_scale(resources: &str) -> f32 {
        resources
            .lines()
            .find_map(|l| l.strip_prefix("Xft.dpi:"))
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map_or(1.0, |d| (d / 96.0).clamp(1.0, 4.0))
    }

    struct Win {
        conn: RustConnection,
        root: Window,
        win: Window,
        gc: Gcontext,
        depth: u8,
        shown: Option<(Vec<u8>, u32, u32)>,
        mapped: bool,
    }

    impl Win {
        /// The primary monitor (or the first, or the whole screen): x, y, w, h.
        fn monitor(&self) -> (i32, i32, i32, i32) {
            let screen = &self.conn.setup().roots[0];
            let whole = (0, 0, screen.width_in_pixels as i32, screen.height_in_pixels as i32);
            let Some(r) = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok()) else {
                return whole;
            };
            r.monitors
                .iter()
                .find(|m| m.primary)
                .or_else(|| r.monitors.first())
                .map_or(whole, |m| (m.x as i32, m.y as i32, m.width as i32, m.height as i32))
        }

        fn show(&mut self, bgra: Vec<u8>, w: u32, h: u32, scale: f32, caret: Option<(i32, i32, i32, i32)>) {
            let (mx, my, mw, mh) = self.monitor();
            let (x, y) = match caret {
                Some(c) => under_caret(c, (w as i32, h as i32), scale, (mx, my, mw, mh)),
                // a little above the middle, like a dialog
                None => (mx + (mw - w as i32) / 2, my + ((mh - h as i32) * 2 / 5).max(0)),
            };
            let _ = self.conn.configure_window(
                self.win,
                &ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(w)
                    .height(h)
                    .stack_mode(StackMode::ABOVE),
            );
            if !self.mapped {
                let _ = self.conn.map_window(self.win);
                self.mapped = true;
            }
            self.shown = Some((bgra, w, h));
            self.draw();
        }

        fn draw(&self) {
            let Some((bgra, w, h)) = &self.shown else { return };
            let max = self.conn.maximum_request_bytes().saturating_sub(64);
            let per_row = (*w as usize) * 4;
            let rows_per = (max / per_row).max(1);
            let mut y = 0usize;
            while y < *h as usize {
                let n = rows_per.min(*h as usize - y);
                let part = &bgra[y * per_row..(y + n) * per_row];
                let _ = self.conn.put_image(
                    ImageFormat::Z_PIXMAP,
                    self.win,
                    self.gc,
                    *w as u16,
                    n as u16,
                    0,
                    y as i16,
                    0,
                    self.depth,
                    part,
                );
                y += n;
            }
            let _ = self.conn.flush();
        }

        fn hide(&mut self) {
            if self.mapped {
                let _ = self.conn.unmap_window(self.win);
                self.mapped = false;
            }
            self.shown = None;
            let _ = self.conn.flush();
        }
    }

    fn argb_visual(conn: &RustConnection, screen: usize) -> Option<(u32, u8)> {
        let s = &conn.setup().roots[screen];
        for d in &s.allowed_depths {
            if d.depth != 32 {
                continue;
            }
            for v in &d.visuals {
                if v.class == VisualClass::TRUE_COLOR {
                    return Some((v.visual_id, 32));
                }
            }
        }
        None
    }

    pub fn start(
        rx: Receiver<Cmd>,
        wake: super::super::clip::Waker,
        back: Sender<Msg>,
        inside: std::sync::Arc<AtomicBool>,
        layout: std::sync::Arc<Mutex<(Layout, f32)>>,
    ) -> bool {
        let Ok((conn, screen)) = x11rb::connect(None) else { return false };
        let s = conn.setup().roots[screen].clone();
        let (visual, depth) = argb_visual(&conn, screen).unwrap_or((s.root_visual, s.root_depth));
        let Ok(win) = conn.generate_id() else { return false };
        let Ok(cmap) = conn.generate_id() else { return false };
        let _ = conn.create_colormap(ColormapAlloc::NONE, cmap, s.root, visual);
        let made = conn.create_window(
            depth,
            win,
            s.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .override_redirect(1)
                .colormap(cmap)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::ENTER_WINDOW
                        | EventMask::LEAVE_WINDOW
                        | EventMask::POINTER_MOTION,
                ),
        );
        if made.is_err() {
            return false;
        }
        drop(made);
        {
            let atom = |n: &[u8]| conn.intern_atom(false, n).ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
            if let (Some(t), Some(popup)) = (atom(b"_NET_WM_WINDOW_TYPE"), atom(b"_NET_WM_WINDOW_TYPE_POPUP_MENU")) {
                let _ = conn.change_property32(PropMode::REPLACE, win, t, AtomEnum::ATOM, &[popup]);
            }
        }
        let _ = conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"Snippets");
        let _ = conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"snippets\0Snippets\0");
        let Ok(gc) = conn.generate_id() else { return false };
        let _ = conn.create_gc(gc, win, &CreateGCAux::new());
        let _ = conn.flush();
        let mut w = Win { conn, root: s.root, win, gc, depth, shown: None, mapped: false };
        std::thread::Builder::new()
            .name("list".into())
            .spawn(move || {
                use std::os::fd::AsRawFd;
                loop {
                    loop {
                        match rx.try_recv() {
                            Ok(Cmd::Show { bgra, w: pw, h: ph, scale, caret }) => w.show(bgra, pw, ph, scale, caret),
                            Ok(Cmd::Hide) => w.hide(),
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                        }
                    }
                    while let Ok(Some(e)) = w.conn.poll_for_event() {
                        match e {
                            Event::Expose(_) => w.draw(),
                            Event::EnterNotify(_) => inside.store(true, Ordering::Relaxed),
                            Event::LeaveNotify(_) => inside.store(false, Ordering::Relaxed),
                            Event::ButtonPress(b) => {
                                let (l, scale) = layout.lock().map(|l| l.clone()).unwrap_or_default();
                                let (x, y) = (b.event_x as f32 / scale, b.event_y as f32 / scale);
                                let [px, py, pw, ph] = l.panel;
                                let on_panel = x >= px && x < px + pw && y >= py && y < py + ph;
                                inside.store(on_panel, Ordering::Relaxed);
                                match b.detail {
                                    1 => {
                                        if let Some((i, _)) = l.rows.iter().find(|(_, [rx, ry, cb, rh])| {
                                            x >= *rx && x < rx + cb && y >= *ry && y < ry + rh
                                        }) {
                                            let _ = back.send(Msg::List(Back::Chose(*i)));
                                        }
                                    }
                                    4 => {
                                        let _ = back.send(Msg::List(Back::Wheel(1)));
                                    }
                                    5 => {
                                        let _ = back.send(Msg::List(Back::Wheel(-1)));
                                    }
                                    _ => {}
                                }
                            }
                            Event::MotionNotify(m) => {
                                let (l, scale) = layout.lock().map(|l| l.clone()).unwrap_or_default();
                                let (x, y) = (m.event_x as f32 / scale, m.event_y as f32 / scale);
                                let [px, py, pw, ph] = l.panel;
                                inside.store(x >= px && x < px + pw && y >= py && y < py + ph, Ordering::Relaxed);
                            }
                            _ => {}
                        }
                    }
                    let mut p = [
                        libc::pollfd { fd: w.conn.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                        libc::pollfd { fd: wake.0, events: libc::POLLIN, revents: 0 },
                    ];
                    unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
                    if p[1].revents != 0 {
                        wake.drain();
                    }
                }
            })
            .is_ok()
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn under_the_caret() {
            let mon = (0, 0, 1920, 1080);
            // room below: the panel's top 6 px under the caret, its left 24 px before it
            let (x, y) = super::under_caret((500, 300, 1, 20), (928, 300), 1.0, mon);
            assert_eq!((x + 44, y + 44), (476, 326));
            // no room below: above the caret
            let (_, y) = super::under_caret((500, 900, 1, 20), (928, 300), 1.0, mon);
            assert_eq!(y + 300 - 44, 894);
            // near the right edge: kept on the screen (the shadow may go past it)
            let (x, _) = super::under_caret((1900, 300, 1, 20), (928, 300), 1.0, mon);
            assert_eq!(x + 928 - 44, 1920);
        }

        #[test]
        fn dpi() {
            assert_eq!(super::dpi_scale("Xft.antialias:\t1\nXft.dpi:\t192\n"), 2.0);
            assert_eq!(super::dpi_scale("Xft.antialias:\t1\n"), 1.0);
        }
    }
}
