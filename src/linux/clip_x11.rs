//! The clipboard as the X11 selection `CLIPBOARD` (an X11 session; GNOME on Wayland through
//! Xwayland, which hands it to Wayland applications). See `clip` for the rules.

use super::clip::{self, Cmd, Saved, Shared, Waker};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

enum Holds {
    Nothing,
    Snippet(String),
    Old(Saved),
}

struct X {
    conn: RustConnection,
    win: Window,
    clipboard: Atom,
    targets: Atom,
    incr: Atom,
    prop: Atom,
    atoms: HashMap<String, Atom>,
    names: HashMap<Atom, String>,
    holds: Holds,
    saved: Option<Saved>,
    shared: Arc<Shared>,
    /// Events that came while waiting for an answer, handled after.
    later: Vec<Event>,
}

impl X {
    fn atom(&mut self, name: &str) -> Atom {
        if let Some(a) = self.atoms.get(name) {
            return *a;
        }
        let a = self
            .conn
            .intern_atom(false, name.as_bytes())
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.atom);
        self.atoms.insert(name.to_string(), a);
        self.names.insert(a, name.to_string());
        a
    }

    fn name(&mut self, atom: Atom) -> String {
        if let Some(n) = self.names.get(&atom) {
            return n.clone();
        }
        let n = self
            .conn
            .get_atom_name(atom)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| String::from_utf8_lossy(&r.name).into_owned())
            .unwrap_or_default();
        self.names.insert(atom, n.clone());
        self.atoms.insert(n.clone(), atom);
        n
    }

    /// Wait for an event that `want` takes, keeping the others for later.
    fn wait_for(&mut self, deadline: Instant, want: impl Fn(&Event) -> bool) -> Option<Event> {
        let _ = self.conn.flush();
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(e)) if want(&e) => return Some(e),
                Ok(Some(e)) => self.later.push(e),
                Ok(None) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return None;
                    }
                    let mut p = libc::pollfd {
                        fd: self.conn.stream().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    unsafe { libc::poll(&mut p, 1, left.as_millis().max(1) as i32) };
                }
                Err(_) => return None,
            }
        }
    }

    /// Ask the owner for one format; its bytes and their type.
    fn convert(&mut self, target: Atom, deadline: Instant, cap: usize) -> Option<(Vec<u8>, Atom, u8)> {
        let _ = self.conn.delete_property(self.win, self.prop);
        self.conn
            .convert_selection(self.win, self.clipboard, target, self.prop, CURRENT_TIME)
            .ok()?;
        let win = self.win;
        let ev = self.wait_for(deadline, |e| matches!(e, Event::SelectionNotify(n) if n.requestor == win))?;
        let Event::SelectionNotify(n) = ev else { return None };
        if n.property == x11rb::NONE {
            return None;
        }
        let r = self
            .conn
            .get_property(true, self.win, self.prop, AtomEnum::ANY, 0, (cap / 4 + 1) as u32)
            .ok()?
            .reply()
            .ok()?;
        if r.type_ != self.incr {
            if r.bytes_after > 0 {
                return None; // past the cap
            }
            return Some((r.value, r.type_, r.format));
        }
        // INCR: the owner sends it in parts, each on a property change; an empty one ends it
        let (prop, win) = (self.prop, self.win);
        let mut out = Vec::new();
        let mut kind = 0;
        let mut format = 8;
        loop {
            self.wait_for(deadline, |e| {
                matches!(e, Event::PropertyNotify(p) if p.window == win && p.atom == prop && p.state == Property::NEW_VALUE)
            })?;
            let r = self
                .conn
                .get_property(true, self.win, self.prop, AtomEnum::ANY, 0, u32::MAX / 4)
                .ok()?
                .reply()
                .ok()?;
            if r.value.is_empty() {
                return Some((out, kind, format));
            }
            kind = r.type_;
            format = r.format;
            out.extend_from_slice(&r.value);
            if out.len() > cap {
                return None;
            }
        }
    }

    fn save(&mut self) -> Saved {
        let owner = self
            .conn
            .get_selection_owner(self.clipboard)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(x11rb::NONE, |r| r.owner);
        if owner == x11rb::NONE {
            return Vec::new();
        }
        let deadline = Instant::now() + clip::SAVE_TIME;
        let Some((list, _, 32)) = self.convert(self.targets, deadline, 1 << 16) else {
            return Vec::new();
        };
        let atoms: Vec<Atom> = list.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
        let mut out = Vec::new();
        let mut total = 0;
        for a in atoms {
            let name = self.name(a);
            if !clip::keep_type(&name) || out.iter().any(|(n, _)| *n == name) {
                continue;
            }
            match self.convert(a, deadline, clip::SAVE_CAP - total) {
                Some((bytes, _, 8)) => {
                    total += bytes.len();
                    out.push((name, bytes));
                }
                Some(_) => {}
                None => super::log(&format!("clipboard: could not keep {name}")),
            }
        }
        out
    }

    fn own(&mut self, holds: Holds) {
        self.holds = holds;
        let _ = self.conn.set_selection_owner(self.win, self.clipboard, CURRENT_TIME);
        let _ = self.conn.flush();
    }

    fn put(&mut self, text: String) -> bool {
        match std::mem::replace(&mut self.holds, Holds::Nothing) {
            Holds::Snippet(_) => {}
            Holds::Old(saved) => self.saved = Some(saved),
            Holds::Nothing => {
                let s = self.save();
                super::log(&format!(
                    "clipboard: kept {} format(s), {} bytes",
                    s.len(),
                    s.iter().map(|(_, b)| b.len()).sum::<usize>()
                ));
                self.saved = Some(s);
            }
        }
        self.own(Holds::Snippet(text));
        let owner = self
            .conn
            .get_selection_owner(self.clipboard)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(x11rb::NONE, |r| r.owner);
        if owner != self.win {
            self.holds = Holds::Nothing;
            self.saved = None;
            return false;
        }
        self.shared.offered();
        true
    }

    fn restore(&mut self) {
        let Some(saved) = self.saved.take() else { return };
        *self.shared.times.lock().unwrap() = clip::Times::default();
        if !matches!(self.holds, Holds::Snippet(_)) {
            super::log("clipboard: something new was copied meanwhile, it stays");
            return;
        }
        super::log(&format!("clipboard: put back {} format(s)", saved.len()));
        if saved.is_empty() {
            self.holds = Holds::Nothing;
            let _ = self.conn.set_selection_owner(x11rb::NONE, self.clipboard, CURRENT_TIME);
            let _ = self.conn.flush();
        } else {
            self.own(Holds::Old(saved));
        }
    }

    fn answer(&mut self, req: SelectionRequestEvent) {
        let target = self.name(req.target);
        let property = if req.property == x11rb::NONE { req.target } else { req.property };
        let max = self.conn.maximum_request_bytes().saturating_sub(1024);
        let mut ok = false;
        let mut paste = false;
        if req.selection == self.clipboard {
            if req.target == self.targets {
                let mut names: Vec<String> = vec!["TARGETS".into()];
                match &self.holds {
                    Holds::Snippet(_) => names.extend(clip::offered_types().iter().map(|s| s.to_string())),
                    Holds::Old(saved) => names.extend(saved.iter().map(|(n, _)| n.clone())),
                    Holds::Nothing => {}
                }
                let atoms: Vec<Atom> = names.iter().map(|n| self.atom(n)).collect();
                ok = self
                    .conn
                    .change_property32(PropMode::REPLACE, req.requestor, property, AtomEnum::ATOM, &atoms)
                    .is_ok();
            } else {
                let bytes = match &self.holds {
                    Holds::Snippet(text) => {
                        let b = clip::snippet_bytes(text, &target);
                        if b.is_some() && target != clip::SECRET_HINT && self.shared.was_read() {
                            // the property holds it in full before the reader is told
                            paste = true;
                        }
                        b
                    }
                    Holds::Old(saved) => saved.iter().find(|(n, _)| *n == target).map(|(_, b)| b.clone()),
                    Holds::Nothing => None,
                };
                if let Some(b) = bytes.filter(|b| b.len() <= max) {
                    let kind = if target == "TEXT" { self.atom("UTF8_STRING") } else { req.target };
                    ok = self
                        .conn
                        .change_property8(PropMode::REPLACE, req.requestor, property, kind, &b)
                        .is_ok();
                }
            }
        }
        let note = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: if ok { property } else { x11rb::NONE },
        };
        let _ = self.conn.send_event(false, req.requestor, EventMask::NO_EVENT, note);
        let _ = self.conn.flush();
        if paste {
            self.shared.handed_over();
        }
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::SelectionRequest(req) => self.answer(req),
            Event::SelectionClear(c) if c.selection == self.clipboard => {
                // someone copied something: that stays, ours is out of date
                self.holds = Holds::Nothing;
                self.saved = None;
            }
            _ => {}
        }
    }
}

pub fn start(shared: Arc<Shared>, rx: Receiver<Cmd>, wake: Waker) -> Result<(), String> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots[screen].root;
    let win = conn.generate_id().map_err(|e| e.to_string())?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(|e| e.to_string())?;
    let mut x = X {
        conn,
        win,
        clipboard: 0,
        targets: 0,
        incr: 0,
        prop: 0,
        atoms: HashMap::new(),
        names: HashMap::new(),
        holds: Holds::Nothing,
        saved: None,
        shared,
        later: Vec::new(),
    };
    x.clipboard = x.atom("CLIPBOARD");
    x.targets = x.atom("TARGETS");
    x.incr = x.atom("INCR");
    x.prop = x.atom("SNIPPETS_SEL");
    if x.clipboard == 0 {
        return Err("no X11 atoms".into());
    }
    std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || loop {
            for e in std::mem::take(&mut x.later) {
                x.handle(e);
            }
            loop {
                match x.conn.poll_for_event() {
                    Ok(Some(e)) => x.handle(e),
                    Ok(None) => break,
                    Err(_) => {
                        super::log("clipboard: the X11 connection closed");
                        return;
                    }
                }
            }
            let due = clip::restore_due(&x.shared.times.lock().unwrap());
            let due = if x.saved.is_some() { due } else { None };
            if due.is_some_and(|d| d <= Instant::now()) {
                x.restore();
                continue;
            }
            let timeout = due.map_or(1000, |d| {
                d.saturating_duration_since(Instant::now()).as_millis().clamp(1, 1000) as i32
            });
            let mut fds = [
                libc::pollfd { fd: x.conn.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake.0, events: libc::POLLIN, revents: 0 },
            ];
            unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
            if fds[1].revents != 0 {
                wake.drain();
            }
            for cmd in clip::recv_all(&rx) {
                match cmd {
                    Cmd::Put(text, reply) => {
                        let ok = x.put(text);
                        let _ = reply.send(ok);
                    }
                    Cmd::Restore(reply) => {
                        x.restore();
                        let _ = reply.send(());
                    }
                }
            }
            let _ = x.conn.flush();
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}
