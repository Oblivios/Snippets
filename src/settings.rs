//! The settings page: a small web page served by Snippets itself, on this computer only.
//!
//! `snippets settings` (and "Settings..." in the tray, which starts that same command) runs
//! a separate process: an HTTP server on 127.0.0.1 and a free port, opened in the default
//! browser. It stops after 10 minutes without a request, so the always-running Snippets
//! carries none of it. A second "Settings..." while one is up opens the same page again.
//!
//! Nobody else may use it. Every address carries a random token (`/<token>/...`); the Host
//! header must name 127.0.0.1 or localhost on our port (a web page cannot reach us through a
//! name it controls); a request that says where it comes from (Origin, Sec-Fetch-Site) must
//! come from the page itself; a write must say so (Origin present, JSON body), which a form
//! on another site cannot. The page itself may not be framed.
//!
//! Every save keeps the bytes it replaced in `history/` beside the settings file, so Undo is
//! a file move and never a guess; Redo is the same move the other way (`redo/`).

use crate::config;
use crate::engine::Engine;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAGE_HTML: &str = include_str!("settings/index.html");
const PAGE_CSS: &str = include_str!("settings/page.css");
const PAGE_JS: &str = include_str!("settings/page.js");

/// How long the server waits for a request before it stops.
const IDLE: Duration = Duration::from_secs(10 * 60);
/// Saved versions kept for Undo.
const KEEP: usize = 100;
/// The largest body a request may carry.
const MAX_BODY: u64 = 4 << 20;
/// What the page may remember about its own layout: key, lowest, highest (pixels).
const UI_SIZES: &[(&str, i64, i64)] = &[("trigger_col", 120, 640)];
/// Where the server that is up says how to reach it (beside the settings file).
const SERVER_FILE: &str = "page-server.json";

// ── the settings file and its history ───────────────────────────────────────────

#[derive(Debug, PartialEq)]
pub enum Fail {
    /// The request asks for something wrong (400).
    Bad(String),
    /// The file changed since the page read it (409).
    Stale(String),
    /// The disk said no (500).
    Io(String),
}

impl Fail {
    fn code(&self) -> u16 {
        match self {
            Fail::Bad(_) => 400,
            Fail::Stale(_) => 409,
            Fail::Io(_) => 500,
        }
    }
    fn body(&self) -> Value {
        match self {
            Fail::Bad(e) | Fail::Io(e) => json!({"ok": false, "error": e}),
            Fail::Stale(e) => json!({"ok": false, "error": e, "stale": true}),
        }
    }
}

fn io(e: std::io::Error) -> Fail {
    Fail::Io(e.to_string())
}

pub struct Store {
    pub path: PathBuf,
    dir: PathBuf,
}

/// A short fingerprint of the file's bytes. Equal bytes, equal revision; "" for no file.
pub fn revision(bytes: Option<&[u8]>) -> String {
    let Some(b) = bytes else { return String::new() };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}-{}", b.len())
}

/// `YYYYMMDDTHHMMSSffffffZ` for a time in microseconds since 1970, in UTC.
pub fn utc_stamp(micros: u64) -> String {
    let secs = micros / 1_000_000;
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // Days since 1970-01-01 to a civil date (the proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}{:06}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60,
        micros % 1_000_000
    )
}

fn json_file(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    v.is_object().then_some(v)
}

impl Store {
    pub fn new(path: &Path) -> Store {
        let dir = path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Store {
            path: path.to_path_buf(),
            dir,
        }
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(&self.path).ok()
    }

    fn stack(&self, name: &str) -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(self.dir.join(name)) else {
            return Vec::new();
        };
        let mut v: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        v.sort();
        v
    }

    /// One more file on a stack, named so that sorting by name is sorting by time: the UTC
    /// time to the microsecond, `20261205T154200123456Z.json`.
    fn push(&self, name: &str, data: &[u8]) -> Result<(), Fail> {
        let stack = self.stack(name);
        let micros = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);
        let mut stamp = utc_stamp(micros);
        if let Some(last) = stack.last().and_then(|p| p.file_stem()?.to_str().map(String::from)) {
            if last >= stamp {
                // A clock that stepped back, or two saves in one tick: still after the last.
                stamp = format!("{}1Z", last.trim_end_matches('Z'));
            }
        }
        config::write_atomic(&self.dir.join(name).join(format!("{stamp}.json")), data)
            .map_err(io)?;
        let stack = self.stack(name);
        if stack.len() > KEEP {
            for old in &stack[..stack.len() - KEEP] {
                let _ = std::fs::remove_file(old);
            }
        }
        Ok(())
    }

    fn clear(&self, name: &str) {
        for p in self.stack(name) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// What the page shows: the file, whether Undo and Redo can go anywhere, the counts.
    pub fn view(&self) -> Value {
        let data = self.bytes();
        let mut out = json!({
            "ok": true,
            "path": self.path.to_string_lossy(),
            "revision": revision(data.as_deref()),
            "can_undo": !self.stack("history").is_empty(),
            "can_redo": !self.stack("redo").is_empty(),
            "stats": self.stats(),
            "state": self.state(),
            "ui": self.ui(),
            "platform": std::env::consts::OS,
        });
        #[cfg(target_os = "linux")]
        {
            out["layout_found"] = json!(crate::linux::desktop_layout());
        }
        let raw = data
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned());
        match raw.as_deref().map(config::parse) {
            None => out["config"] = json!(config::Config::default()),
            Some(Ok(c)) => out["config"] = json!(c),
            Some(Err(e)) => {
                // Shown as it is, so the page can still offer a way out: saving replaces it.
                let loose = raw
                    .as_deref()
                    .and_then(|r| serde_json::from_str::<config::Config>(r.trim_start_matches('\u{feff}')).ok());
                out["config"] = json!(loose.unwrap_or_default());
                out["unreadable"] = json!(format!("The settings file has a problem: {e}."));
            }
        }
        out
    }

    pub fn save(&self, body: &Value) -> Result<Value, Fail> {
        let given = body
            .get("config")
            .filter(|c| c.is_object())
            .ok_or_else(|| Fail::Bad("config is missing".into()))?;
        let cfg = config::parse(&given.to_string()).map_err(Fail::Bad)?;
        config::check_for_save(&cfg).map_err(Fail::Bad)?;
        let new = config::to_file_text(&cfg).into_bytes();
        let old = self.bytes();
        if body.get("revision").and_then(Value::as_str) != Some(&revision(old.as_deref())) {
            return Err(Fail::Stale(
                "The file changed since this page read it. Reload, then save again.".into(),
            ));
        }
        if old.as_deref() == Some(&new[..]) {
            return Ok(self.view());
        }
        if let Some(old) = &old {
            self.push("history", old)?;
        }
        self.clear("redo");
        config::write_atomic(&self.path, &new).map_err(io)?;
        Ok(self.view())
    }

    fn step(&self, take: &str, give: &str) -> Result<Value, Fail> {
        let stack = self.stack(take);
        let Some(top) = stack.last() else {
            return Err(Fail::Bad(if take == "history" {
                "Nothing to undo.".into()
            } else {
                "Nothing to redo.".into()
            }));
        };
        let back = std::fs::read(top).map_err(io)?;
        if let Some(now) = self.bytes() {
            self.push(give, &now)?;
        }
        config::write_atomic(&self.path, &back).map_err(io)?;
        let _ = std::fs::remove_file(top);
        Ok(self.view())
    }

    pub fn undo(&self) -> Result<Value, Fail> {
        self.step("history", "redo")
    }

    pub fn redo(&self) -> Result<Value, Fail> {
        self.step("redo", "history")
    }

    /// "Try it": what Snippets would do with this text, on the saved file. The same engine
    /// the running Snippets uses, so the page and the typing cannot disagree.
    pub fn resolve(&self, typed: &str) -> Value {
        let typed: String = typed.chars().take(400).collect();
        match config::load(&self.path) {
            Ok(c) => {
                let mut v = Engine::new(c).resolve(&typed);
                v["ok"] = json!(true);
                v
            }
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub fn stats(&self) -> Value {
        json_file(&self.dir.join("stats.json")).unwrap_or_else(|| json!({"uses": {}, "total": 0}))
    }

    /// Is Snippets running on this file, paused, stopped from the tray.
    pub fn state(&self) -> Value {
        let s = json_file(&self.dir.join("state.json")).unwrap_or_else(|| json!({}));
        let same_file = s["config"]
            .as_str()
            .is_some_and(|c| same_path(Path::new(c), &self.path));
        let running = same_file && s["running"].as_bool() == Some(true) && instance_running();
        json!({
            "running": running,
            "paused": running && s["paused"].as_bool() == Some(true),
            "started": if running { s["started"].clone() } else { Value::Null },
            "stopped": self.dir.join("stopped").is_file(),
            "config_ok": if running { s["config_ok"].clone() } else { Value::Null },
            "config_error": if running { s["config_error"].clone() } else { Value::Null },
            "version": env!("CARGO_PKG_VERSION"),
        })
    }

    fn ui(&self) -> Value {
        json_file(&self.dir.join("page.json")).unwrap_or_else(|| json!({}))
    }

    /// Remember a width dragged on the page. Kept apart from the settings: it is about the
    /// page, and it must not make an Undo step.
    pub fn set_ui(&self, body: &Value) -> Result<Value, Fail> {
        let mut ui = self.ui();
        let mut any = false;
        for (key, low, high) in UI_SIZES {
            if let Some(v) = body.get(*key) {
                let n = v
                    .as_f64()
                    .ok_or_else(|| Fail::Bad(format!("{key} must be a number")))?;
                ui[*key] = json!((n.round() as i64).clamp(*low, *high));
                any = true;
            }
        }
        if !any {
            return Err(Fail::Bad("nothing to remember".into()));
        }
        config::write_atomic(
            &self.dir.join("page.json"),
            serde_json::to_string_pretty(&ui).unwrap_or_default().as_bytes(),
        )
        .map_err(io)?;
        Ok(json!({"ok": true, "ui": ui}))
    }

    /// The list as Snippets draws it, as PNG bytes. Drawn by the program itself (`--shot`)
    /// in a child process, kept in `.cache` by file revision and query.
    pub fn list_png(&self, query: &str) -> Option<Vec<u8>> {
        let exe = std::env::current_exe().ok()?;
        let query: String = query.chars().take(80).collect();
        let exe_time = std::fs::metadata(&exe)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let key = revision(Some(
            format!("{exe_time}\0{}\0{query}", revision(self.bytes().as_deref())).as_bytes(),
        ));
        let cache = self.dir.join(".cache");
        let png = cache.join(format!("{key}.png"));
        if !png.is_file() {
            std::fs::create_dir_all(&cache).ok()?;
            let tmp = cache.join(format!("{key}.part.png"));
            let ok = std::process::Command::new(&exe)
                .arg("--config")
                .arg(&self.path)
                .args(["--shot", "list", "--query", &query, "--out"])
                .arg(&tmp)
                .status()
                .is_ok_and(|s| s.success());
            if !ok || std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) < 100 {
                let _ = std::fs::remove_file(&tmp);
                return None;
            }
            std::fs::rename(&tmp, &png).ok()?;
            let mut old: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(&cache)
                .ok()?
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
                .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), e.path()))
                .collect();
            old.sort();
            for (_, p) in old.iter().take(old.len().saturating_sub(40)) {
                let _ = std::fs::remove_file(p);
            }
        }
        std::fs::read(png).ok()
    }

    /// Start Snippets on this file (it was quit from the tray, or never started).
    pub fn start(&self) -> Value {
        let spawned = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .arg("--config")
                .arg(&self.path)
                .arg("--start")
                .spawn()
        });
        if let Err(e) = spawned {
            return json!({"ok": false, "error": format!("could not start Snippets: {e}")});
        }
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            if self.state()["running"] == json!(true) {
                break;
            }
        }
        let state = self.state();
        if state["running"] == json!(true) {
            json!({"ok": true, "state": state})
        } else {
            json!({"ok": false, "state": state,
                   "error": "Snippets did not start. Another copy may be running on another settings file."})
        }
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

/// Is a Snippets running at all (one per session: the running copy holds a named mutex).
#[cfg(windows)]
fn instance_running() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        match OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE,
            false,
            w!("Local\\SnippetsToolSingleInstance"),
        ) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(target_os = "linux")]
fn instance_running() -> bool {
    crate::linux::instance_running()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn instance_running() -> bool {
    true
}

// ── who may ask ──────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Allowed: the path after the token (no leading slash), and the query.
    Pass(String, String),
    /// `/<token>` without its slash: send the browser to `/<token>/`.
    Slash,
    Forbidden,
    NotFound,
}

pub struct Gate {
    pub token: String,
    pub port: u16,
}

/// Compare without stopping at the first difference, so the time taken says nothing.
fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Fields of a request the gate looks at. Header values as sent, None when absent.
#[derive(Default)]
pub struct Ask<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub fetch_site: Option<&'a str>,
    pub content_type: Option<&'a str>,
}

impl Gate {
    pub fn new(port: u16) -> Gate {
        let mut b = [0u8; 16];
        if getrandom::getrandom(&mut b).is_err() {
            // No system randomness: refuse to serve rather than serve with a guessable token.
            panic!("no system randomness");
        }
        Gate {
            token: b.iter().fold(String::new(), |mut t, x| {
                let _ = write!(t, "{x:02x}");
                t
            }),
            port,
        }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/{}/", self.port, self.token)
    }

    fn hosts(&self) -> [String; 2] {
        [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
        ]
    }

    pub fn check(&self, r: &Ask) -> Verdict {
        let host_ok = r
            .host
            .is_some_and(|h| self.hosts().iter().any(|x| x.eq_ignore_ascii_case(h.trim())));
        if !host_ok {
            return Verdict::Forbidden;
        }
        if let Some(o) = r.origin {
            let ok = self
                .hosts()
                .iter()
                .any(|x| o.trim().eq_ignore_ascii_case(&format!("http://{x}")));
            if !ok {
                return Verdict::Forbidden;
            }
        }
        if let Some(s) = r.fetch_site {
            if !matches!(s.trim(), "same-origin" | "none") {
                return Verdict::Forbidden;
            }
        }
        match r.method {
            "GET" | "HEAD" => {}
            "POST" => {
                let json = r
                    .content_type
                    .is_some_and(|c| c.trim().to_ascii_lowercase().starts_with("application/json"));
                if r.origin.is_none() || !json {
                    return Verdict::Forbidden;
                }
            }
            _ => return Verdict::Forbidden,
        }
        let (path, query) = r.url.split_once('?').unwrap_or((r.url, ""));
        let Some(rest) = path.strip_prefix('/') else {
            return Verdict::NotFound;
        };
        let (first, after) = match rest.split_once('/') {
            Some((f, a)) => (f, Some(a)),
            None => (rest, None),
        };
        if !same_secret(first, &self.token) {
            return Verdict::NotFound;
        }
        match after {
            None => Verdict::Slash,
            Some(a) => Verdict::Pass(a.to_string(), query.to_string()),
        }
    }
}

/// One value from a query string, percent-decoded.
pub fn query_value(query: &str, name: &str) -> String {
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == name {
            return decode(v);
        }
    }
    String::new()
}

fn decode(s: &str) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ── the server ───────────────────────────────────────────────────────────────────

struct Reply {
    code: u16,
    kind: &'static str,
    body: Vec<u8>,
    location: Option<String>,
}

fn reply_json(code: u16, v: &Value) -> Reply {
    Reply {
        code,
        kind: "application/json; charset=utf-8",
        body: v.to_string().into_bytes(),
        location: None,
    }
}

fn reply_text(code: u16, text: &str) -> Reply {
    Reply {
        code,
        kind: "text/plain; charset=utf-8",
        body: text.as_bytes().to_vec(),
        location: None,
    }
}

fn result(r: Result<Value, Fail>) -> Reply {
    match r {
        Ok(v) => reply_json(200, &v),
        Err(f) => reply_json(f.code(), &f.body()),
    }
}

/// Answer one allowed request. `body` is the request body for POST.
fn route(store: &Store, method: &str, path: &str, query: &str, body: &[u8]) -> Reply {
    let asset = |kind: &'static str, text: &str| Reply {
        code: 200,
        kind,
        body: text.as_bytes().to_vec(),
        location: None,
    };
    if method != "POST" {
        return match path {
            "" | "index.html" => asset("text/html; charset=utf-8", PAGE_HTML),
            "page.css" => asset("text/css; charset=utf-8", PAGE_CSS),
            "page.js" => asset("text/javascript; charset=utf-8", PAGE_JS),
            "api/ping" => reply_json(200, &json!({"ok": true})),
            "api/config" => reply_json(200, &store.view()),
            "api/state" => reply_json(
                200,
                &json!({"ok": true, "state": store.state(), "stats": store.stats()}),
            ),
            "api/resolve" => reply_json(200, &store.resolve(&query_value(query, "typed"))),
            "api/list.png" => match store.list_png(&query_value(query, "q")) {
                Some(png) => Reply {
                    code: 200,
                    kind: "image/png",
                    body: png,
                    location: None,
                },
                None => reply_json(404, &json!({"ok": false, "error": "no picture"})),
            },
            _ => reply_json(404, &json!({"ok": false, "error": "not found"})),
        };
    }
    let data: Value = match serde_json::from_slice::<Value>(body) {
        Ok(v) if v.is_object() => v,
        _ => return reply_json(400, &json!({"ok": false, "error": "the body must be a JSON object"})),
    };
    match path {
        "api/save" => result(store.save(&data)),
        "api/undo" => result(store.undo()),
        "api/redo" => result(store.redo()),
        "api/ui" => result(store.set_ui(&data)),
        "api/start" => reply_json(200, &store.start()),
        _ => reply_json(404, &json!({"ok": false, "error": "not found"})),
    }
}

fn header<'a>(req: &'a tiny_http::Request, name: &str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn handle(gate: &Gate, store: &Store, mut req: tiny_http::Request) {
    let method = req.method().as_str().to_ascii_uppercase();
    let url = req.url().to_string();
    let verdict = gate.check(&Ask {
        method: &method,
        url: &url,
        host: header(&req, "Host"),
        origin: header(&req, "Origin"),
        fetch_site: header(&req, "Sec-Fetch-Site"),
        content_type: header(&req, "Content-Type"),
    });
    let reply = match verdict {
        Verdict::Forbidden => reply_text(403, "Forbidden."),
        Verdict::NotFound => reply_text(
            404,
            "Not here. Open the settings from the Snippets tray menu, or run: snippets settings",
        ),
        Verdict::Slash => Reply {
            code: 308,
            kind: "text/plain; charset=utf-8",
            body: Vec::new(),
            location: Some(format!("/{}/", gate.token)),
        },
        Verdict::Pass(path, query) => {
            let mut body = Vec::new();
            if method == "POST" {
                let _ = req.as_reader().take(MAX_BODY).read_to_end(&mut body);
            }
            route(store, &method, &path, &query, &body)
        }
    };
    let h = |k: &str, v: &str| tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap();
    let mut resp = tiny_http::Response::from_data(reply.body)
        .with_status_code(reply.code)
        .with_header(h("Content-Type", reply.kind))
        // The picture's address carries the file's revision, so a short life is safe and
        // spares redrawing it on every repaint of the page.
        .with_header(h(
            "Cache-Control",
            if reply.kind == "image/png" { "private, max-age=300" } else { "no-store" },
        ))
        .with_header(h("X-Content-Type-Options", "nosniff"))
        .with_header(h("X-Frame-Options", "DENY"))
        .with_header(h("Referrer-Policy", "no-referrer"))
        .with_header(h("Cross-Origin-Resource-Policy", "same-origin"))
        .with_header(h(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; \
             frame-ancestors 'none'",
        ));
    if let Some(loc) = reply.location {
        resp = resp.with_header(h("Location", &loc));
    }
    let _ = req.respond(resp);
}

/// Is a page server for this settings file already up? Its address, if it answers.
fn running_page(dir: &Path) -> Option<String> {
    use std::io::Write;
    let v = json_file(&dir.join(SERVER_FILE))?;
    let port = v["port"].as_u64()? as u16;
    let token = v["token"].as_str()?;
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        s,
        "GET /{token}/api/ping HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut head = [0u8; 12];
    s.read_exact(&mut head).ok()?;
    head.ends_with(b"200")
        .then(|| format!("http://127.0.0.1:{port}/{token}/"))
}

/// Open an address in the default browser.
pub fn open_browser(url: &str) {
    #[cfg(windows)]
    unsafe {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// "Settings..." in the tray: the page runs in a process of its own, so the always-running
/// Snippets stays as small as it is.
pub fn open_from_tray(config_path: &Path) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .arg("--config")
            .arg(config_path)
            .arg("settings")
            .spawn();
    }
}

/// `snippets settings`: open the page, serving it until it has been idle for 10 minutes.
/// `say` is told the address (the terminal prints it). With `browser` false the page is
/// served but not opened (`--no-browser`: open the printed address yourself).
pub fn serve(config_path: &Path, browser: bool, say: &dyn Fn(&str)) -> Result<(), String> {
    let store = Store::new(config_path);
    if let Some(url) = running_page(&store.dir) {
        say(&url);
        if browser {
            open_browser(&url);
        }
        return Ok(());
    }
    let server = tiny_http::Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .ok_or("no port")?;
    let gate = Gate::new(port);
    let url = gate.url();
    let note = store.dir.join(SERVER_FILE);
    let _ = std::fs::create_dir_all(&store.dir);
    let _ = config::write_atomic(
        &note,
        json!({"port": port, "token": gate.token, "pid": std::process::id()})
            .to_string()
            .as_bytes(),
    );
    say(&url);
    if browser {
        open_browser(&url);
    }
    let mut last = Instant::now();
    while last.elapsed() < IDLE {
        let wait = IDLE.saturating_sub(last.elapsed()).max(Duration::from_millis(50));
        match server.recv_timeout(wait) {
            Ok(Some(req)) => {
                last = Instant::now();
                handle(&gate, &store, req);
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
    // Leave the note only if it is still ours (another page may have started since).
    if json_file(&note).is_some_and(|v| v["token"] == json!(gate.token)) {
        let _ = std::fs::remove_file(&note);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_dir;

    fn store(tag: &str) -> (PathBuf, Store) {
        let dir = temp_dir(tag);
        let path = dir.join("snippets.json");
        config::ensure_starter(&path).unwrap();
        let s = Store::new(&path);
        (dir, s)
    }

    fn edited(view: &Value, f: impl Fn(&mut Value)) -> Value {
        let mut c = view["config"].clone();
        f(&mut c);
        json!({"config": c, "revision": view["revision"]})
    }

    #[test]
    fn save_validates() {
        let (dir, s) = store("save");
        let v = s.view();
        assert_eq!(v["config"]["snippets"].as_array().unwrap().len(), 3);
        let before = std::fs::read(&s.path).unwrap();
        // A trigger used twice, a trigger with a space, no text, a wait out of range,
        // something that is not a config: none of them reaches the disk.
        for bad in [
            edited(&v, |c| c["snippets"][1]["triggers"] = json!([".ty"])),
            edited(&v, |c| c["snippets"][0]["triggers"] = json!([".t y"])),
            edited(&v, |c| c["snippets"][0]["text"] = json!("")),
            edited(&v, |c| c["settings"]["prefix_wait_ms"] = json!(9000)),
            edited(&v, |c| c["settings"]["expand"] = json!("later")),
            json!({"config": "x", "revision": v["revision"]}),
        ] {
            assert!(matches!(s.save(&bad), Err(Fail::Bad(_))), "{bad}");
        }
        assert_eq!(std::fs::read(&s.path).unwrap(), before);
        assert!(!s.view()["can_undo"].as_bool().unwrap());
        // A good one does, and keeps the old bytes for Undo.
        let out = s
            .save(&edited(&v, |c| c["snippets"][0]["text"] = json!("Thanks!")))
            .unwrap();
        assert_eq!(out["config"]["snippets"][0]["text"], "Thanks!");
        assert!(out["can_undo"].as_bool().unwrap());
        assert_eq!(config::load(&s.path).unwrap().snippets[0].text, "Thanks!");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skip_apps_on_the_page() {
        let (dir, s) = store("skip");
        // An old file without the key: the page shows the default list.
        std::fs::write(&s.path, r#"{"version":1,"snippets":[{"triggers":[".ty"],"text":"x"}]}"#).unwrap();
        let v = s.view();
        assert_eq!(v["config"]["settings"]["skip_apps"], json!(config::SKIP_APPS));
        // A list saved from the page is what the file holds; an empty one stays empty.
        s.save(&edited(&v, |c| c["settings"]["skip_apps"] = json!(["Code.exe"]))).unwrap();
        assert_eq!(config::load(&s.path).unwrap().settings.skip_apps, vec!["Code.exe"]);
        s.save(&edited(&s.view(), |c| c["settings"]["skip_apps"] = json!([]))).unwrap();
        assert!(config::load(&s.path).unwrap().settings.skip_apps.is_empty());
        let bad = edited(&s.view(), |c| c["settings"]["skip_apps"] = json!([""]));
        assert!(matches!(s.save(&bad), Err(Fail::Bad(_))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_save_refused() {
        let (dir, s) = store("stale");
        let v = s.view();
        // Someone edits the file by hand after the page read it.
        let mut c = config::load(&s.path).unwrap();
        c.snippets[0].text = "by hand".into();
        std::fs::write(&s.path, config::to_file_text(&c)).unwrap();
        let r = s.save(&edited(&v, |c| c["snippets"][0]["text"] = json!("from the page")));
        assert!(matches!(r, Err(Fail::Stale(_))));
        assert_eq!(config::load(&s.path).unwrap().snippets[0].text, "by hand");
        // Read again, then the save goes through.
        let v = s.view();
        assert_eq!(v["config"]["snippets"][0]["text"], "by hand");
        s.save(&edited(&v, |c| c["snippets"][0]["text"] = json!("from the page")))
            .unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn undo_redo() {
        let (dir, s) = store("undo");
        let text = |s: &Store| config::load(&s.path).unwrap().snippets[0].text.clone();
        let first = text(&s);
        assert!(matches!(s.undo(), Err(Fail::Bad(_))));
        assert!(matches!(s.redo(), Err(Fail::Bad(_))));
        s.save(&edited(&s.view(), |c| c["snippets"][0]["text"] = json!("two"))).unwrap();
        s.save(&edited(&s.view(), |c| c["snippets"][0]["text"] = json!("three"))).unwrap();
        assert_eq!(text(&s), "three");
        let v = s.undo().unwrap();
        assert_eq!(text(&s), "two");
        assert!(v["can_undo"].as_bool().unwrap() && v["can_redo"].as_bool().unwrap());
        s.undo().unwrap();
        assert_eq!(text(&s), first);
        assert!(matches!(s.undo(), Err(Fail::Bad(_))));
        s.redo().unwrap();
        assert_eq!(text(&s), "two");
        s.redo().unwrap();
        assert_eq!(text(&s), "three");
        assert!(!s.view()["can_redo"].as_bool().unwrap());
        // A new save after an Undo drops what Redo could have brought back.
        s.undo().unwrap();
        s.save(&edited(&s.view(), |c| c["snippets"][0]["text"] = json!("four"))).unwrap();
        assert!(!s.view()["can_redo"].as_bool().unwrap());
        // The history is in history/ beside the file, one file per saved version.
        assert_eq!(s.stack("history").len(), 2);
        assert!(dir.join("history").is_dir());
        // Saving the same thing again is not a new step.
        s.save(&s.view()).unwrap();
        assert_eq!(s.stack("history").len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stamps() {
        assert_eq!(utc_stamp(0), "19700101T000000000000Z");
        // 2026-12-05 15:42:00.123456 UTC
        assert_eq!(utc_stamp(1_796_485_320_123_456), "20261205T154200123456Z");
        assert_eq!(utc_stamp(951_782_400_000_001), "20000229T000000000001Z");
        // Two saves in the same microsecond still sort in order.
        let (dir, s) = store("stamps");
        for n in 0..5 {
            s.push("history", format!("{n}").as_bytes()).unwrap();
        }
        let st = s.stack("history");
        let got: Vec<String> = st.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
        assert_eq!(got, ["0", "1", "2", "3", "4"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn history_is_capped() {
        let (dir, s) = store("cap");
        for n in 0..KEEP + 5 {
            s.push("history", format!("{n}").as_bytes()).unwrap();
        }
        let st = s.stack("history");
        assert_eq!(st.len(), KEEP);
        assert_eq!(std::fs::read_to_string(st.last().unwrap()).unwrap(), format!("{}", KEEP + 4));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn try_it() {
        let (dir, s) = store("try");
        let r = s.resolve(".ty");
        assert_eq!(r["ok"], true);
        assert_eq!(r["expand"]["how"], "exact");
        assert_eq!(r["expand"]["id"], "ty");
        let r = s.resolve("Thank you for");
        assert_eq!(r["complete"], json!(["ty"]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ui_width() {
        let (dir, s) = store("ui");
        assert_eq!(s.set_ui(&json!({"trigger_col": 9999})).unwrap()["ui"]["trigger_col"], 640);
        assert_eq!(s.view()["ui"]["trigger_col"], 640);
        assert!(s.set_ui(&json!({"other": 1})).is_err());
        assert!(s.set_ui(&json!({"trigger_col": "wide"})).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn gate() -> Gate {
        Gate {
            token: "0123456789abcdef0123456789abcdef".into(),
            port: 50123,
        }
    }

    fn get(url: &str) -> Ask<'_> {
        Ask {
            method: "GET",
            url,
            host: Some("127.0.0.1:50123"),
            ..Default::default()
        }
    }

    const T: &str = "/0123456789abcdef0123456789abcdef";

    #[test]
    fn token_check() {
        let g = gate();
        let page = format!("{T}/");
        assert_eq!(g.check(&get(&page)), Verdict::Pass(String::new(), String::new()));
        let api = format!("{T}/api/resolve?typed=.ty");
        assert_eq!(
            g.check(&get(&api)),
            Verdict::Pass("api/resolve".into(), "typed=.ty".into())
        );
        assert_eq!(g.check(&get(T)), Verdict::Slash);
        for bad in [
            "/",
            "/api/config",
            "/0123456789abcdef0123456789abcdee/api/config",
            "/0123456789abcdef0123456789abcde/api/config",
            "/0123456789abcdef0123456789abcdef0/api/config",
            "/../0123456789abcdef0123456789abcdef/",
        ] {
            assert_eq!(g.check(&get(bad)), Verdict::NotFound, "{bad}");
        }
        // Fresh tokens are 32 hex characters and differ.
        let (a, b) = (Gate::new(1), Gate::new(1));
        assert_eq!(a.token.len(), 32);
        assert_ne!(a.token, b.token);
    }

    #[test]
    fn host_and_origin_check() {
        let g = gate();
        let url = format!("{T}/api/config");
        let ok = |a: Ask| matches!(g.check(&a), Verdict::Pass(..));
        assert!(ok(get(&url)));
        assert!(ok(Ask { host: Some("localhost:50123"), ..get(&url) }));
        // Another name pointing at us (DNS rebinding), another port, no Host at all.
        assert!(!ok(Ask { host: Some("evil.example:50123"), ..get(&url) }));
        assert!(!ok(Ask { host: Some("127.0.0.1:80"), ..get(&url) }));
        assert!(!ok(Ask { host: None, ..get(&url) }));
        // A page on another site, or a sandboxed one.
        assert!(!ok(Ask { origin: Some("https://evil.example"), ..get(&url) }));
        assert!(!ok(Ask { origin: Some("http://127.0.0.1:50124"), ..get(&url) }));
        assert!(!ok(Ask { origin: Some("null"), ..get(&url) }));
        assert!(ok(Ask { origin: Some("http://127.0.0.1:50123"), ..get(&url) }));
        assert!(!ok(Ask { fetch_site: Some("cross-site"), ..get(&url) }));
        assert!(!ok(Ask { fetch_site: Some("same-site"), ..get(&url) }));
        assert!(ok(Ask { fetch_site: Some("same-origin"), ..get(&url) }));
        assert!(ok(Ask { fetch_site: Some("none"), ..get(&url) }));
        // Writes: our Origin and a JSON body, or nothing.
        let save = format!("{T}/api/save");
        let post = Ask {
            method: "POST",
            origin: Some("http://127.0.0.1:50123"),
            content_type: Some("application/json"),
            ..get(&save)
        };
        assert!(ok(Ask { ..post }));
        let post = || Ask {
            method: "POST",
            origin: Some("http://127.0.0.1:50123"),
            content_type: Some("application/json"),
            ..get(&save)
        };
        assert!(!ok(Ask { origin: None, ..post() }));
        assert!(!ok(Ask { origin: Some("https://evil.example"), ..post() }));
        assert!(!ok(Ask { content_type: Some("text/plain"), ..post() }));
        assert!(!ok(Ask { content_type: None, ..post() }));
        assert!(!ok(Ask { method: "PUT", ..post() }));
        assert!(!ok(Ask { method: "OPTIONS", ..post() }));
    }

    #[test]
    fn query_decoding() {
        assert_eq!(query_value("typed=.ty&x=1", "typed"), ".ty");
        assert_eq!(query_value("typed=Thank%20you+for", "typed"), "Thank you for");
        assert_eq!(query_value("typed=%C3%A9t%C3%A9", "typed"), "été");
        assert_eq!(query_value("typed=100%", "typed"), "100%");
        assert_eq!(query_value("typed=%zz", "typed"), "%zz");
        assert_eq!(query_value("q=1", "typed"), "");
    }

    #[test]
    fn routes() {
        let (dir, s) = store("routes");
        let r = route(&s, "GET", "", "", b"");
        assert_eq!((r.code, r.kind), (200, "text/html; charset=utf-8"));
        assert_eq!(route(&s, "GET", "page.js", "", b"").code, 200);
        assert_eq!(route(&s, "GET", "nope", "", b"").code, 404);
        assert_eq!(route(&s, "POST", "api/save", "", b"not json").code, 400);
        let v = s.view();
        let body = edited(&v, |c| c["snippets"][0]["text"] = json!("x")).to_string();
        assert_eq!(route(&s, "POST", "api/save", "", body.as_bytes()).code, 200);
        assert_eq!(route(&s, "POST", "api/save", "", body.as_bytes()).code, 409);
        assert_eq!(route(&s, "POST", "api/undo", "", b"{}").code, 200);
        assert_eq!(route(&s, "POST", "api/undo", "", b"{}").code, 400);
        let _ = std::fs::remove_dir_all(dir);
    }
}
