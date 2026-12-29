//! The files Snippets keeps beside its settings file: the use counts (`stats.json`), what
//! it is doing (`state.json`), and the settings file itself, watched for changes.
//!
//! Reading and writing them never happens on the thread that answers the keyboard: a
//! disk that is slow for a moment (a synced folder, an antivirus scan) would make every
//! key on the PC wait. A thread of its own (`Files`) looks at the settings file every
//! 1.5 s, reads it when it changed, hands the result over, and does the writes it is given.
//! No operating system here.

use crate::config::{self, Config};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

/// How often each snippet was written, and when last: id to (count, local time).
pub type Uses = HashMap<String, (u64, String)>;

pub fn write_atomic(path: &Path, text: &str) {
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// The use counts, as the list sorts by them and the settings page shows them.
#[derive(Default)]
pub struct Stats {
    pub uses: Uses,
    pub total: u64,
    dirty: bool,
}

impl Stats {
    /// `stats.json` in `dir`, or nothing counted yet.
    pub fn load(dir: &Path) -> Stats {
        let mut s = Stats::default();
        let Ok(raw) = std::fs::read_to_string(dir.join("stats.json")) else {
            return s;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return s;
        };
        if let Some(map) = v["uses"].as_object() {
            for (id, u) in map {
                s.uses.insert(
                    id.clone(),
                    (
                        u["n"].as_u64().unwrap_or(0),
                        u["last"].as_str().unwrap_or("").to_string(),
                    ),
                );
            }
        }
        s.total = v["total"]
            .as_u64()
            .unwrap_or_else(|| s.uses.values().map(|u| u.0).sum());
        s
    }

    /// The snippet `id` was written, at `when`.
    pub fn bump(&mut self, id: &str, when: String) {
        let e = self.uses.entry(id.to_string()).or_insert((0, String::new()));
        e.0 += 1;
        e.1 = when;
        self.total += 1;
        self.dirty = true;
    }

    /// The text of `stats.json`, when something changed since last asked.
    pub fn changed(&mut self) -> Option<String> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let uses: serde_json::Map<String, serde_json::Value> = self
            .uses
            .iter()
            .map(|(id, (n, last))| (id.clone(), serde_json::json!({"n": n, "last": last})))
            .collect();
        let v = serde_json::json!({"uses": uses, "total": self.total});
        Some(serde_json::to_string_pretty(&v).unwrap_or_default())
    }
}

/// What `state.json` says: the settings page shows it.
pub struct State<'a> {
    pub running: bool,
    pub started: &'a str,
    pub config: &'a Path,
    pub config_error: &'a str,
    pub loaded: &'a str,
    pub snippets: usize,
    pub paused: bool,
}

impl State<'_> {
    pub fn text(&self) -> String {
        let v = serde_json::json!({
            "pid": if self.running { std::process::id() } else { 0 },
            "version": env!("CARGO_PKG_VERSION"),
            "started": self.started,
            "config": self.config.to_string_lossy(),
            "config_ok": self.config_error.is_empty(),
            "config_error": self.config_error,
            "loaded": self.loaded,
            "snippets": self.snippets,
            "paused": self.paused,
            "running": self.running,
        });
        serde_json::to_string_pretty(&v).unwrap_or_default()
    }
}

/// When the file was last changed, if it can be read.
pub fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

enum Ask {
    Write(PathBuf, String),
    Reload,
    Quit,
}

/// The thread that watches the settings file and writes the others.
pub struct Files {
    tx: Sender<Ask>,
    loaded: Receiver<Result<Config, String>>,
    thread: Option<JoinHandle<()>>,
}

impl Files {
    /// Watch `config`, last seen changed at `seen`, every `every`. A changed file is read
    /// and handed over (`loaded`), then `wake` is called so the owner comes to take it.
    pub fn start(
        config: PathBuf,
        seen: Option<SystemTime>,
        every: Duration,
        wake: Box<dyn Fn() + Send>,
    ) -> Files {
        let (tx, rx) = mpsc::channel::<Ask>();
        let (out, loaded) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut seen = seen;
            let mut look = |force: bool| {
                let now = mtime(&config);
                if !force && now == seen {
                    return;
                }
                seen = now;
                if out.send(config::load(&config)).is_ok() {
                    wake();
                }
            };
            let mut next = Instant::now() + every;
            loop {
                let wait = next.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(Ask::Write(path, text)) => write_atomic(&path, &text),
                    Ok(Ask::Reload) => look(true),
                    Ok(Ask::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        look(false);
                        next = Instant::now() + every;
                    }
                }
            }
        });
        Files {
            tx,
            loaded,
            thread: Some(thread),
        }
    }

    /// Write `text` to `path` (atomically), after the writes asked before it.
    pub fn write(&self, path: PathBuf, text: String) {
        let _ = self.tx.send(Ask::Write(path, text));
    }

    /// Read the settings file now, changed or not.
    pub fn reload(&self) {
        let _ = self.tx.send(Ask::Reload);
    }

    /// A settings file read since last asked, if any: the settings, or why they are wrong.
    pub fn loaded(&self) -> Option<Result<Config, String>> {
        self.loaded.try_recv().ok()
    }

    /// Finish the writes asked so far, then stop.
    pub fn stop(mut self) {
        let _ = self.tx.send(Ask::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_dir;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < until, "nothing came");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stats_count_and_come_back() {
        let dir = temp_dir("stats");
        let mut s = Stats::load(&dir);
        assert_eq!(s.total, 0);
        assert!(s.changed().is_none());
        s.bump("lmtg", "2026-12-06T10:00:00".into());
        s.bump("lmtg", "2026-12-06T10:01:00".into());
        let text = s.changed().unwrap();
        assert!(s.changed().is_none()); // only once per change
        write_atomic(&dir.join("stats.json"), &text);
        let back = Stats::load(&dir);
        assert_eq!(back.total, 2);
        assert_eq!(back.uses["lmtg"], (2, "2026-12-06T10:01:00".to_string()));
    }

    #[test]
    fn the_watcher_reads_a_changed_file_and_writes_in_order() {
        let dir = temp_dir("watch");
        let cfg = dir.join("snippets.json");
        let one = r#"{"version":1,"snippets":[{"id":"a","triggers":[".a1"],"text":"one"}]}"#;
        std::fs::write(&cfg, one).unwrap();
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        let f = Files::start(
            cfg.clone(),
            mtime(&cfg),
            Duration::from_millis(20),
            Box::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        // unchanged: nothing read
        std::thread::sleep(Duration::from_millis(80));
        assert!(f.loaded().is_none());
        // asked: read even unchanged
        f.reload();
        let got = wait_for(|| f.loaded()).unwrap();
        assert_eq!(got.snippets[0].text, "one");
        // changed (a different length, so the change shows even where file times are coarse)
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&cfg, one.replace("\"one\"", "\"two words\"")).unwrap();
        let got = wait_for(|| f.loaded()).unwrap();
        assert_eq!(got.snippets[0].text, "two words");
        // broken: why, not settings
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&cfg, "{ nope").unwrap();
        assert!(wait_for(|| f.loaded()).is_err());
        assert!(woke.load(Ordering::SeqCst) >= 3);
        // writes go out in order, all of them before it stops
        let out = dir.join("state.json");
        for i in 0..20 {
            f.write(out.clone(), format!("{i}"));
        }
        f.stop();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "19");
    }
}
