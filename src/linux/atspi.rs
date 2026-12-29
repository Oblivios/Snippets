//! What accessibility (AT-SPI) says: which program has the keyboard focus, which control
//! in it, and where its caret is. Used where the desktop itself says nothing (GNOME on
//! Wayland: the program in front, for `skip_apps` and the terminal paste keys) and for the
//! caret's place on X11 (the compact list opens under it).
//!
//! Only programs that speak AT-SPI answer: GTK and most GNOME programs always do; Qt,
//! Chromium and Electron programs only when accessibility is turned on. Where nothing
//! answers, Snippets does without (the list is centred, the paste keys come from the
//! settings).

use super::focus::{exe_of, Active};
use std::collections::HashMap;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

/// The control that last took the focus: its program's bus name and its object path.
#[derive(Debug, Clone, Default, PartialEq)]
struct Focused {
    sender: String,
    path: String,
}

pub struct Atspi {
    conn: Connection,
    focused: Arc<Mutex<Option<Focused>>>,
}

fn hash(s: &str) -> isize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    (h.finish() as isize) & isize::MAX
}

/// The accessibility bus (a bus of its own, its address on the session bus).
fn bus() -> Result<Connection, String> {
    let e = |e: zbus::Error| e.to_string();
    let session = Connection::session().map_err(e)?;
    let reply = session
        .call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.a11y.Bus"), "GetAddress", &())
        .map_err(e)?;
    let addr: String = reply.body().deserialize().map_err(e)?;
    // a program busy starting (or hung) must not hold the listener up
    zbus::blocking::connection::Builder::address(addr.as_str())
        .map_err(e)?
        .method_timeout(Duration::from_millis(400))
        .build()
        .map_err(e)
}

fn get<T: TryFrom<OwnedValue>>(conn: &Connection, dest: &str, path: &str, iface: &str, prop: &str) -> Option<T> {
    let reply = conn
        .call_method(Some(dest), path, Some("org.freedesktop.DBus.Properties"), "Get", &(iface, prop))
        .ok()?;
    let v: OwnedValue = reply.body().deserialize().ok()?;
    T::try_from(v).ok()
}

/// Does this object have the keyboard focus now (AT-SPI state FOCUSED, bit 12)?
fn has_focus(conn: &Connection, f: &Focused) -> bool {
    conn.call_method(Some(f.sender.as_str()), f.path.as_str(), Some("org.a11y.atspi.Accessible"), "GetState", &())
        .ok()
        .and_then(|r| r.body().deserialize::<Vec<u32>>().ok())
        .is_some_and(|words| words.first().is_some_and(|w| w & (1 << 12) != 0))
}

/// What we know about the program behind a bus name.
fn program(conn: &Connection, sender: &str, path: &str) -> Active {
    // the process (answered by the bus itself, at once) before the name (asked of the program)
    let pid: u32 = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixProcessID",
            &(sender,),
        )
        .ok()
        .and_then(|r| r.body().deserialize().ok())
        .unwrap_or(0);
    // the application object's name: the program's own name for itself
    let name = conn
        .call_method(Some(sender), path, Some("org.a11y.atspi.Accessible"), "GetApplication", &())
        .ok()
        .and_then(|r| r.body().deserialize::<(String, OwnedObjectPath)>().ok())
        .and_then(|(bus, app)| get::<String>(conn, &bus, app.as_str(), "org.a11y.atspi.Accessible", "Name"))
        .unwrap_or_default();
    let exe = exe_of(pid);
    Active {
        id: hash(sender),
        app: if exe.is_empty() { name.clone() } else { exe },
        class: name,
        instance: String::new(),
        pid,
    }
}

impl Atspi {
    /// Listen to focus changes. `active`, when given, is kept up to date with the program
    /// in focus (where the desktop does not say it).
    pub fn start(active: Option<Arc<Mutex<Active>>>) -> Result<Atspi, String> {
        let conn = bus()?;
        // programs only send the events someone asked for
        let reg = ("org.a11y.atspi.Registry", "/org/a11y/atspi/registry", "org.a11y.atspi.Registry");
        // focus changes, and caret moves and text changes (typing makes them: a text box
        // that had the focus before Snippets started is known from the first key; GTK 4
        // sends only the text changes)
        for event in ["object:state-changed:focused", "object:text-caret-moved", "object:text-changed"] {
            let new_form =
                conn.call_method(Some(reg.0), reg.1, Some(reg.2), "RegisterEvent", &(event, Vec::<String>::new(), ""));
            if new_form.is_err() {
                conn.call_method(Some(reg.0), reg.1, Some(reg.2), "RegisterEvent", &(event,))
                    .map_err(|e| e.to_string())?;
            }
        }
        let rule = "type='signal',interface='org.a11y.atspi.Event.Object'";
        let iter = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(64))
            .map_err(|e| e.to_string())?;
        let focused: Arc<Mutex<Option<Focused>>> = Arc::new(Mutex::new(None));
        let (f2, c2) = (focused.clone(), conn.clone());
        std::thread::Builder::new()
            .name("atspi".into())
            .spawn(move || {
                for msg in iter {
                    let Ok(msg) = msg else { continue };
                    let h = msg.header();
                    let (Some(sender), Some(path)) = (h.sender(), h.path()) else { continue };
                    type Body = (String, i32, i32, OwnedValue, HashMap<String, OwnedValue>);
                    let member = h.member().map(|m| m.to_string()).unwrap_or_default();
                    let Ok((detail, gained, _, _, _)) = msg.body().deserialize::<Body>() else { continue };
                    let focus = member == "StateChanged" && detail == "focused" && gained == 1;
                    if !focus && member != "TextCaretMoved" && member != "TextChanged" {
                        continue;
                    }
                    let f = Focused { sender: sender.to_string(), path: path.to_string() };
                    let same = f2.lock().ok().is_some_and(|s| s.as_ref() == Some(&f));
                    if same {
                        continue;
                    }
                    // a text event counts only from the control that has the focus: labels
                    // that change by themselves (a clock in a panel) send them too
                    if !focus && !has_focus(&c2, &f) {
                        continue;
                    }
                    let new_program = f2
                        .lock()
                        .ok()
                        .is_none_or(|s| s.as_ref().map(|o| o.sender != f.sender).unwrap_or(true));
                    if let Ok(mut s) = f2.lock() {
                        *s = Some(f.clone());
                    }
                    if !focus && !new_program {
                        continue;
                    }
                    if let Some(a) = &active {
                        let p = program(&c2, &f.sender, &f.path);
                        if let Ok(mut s) = a.lock() {
                            *s = p;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Atspi { conn, focused })
    }

    /// The control with the focus (0 when none is known): a new one means the caret is
    /// somewhere else.
    pub fn control(&self) -> isize {
        self.focused
            .lock()
            .ok()
            .and_then(|f| f.as_ref().map(|f| hash(&format!("{}{}", f.sender, f.path))))
            .unwrap_or(0)
    }

    /// The caret of the control with the focus: x, y, width, height, and whether that is
    /// on the screen (true) or inside its window (GTK 4 only gives the latter). Asked on a
    /// thread of its own and given 200 ms: a busy program must not hold the keys up.
    pub fn caret(&self) -> Option<Caret> {
        let f = self.focused.lock().ok()?.clone();
        if std::env::var_os("SNIPPETS_DEBUG").is_some() {
            super::log(&format!("AT-SPI focus: {f:?}"));
        }
        let f = f?;
        let conn = self.conn.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(caret_of(&conn, &f));
        });
        rx.recv_timeout(Duration::from_millis(200)).ok().flatten()
    }
}

/// A caret place: x, y, width, height; `screen` false when it is inside its window.
pub type Caret = ((i32, i32, i32, i32), bool);

fn caret_of(conn: &Connection, f: &Focused) -> Option<Caret> {
    let offset: i32 = get(conn, &f.sender, &f.path, "org.a11y.atspi.Text", "CaretOffset")?;
    if offset < 0 {
        return None;
    }
    // screen coordinates (0) where the program gives them, else window ones (1)
    let try_in = |o: i32, space: u32| -> Result<(i32, i32, i32, i32), bool> {
        let reply = conn
            .call_method(Some(f.sender.as_str()), f.path.as_str(), Some("org.a11y.atspi.Text"), "GetCharacterExtents", &(o, space))
            .map_err(|_| true)?;
        reply.body().deserialize().map_err(|_| false)
    };
    let screen = !matches!(try_in(offset.max(1) - 1, 0), Err(true));
    let space = if screen { 0 } else { 1 };
    let extents = |o: i32| try_in(o, space).ok();
    // at the end of the text there is no character at the caret: the one before it, its right edge
    let r = match extents(offset) {
        Some(r) if r.3 > 0 => r,
        _ if offset > 0 => {
            let (x, y, w, h) = extents(offset - 1)?;
            (x + w, y, 1, h)
        }
        _ => return None,
    };
    (r.3 > 0 && r.3 < 400 && (!screen || caret_ok(r))).then_some((r, screen))
}

/// A caret place that means something: a height, and not the corner of the screen
/// (what programs answer when they do not know).
pub fn caret_ok((x, y, _w, h): (i32, i32, i32, i32)) -> bool {
    h > 0 && h < 400 && x >= 0 && y >= 0 && !(x == 0 && y == 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn caret_places() {
        assert!(super::caret_ok((120, 300, 1, 18)));
        assert!(!super::caret_ok((0, 0, 1, 18)));
        assert!(!super::caret_ok((120, 300, 1, 0)));
        assert!(!super::caret_ok((-5, 300, 1, 18)));
    }
}
