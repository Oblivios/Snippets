//! Snippets: type a short code anywhere, get the full text.
//!
//!   snippets.exe [--config <file>]                      run (one copy at a time)
//!   (on Linux the program is `snippets`; the same commands)
//!   snippets.exe [--config <file>] settings             open the settings page
//!                                    [--no-browser]     (only print its address)
//!   snippets.exe [--config <file>] --check              is the file valid? prints JSON
//!   snippets.exe [--config <file>] --resolve "<typed>"  what would happen? prints JSON
//!   snippets.exe [--config <file>] --shot list|compact --out <png> [--query q] [--sel n] [--scale f]
//!
//! Without `--config` (or `SNIPPETS_CONFIG`) the file is `%APPDATA%\Snippets\snippets.json`,
//! written with three examples on the first run. The settings page and any text editor
//! write it; Snippets reads it again whenever it changes.
#![windows_subsystem = "windows"]
// Elsewhere only the platform-free part is built (the typing logic, the settings and the
// settings page): what Windows alone uses is not used there yet.
#![cfg_attr(not(windows), allow(dead_code))]
// Newer clippy asks for `Option::is_none_or`, which needs Rust 1.82, and the Windows side
// still builds with 1.78. 1.78's clippy does not know that lint's name, hence
// `unknown_lints` too; both can go once the Windows side needs 1.82 or later.
#![allow(unknown_lints, clippy::unnecessary_map_or)]

// Platform-free: built and tested on any system.
mod config;
mod core;
mod engine;
mod files;
mod settings;

// The Linux side.
#[cfg(target_os = "linux")]
mod linux;

// The Windows side.
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod clip;
#[cfg(windows)]
mod direct;
#[cfg(windows)]
mod draw;
#[cfg(windows)]
mod inject;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use windows::core::w;
#[cfg(windows)]
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// The flags that take a value: the word after one of them is that value, not a command.
const VALUE_FLAGS: &[&str] = &["--config", "--resolve", "--shot", "--out", "--query", "--sel", "--scale"];

/// `settings` as a command word (also `--settings`), not as the value of a flag.
fn wants_settings(args: &[String]) -> bool {
    args.iter().enumerate().any(|(i, a)| {
        (a == "settings" || a == "--settings")
            && (i == 0 || !VALUE_FLAGS.contains(&args[i - 1].as_str()))
    })
}

/// Print to the terminal that started us, if one did (this is a windowed program, so it
/// has no console of its own).
fn say(text: &str) {
    use std::io::Write;
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(
            windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        say(env!("CARGO_PKG_VERSION"));
        return;
    }
    let (config_path, is_default) =
        config::choose_path(arg(&args, "--config"), cfg!(windows), &|k| std::env::var(k).ok());
    if is_default {
        if let Err(e) = config::ensure_starter(&config_path) {
            say(&format!("cannot write {}: {e}", config_path.display()));
        }
    }

    if wants_settings(&args) {
        let browser = !args.iter().any(|a| a == "--no-browser");
        let res = settings::serve(&config_path, browser, &|url| {
            say(&format!("Snippets settings: {url}"));
        });
        if let Err(e) = res {
            say(&format!("could not open the settings page: {e}"));
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == "--check") {
        match config::load(&config_path) {
            Ok(c) => say(&serde_json::json!({"ok": true, "snippets": c.snippets.len()}).to_string()),
            Err(e) => {
                say(&serde_json::json!({"ok": false, "error": e}).to_string());
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(typed) = arg(&args, "--resolve") {
        match config::load(&config_path) {
            Ok(c) => say(&engine::Engine::new(c).resolve(&typed).to_string()),
            Err(e) => {
                say(&serde_json::json!({"ok": false, "error": e}).to_string());
                std::process::exit(1);
            }
        }
        return;
    }
    // `--shot` takes a word after it: `compact` draws the completion list for what
    // `--query` completes to; any other word draws the big list.
    #[cfg(windows)]
    if arg(&args, "--shot").is_some() || args.iter().any(|a| a == "--shot") {
        let out = arg(&args, "--out").unwrap_or_else(|| "popup.png".into());
        let query = arg(&args, "--query").unwrap_or_default();
        let sel = arg(&args, "--sel")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let scale = arg(&args, "--scale")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1.0f32)
            .clamp(0.5, 4.0);
        let cfg = match config::load(&config_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        };
        let engine = engine::Engine::new(cfg);
        let mut uses: popup::Uses = HashMap::new();
        let stats = config_path
            .parent()
            .map(|d| d.join("stats.json"))
            .and_then(|p| std::fs::read_to_string(p).ok());
        if let Some(v) = stats.and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        {
            if let Some(map) = v["uses"].as_object() {
                for (id, u) in map {
                    uses.insert(
                        id.clone(),
                        (
                            u["n"].as_u64().unwrap_or(0),
                            u["last"].as_str().unwrap_or("").to_string(),
                        ),
                    );
                }
            }
        }
        let dir = config_path.parent().map(PathBuf::from).unwrap_or_default();
        let res = if arg(&args, "--shot").as_deref() == Some("compact") {
            // the completion list for what --query completes to
            unsafe { popup::shot_compact(&engine, &uses, &dir, &query, sel, scale, &out) }
        } else {
            unsafe { popup::shot(&engine, &uses, &dir, &query, sel, scale, &out) }
        };
        if let Err(e) = res {
            eprintln!("could not draw: {e}");
            std::process::exit(1);
        }
        return;
    }

    #[cfg(target_os = "linux")]
    if arg(&args, "--shot").is_some() || args.iter().any(|a| a == "--shot") {
        let out = arg(&args, "--out").unwrap_or_else(|| "popup.png".into());
        let query = arg(&args, "--query").unwrap_or_default();
        let sel = arg(&args, "--sel").and_then(|s| s.parse().ok()).unwrap_or(0);
        let scale = arg(&args, "--scale")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1.0f32)
            .clamp(0.5, 4.0);
        let cfg = match config::load(&config_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        };
        let dir = config_path.parent().map(std::path::PathBuf::from).unwrap_or_default();
        let uses = files::Stats::load(&dir).uses;
        let compact = arg(&args, "--shot").as_deref() == Some("compact");
        let res = linux::list::shot(&engine::Engine::new(cfg), &uses, &dir, &query, sel, scale, compact)
            .and_then(|png| std::fs::write(&out, png).map_err(|e| e.to_string()));
        if let Err(e) = res {
            eprintln!("could not draw: {e}");
            std::process::exit(1);
        }
        return;
    }

    // Asked to stop from the tray: stay stopped until `--start` (or the settings page's
    // Start button, which runs it) says otherwise.
    let stopped = config_path
        .parent()
        .map(|d| d.join("stopped"))
        .unwrap_or_default();
    if args.iter().any(|a| a == "--start") {
        let _ = std::fs::remove_file(&stopped);
    } else if stopped.exists() {
        return;
    }
    #[cfg(target_os = "linux")]
    if let Err(e) = linux::run_forever(config_path.clone()) {
        say(&format!("snippets: {e}"));
        let dir = config_path.parent().map(std::path::PathBuf::from).unwrap_or_default();
        let _ = std::fs::write(dir.join("crash.txt"), &e);
        // Already running, or no right to type (install.sh not run, or no new login since):
        // said once, and the service does not start it again and again.
        let settled = e.contains("already running") || e.contains("/dev/uinput");
        std::process::exit(if settled { 0 } else { 1 });
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        say("Snippets cannot type on this system yet: only `settings`, `--check` and `--resolve` work here.");
        std::process::exit(1);
    }
    #[cfg(windows)]
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _mutex = CreateMutexW(None, true, w!("Local\\SnippetsToolSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        if let Err(e) = app::run_forever(config_path.clone()) {
            let dir = config_path.parent().map(PathBuf::from).unwrap_or_default();
            let _ = std::fs::write(dir.join("crash.txt"), format!("{e}"));
            std::process::exit(1);
        }
    }
}
