//! Which window is in front, and which program owns it, where the desktop says.
//!
//! - X11 session: `_NET_ACTIVE_WINDOW`, its `_NET_WM_PID` and `WM_CLASS`.
//! - KDE Plasma on Wayland: a small KWin script tells Snippets over D-Bus each time a
//!   window comes to the front (KWin offers no other way to ask).
//! - Sway and Hyprland: their own sockets.
//! - GNOME on Wayland: not known (then every window counts as the same one, and the
//!   per-program settings cannot apply).

use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Active {
    /// Tells windows apart (0: unknown).
    pub id: isize,
    /// The program's file name ("konsole"), else its class.
    pub app: String,
    /// The window's class and instance names ("org.kde.konsole", "konsole").
    pub class: String,
    pub instance: String,
    pub pid: u32,
}

impl Active {
    /// Does any of its names match one of `list` (case ignored, ".exe" ignored)?
    pub fn is_one_of(&self, list: &[String]) -> bool {
        [&self.app, &self.class, &self.instance]
            .iter()
            .any(|n| crate::config::skips(list, n))
    }
}

pub fn exe_of(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

fn hash(s: &str) -> isize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    (h.finish() as isize) & isize::MAX
}

pub enum Focus {
    X11(Box<X11Focus>),
    /// Kept up to date by another thread (KWin, Sway, Hyprland).
    Told(Arc<Mutex<Active>>, &'static str),
    Unknown,
}

impl Focus {
    pub fn start() -> Focus {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        if !wayland {
            if let Some(x) = X11Focus::new() {
                return Focus::X11(Box::new(x));
            }
            return Focus::Unknown;
        }
        let shared = Arc::new(Mutex::new(Active::default()));
        if desktop.contains("kde") {
            match kwin::start(shared.clone()) {
                Ok(()) => return Focus::Told(shared, "KWin script"),
                Err(e) => super::log(&format!("focus: KWin script failed ({e})")),
            }
        }
        if std::env::var_os("SWAYSOCK").is_some() && sway::start(shared.clone()).is_ok() {
            return Focus::Told(shared, "Sway IPC");
        }
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() && hypr::start(shared.clone()).is_ok() {
            return Focus::Told(shared, "Hyprland IPC");
        }
        Focus::Unknown
    }

    pub fn how(&self) -> &'static str {
        match self {
            Focus::X11(_) => "X11",
            Focus::Told(_, how) => how,
            Focus::Unknown => "not known here",
        }
    }

    pub fn active(&mut self) -> Active {
        match self {
            Focus::X11(x) => x.active(),
            Focus::Told(a, _) => a.lock().map(|a| a.clone()).unwrap_or_default(),
            Focus::Unknown => Active::default(),
        }
    }
}

// ── X11 ──────────────────────────────────────────────────────────────────────────────

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

pub struct X11Focus {
    conn: RustConnection,
    root: Window,
    net_active: u32,
    net_pid: u32,
    last: Active,
}

impl X11Focus {
    fn new() -> Option<X11Focus> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots[screen].root;
        let atom = |n: &[u8]| conn.intern_atom(false, n).ok()?.reply().ok().map(|r| r.atom);
        let net_active = atom(b"_NET_ACTIVE_WINDOW")?;
        let net_pid = atom(b"_NET_WM_PID")?;
        Some(X11Focus { conn, root, net_active, net_pid, last: Active::default() })
    }

    fn prop32(&self, w: Window, atom: u32, kind: AtomEnum) -> Option<u32> {
        let r = self.conn.get_property(false, w, atom, kind, 0, 1).ok()?.reply().ok()?;
        let v = r.value32()?.next();
        v
    }

    fn active(&mut self) -> Active {
        let w = self.prop32(self.root, self.net_active, AtomEnum::WINDOW).unwrap_or(0);
        if w as isize == self.last.id && w != 0 {
            return self.last.clone();
        }
        let pid = if w == 0 { 0 } else { self.prop32(w, self.net_pid, AtomEnum::CARDINAL).unwrap_or(0) };
        let (instance, class) = if w == 0 {
            (String::new(), String::new())
        } else {
            self.conn
                .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| {
                    let mut parts = r.value.split(|b| *b == 0).map(|p| String::from_utf8_lossy(p).into_owned());
                    (parts.next().unwrap_or_default(), parts.next().unwrap_or_default())
                })
                .unwrap_or_default()
        };
        let exe = exe_of(pid);
        self.last = Active {
            id: w as isize,
            app: if exe.is_empty() { class.clone() } else { exe },
            class,
            instance,
            pid,
        };
        self.last.clone()
    }

    /// The front window's place on the screen: x, y, width, height.
    pub fn geometry(&self, w: Window) -> Option<(i32, i32, u32, u32)> {
        let g = self.conn.get_geometry(w).ok()?.reply().ok()?;
        let t = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?.reply().ok()?;
        Some((t.dst_x as i32, t.dst_y as i32, g.width as u32, g.height as u32))
    }
}

// ── KDE Plasma on Wayland ────────────────────────────────────────────────────────────

mod kwin {
    use super::*;

    const SCRIPT: &str = r#"// Snippets: tell it which window is in front (its class and process).
function report(w) {
    if (!w) {
        callDBus("org.snippets.Focus", "/Focus", "org.snippets.Focus", "Active", "", "", "", "0");
        return;
    }
    callDBus("org.snippets.Focus", "/Focus", "org.snippets.Focus", "Active",
             String(w.internalId), String(w.resourceClass), String(w.resourceName), String(w.pid));
}
if (workspace.windowActivated) {
    workspace.windowActivated.connect(report);
    report(workspace.activeWindow);
} else {
    workspace.clientActivated.connect(report);
    report(workspace.activeClient);
}
"#;
    const PLUGIN: &str = "snippets-focus";

    struct Service(Arc<Mutex<Active>>);

    #[zbus::interface(name = "org.snippets.Focus")]
    impl Service {
        #[zbus(name = "Active")]
        fn active(&self, id: String, class: String, instance: String, pid: String) {
            let pid: u32 = pid.trim().parse().unwrap_or(0);
            let exe = exe_of(pid);
            let a = Active {
                id: if id.is_empty() { 0 } else { hash(&id) },
                app: if exe.is_empty() { class.clone() } else { exe },
                class,
                instance,
                pid,
            };
            if let Ok(mut s) = self.0.lock() {
                *s = a;
            }
        }
    }

    pub fn start(shared: Arc<Mutex<Active>>) -> Result<(), String> {
        let e = |e: zbus::Error| e.to_string();
        let conn = zbus::blocking::connection::Builder::session()
            .map_err(e)?
            .name("org.snippets.Focus")
            .map_err(e)?
            .serve_at("/Focus", Service(shared))
            .map_err(e)?
            .build()
            .map_err(e)?;
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let path = std::path::Path::new(&dir).join("snippets-kwin-focus.js");
        std::fs::write(&path, SCRIPT).map_err(|e| e.to_string())?;
        let scripting = zbus::blocking::Proxy::new(&conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting")
            .map_err(e)?;
        let _: Result<bool, _> = scripting.call("unloadScript", &(PLUGIN,));
        let id: i32 = scripting
            .call("loadScript", &(path.to_string_lossy().as_ref(), PLUGIN))
            .map_err(e)?;
        if id < 0 {
            return Err("KWin refused the script".into());
        }
        let mut ran = false;
        for p in [format!("/Scripting/Script{id}"), format!("/{id}")] {
            if let Ok(script) = zbus::blocking::Proxy::new(&conn, "org.kde.KWin", p.as_str(), "org.kde.kwin.Script") {
                if script.call::<_, _, ()>("run", &()).is_ok() {
                    ran = true;
                    break;
                }
            }
        }
        if !ran {
            scripting.call::<_, _, ()>("start", &()).map_err(e)?;
        }
        // the connection serves the calls on its own thread; keep it for the whole run
        std::mem::forget(conn);
        Ok(())
    }
}

// ── Sway ─────────────────────────────────────────────────────────────────────────────

mod sway {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    fn msg(kind: u32, payload: &[u8]) -> Vec<u8> {
        let mut m = b"i3-ipc".to_vec();
        m.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
        m.extend_from_slice(&kind.to_ne_bytes());
        m.extend_from_slice(payload);
        m
    }

    fn read(s: &mut UnixStream) -> Option<(u32, Vec<u8>)> {
        let mut head = [0u8; 14];
        s.read_exact(&mut head).ok()?;
        let len = u32::from_ne_bytes([head[6], head[7], head[8], head[9]]) as usize;
        let kind = u32::from_ne_bytes([head[10], head[11], head[12], head[13]]);
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).ok()?;
        Some((kind, body))
    }

    pub fn start(shared: Arc<Mutex<Active>>) -> Result<(), String> {
        let path = std::env::var("SWAYSOCK").map_err(|e| e.to_string())?;
        let mut s = UnixStream::connect(path).map_err(|e| e.to_string())?;
        s.write_all(&msg(2, br#"["window"]"#)).map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            while let Some((kind, body)) = read(&mut s) {
                if kind != 0x8000_0003 {
                    continue;
                }
                let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else { continue };
                if v["change"] != "focus" {
                    continue;
                }
                let c = &v["container"];
                let pid = c["pid"].as_u64().unwrap_or(0) as u32;
                let class = c["app_id"]
                    .as_str()
                    .or(c["window_properties"]["class"].as_str())
                    .unwrap_or("")
                    .to_string();
                let exe = exe_of(pid);
                if let Ok(mut a) = shared.lock() {
                    *a = Active {
                        id: c["id"].as_i64().unwrap_or(0) as isize,
                        app: if exe.is_empty() { class.clone() } else { exe },
                        instance: c["window_properties"]["instance"].as_str().unwrap_or("").to_string(),
                        class,
                        pid,
                    };
                }
            }
        });
        Ok(())
    }
}

// ── Hyprland ─────────────────────────────────────────────────────────────────────────

mod hypr {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    fn dir() -> Option<PathBuf> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        [PathBuf::from(runtime).join("hypr").join(&sig), PathBuf::from("/tmp/hypr").join(&sig)]
            .into_iter()
            .find(|d| d.join(".socket2.sock").exists())
    }

    fn ask(dir: &std::path::Path) -> Option<serde_json::Value> {
        let mut s = UnixStream::connect(dir.join(".socket.sock")).ok()?;
        s.write_all(b"j/activewindow").ok()?;
        let mut out = Vec::new();
        s.read_to_end(&mut out).ok()?;
        serde_json::from_slice(&out).ok()
    }

    pub fn start(shared: Arc<Mutex<Active>>) -> Result<(), String> {
        let dir = dir().ok_or("no Hyprland socket")?;
        let s = UnixStream::connect(dir.join(".socket2.sock")).map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { return };
                if !line.starts_with("activewindowv2>>") {
                    continue;
                }
                let v = ask(&dir).unwrap_or_default();
                let pid = v["pid"].as_u64().unwrap_or(0) as u32;
                let class = v["class"].as_str().unwrap_or("").to_string();
                let exe = exe_of(pid);
                if let Ok(mut a) = shared.lock() {
                    *a = Active {
                        id: hash(v["address"].as_str().unwrap_or("")),
                        app: if exe.is_empty() { class.clone() } else { exe },
                        instance: v["initialClass"].as_str().unwrap_or("").to_string(),
                        class,
                        pid,
                    };
                }
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_name_matches() {
        let a = Active {
            id: 1,
            app: "konsole".into(),
            class: "org.kde.konsole".into(),
            instance: "konsole".into(),
            pid: 0,
        };
        assert!(a.is_one_of(&["org.kde.konsole".into()]));
        assert!(a.is_one_of(&["Konsole".into()]));
        assert!(!a.is_one_of(&["kate".into()]));
        assert!(!Active::default().is_one_of(&["".into()]));
    }
}
