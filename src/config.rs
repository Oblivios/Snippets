//! The settings file: where it lives, what a valid one holds, and how it is written.
//!
//! The running Snippets only reads it. The settings page (`settings.rs`) and a text editor
//! are the writers; either way Snippets picks the change up within two seconds.

use crate::core::Key;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    /// Triggers that start with this are the ones a misclick is guessed for.
    pub prefix: String,
    /// "instant": the text is written as soon as the trigger is typed.
    /// "space": only once a space, Tab or Enter follows it.
    pub expand: String,
    /// In instant mode, how long to wait when a trigger is also the start of another one.
    pub prefix_wait_ms: u32,
    pub autocorrect: bool,
    pub undo_backspace: bool,
    pub complete_shortcut: String,
    pub help_trigger: String,
    /// "shift+enter" | "enter": what a line break in a snippet is typed as.
    pub newline: String,
    /// Programs Snippets leaves alone (file names, case ignored): remote control and
    /// virtual machine windows, whose keys are typed on another computer.
    pub skip_apps: Vec<String>,
    /// Linux: the keyboard layout keys are read with ("fr", "de(nodeadkeys)"); empty means
    /// the desktop's own.
    pub keyboard_layout: String,
    /// Linux: programs that paste with Ctrl+Shift+V (terminals), where the program in
    /// front can be known. Names as `skip_apps`, or window classes.
    pub shift_paste_apps: Vec<String>,
    /// Linux: hold the keyboards, so the keys Snippets uses (Ctrl+Space, the list's keys)
    /// never reach the application. Off: every key reaches it first (see the README).
    pub grab_keyboard: bool,
    /// Linux: paste with Ctrl+Shift+V everywhere (where the program in front cannot be
    /// known and terminals are what matters).
    pub always_shift_paste: bool,
}

/// The programs left alone when the settings file does not name any.
#[cfg(not(target_os = "linux"))]
pub const SKIP_APPS: [&str; 12] = [
    "RustDesk.exe",
    "mstsc.exe",
    "msrdc.exe",
    "TeamViewer.exe",
    "AnyDesk.exe",
    "parsecd.exe",
    "vncviewer.exe",
    "tvnviewer.exe",
    "VirtualBoxVM.exe",
    "vmconnect.exe",
    "vmware-vmx.exe",
    "vmware.exe",
];
#[cfg(target_os = "linux")]
pub const SKIP_APPS: [&str; 18] = [
    "rustdesk",
    "remmina",
    "krdc",
    "vncviewer",
    "xtigervncviewer",
    "xfreerdp",
    "xfreerdp3",
    "wlfreerdp",
    "sdl-freerdp",
    "anydesk",
    "teamviewer",
    "VirtualBoxVM",
    "vmware",
    "vmware-vmx",
    "virt-viewer",
    "remote-viewer",
    "gnome-connections",
    "qemu-system-x86_64",
];

/// Terminals: they paste with Ctrl+Shift+V (Ctrl+V means something else in a shell).
pub const SHIFT_PASTE_APPS: [&str; 22] = [
    "konsole",
    "yakuake",
    "gnome-terminal-server",
    "kgx",
    "ptyxis",
    "ptyxis-agent",
    "alacritty",
    "kitty",
    "foot",
    "footclient",
    "wezterm-gui",
    "tilix",
    "terminator",
    "xfce4-terminal",
    "lxterminal",
    "mate-terminal",
    "qterminal",
    "terminology",
    "guake",
    "tilda",
    "st",
    "ghostty",
];

/// Is this an XKB layout name as `keyboard_layout` takes it ("fr", "fr(oss)", "de+nodeadkeys")?
pub fn layout_name_ok(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || "_-()+:,".contains(c))
}

/// Is this program (its file name, or its whole path) one of `list`? Case is ignored, and
/// so is a missing ".exe" on either side, so "RustDesk" matches a whole path to rustdesk.exe.
pub fn skips(list: &[String], app: &str) -> bool {
    fn bare(name: &str) -> String {
        let name = name.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
        match name.strip_suffix(".exe") {
            Some(n) => n.to_string(),
            None => name,
        }
    }
    let app = bare(app);
    !app.is_empty() && list.iter().any(|n| bare(n) == app)
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: true,
            prefix: ".".into(),
            expand: "instant".into(),
            prefix_wait_ms: 350,
            autocorrect: true,
            undo_backspace: true,
            complete_shortcut: "ctrl+space".into(),
            help_trigger: "..help".into(),
            newline: "shift+enter".into(),
            skip_apps: SKIP_APPS.iter().map(|s| s.to_string()).collect(),
            keyboard_layout: String::new(),
            shift_paste_apps: SHIFT_PASTE_APPS.iter().map(|s| s.to_string()).collect(),
            grab_keyboard: true,
            always_shift_paste: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Snippet {
    #[serde(default)]
    pub id: String,
    pub triggers: Vec<String>,
    pub text: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Config {
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub snippets: Vec<Snippet>,
}

fn one() -> u32 {
    1
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: 1,
            settings: Settings::default(),
            snippets: Vec::new(),
        }
    }
}

pub fn parse(raw: &str) -> Result<Config, String> {
    let raw = raw.trim_start_matches('\u{feff}');
    let mut cfg: Config = serde_json::from_str(raw).map_err(|e| format!("not valid JSON: {e}"))?;
    if cfg.version != 1 {
        return Err(format!(
            "version {} is not supported (expected 1)",
            cfg.version
        ));
    }
    let s = &cfg.settings;
    if s.expand != "instant" && s.expand != "space" {
        return Err(format!(
            "settings.expand must be instant or space, not {:?}",
            s.expand
        ));
    }
    if s.newline != "shift+enter" && s.newline != "enter" {
        return Err(format!(
            "settings.newline must be shift+enter or enter, not {:?}",
            s.newline
        ));
    }
    if s.help_trigger.trim().is_empty() || s.help_trigger.chars().any(char::is_whitespace) {
        return Err("settings.help_trigger must be one word".into());
    }
    if !s.complete_shortcut.trim().is_empty() && Hotkey::parse(&s.complete_shortcut).is_none() {
        return Err(format!(
            "settings.complete_shortcut {:?} is not a shortcut",
            s.complete_shortcut
        ));
    }
    if s.skip_apps.iter().any(|n| n.trim().is_empty()) {
        return Err("settings.skip_apps holds an empty name".into());
    }
    if s.shift_paste_apps.iter().any(|n| n.trim().is_empty()) {
        return Err("settings.shift_paste_apps holds an empty name".into());
    }
    if !layout_name_ok(s.keyboard_layout.trim()) {
        return Err(format!(
            "settings.keyboard_layout {:?} is not a layout name (like fr or de(nodeadkeys))",
            s.keyboard_layout
        ));
    }
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(s.help_trigger.to_lowercase());
    let mut ids: HashSet<String> = HashSet::new();
    for (n, sn) in cfg.snippets.iter_mut().enumerate() {
        if sn.triggers.is_empty() {
            return Err(format!("snippet {} has no trigger", n + 1));
        }
        if sn.text.is_empty() {
            return Err(format!(
                "snippet {} ({}) has no text",
                n + 1,
                sn.triggers[0]
            ));
        }
        for t in &sn.triggers {
            if t.chars().count() < 2 || t.chars().any(char::is_whitespace) {
                return Err(format!(
                    "trigger {t:?} must be one word of 2 characters or more"
                ));
            }
            if !seen.insert(t.to_lowercase()) {
                return Err(format!("trigger {t:?} is used twice"));
            }
        }
        if sn.id.trim().is_empty() {
            sn.id = sn.triggers[0]
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase();
            if sn.id.is_empty() {
                sn.id = format!("s{}", n + 1);
            }
        }
        while !ids.insert(sn.id.clone()) {
            sn.id.push('_');
        }
    }
    Ok(cfg)
}

/// What the settings page adds to `parse` before it writes: limits the page shows as
/// fields, so a value typed there cannot be one the file would not have taken by hand
/// without a warning.
pub fn check_for_save(cfg: &Config) -> Result<(), String> {
    let s = &cfg.settings;
    if s.prefix_wait_ms > 2000 {
        return Err("The wait must be between 0 and 2000 ms.".into());
    }
    if s.prefix.chars().count() > 3 || s.prefix.chars().any(char::is_whitespace) {
        return Err("The prefix is one to three characters, no space (or empty).".into());
    }
    for sn in &cfg.snippets {
        if sn.text.trim().is_empty() {
            return Err(format!("{} has no text.", sn.triggers[0]));
        }
    }
    Ok(())
}

/// The file as the page writes it: every setting spelled out, line breaks as `\n`.
pub fn to_file_text(cfg: &Config) -> String {
    let mut c = cfg.clone();
    for sn in &mut c.snippets {
        sn.text = sn.text.replace("\r\n", "\n");
    }
    serde_json::to_string_pretty(&c).unwrap_or_default() + "\n"
}

/// Replace a file in one step: a reader sees the old bytes or the new ones, never half.
/// The new bytes go to a sibling file first, are flushed to the disk, then renamed over.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let res = (|| {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        // Snippets can hold an address or a phone number, and the page's note its token: on
        // Linux only this user may read them.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut f = open.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Where the settings file is when neither `--config` nor `SNIPPETS_CONFIG` says:
/// `%APPDATA%\Snippets\snippets.json` on Windows, `$XDG_CONFIG_HOME/snippets/snippets.json`
/// elsewhere (`~/.config` when that is not set). `env` reads a variable; tests pass their own.
pub fn default_path(windows: bool, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |k: &str| env(k).filter(|v| !v.trim().is_empty()).map(PathBuf::from);
    if windows {
        let base = set("APPDATA").or_else(|| set("USERPROFILE").map(|h| h.join("AppData").join("Roaming")))?;
        Some(base.join("Snippets").join("snippets.json"))
    } else {
        let base = set("XDG_CONFIG_HOME")
            .filter(|p| p.has_root())
            .or_else(|| set("HOME").map(|h| h.join(".config")))?;
        Some(base.join("snippets").join("snippets.json"))
    }
}

/// The settings file to use, and whether it is the default one (only the default one
/// gets a starter file: a path someone typed that does not exist is more likely a typo).
pub fn choose_path(
    flag: Option<String>,
    windows: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> (PathBuf, bool) {
    if let Some(p) = flag.filter(|p| !p.trim().is_empty()) {
        return (PathBuf::from(p), false);
    }
    if let Some(p) = env("SNIPPETS_CONFIG").filter(|p| !p.trim().is_empty()) {
        return (PathBuf::from(p), false);
    }
    match default_path(windows, env) {
        Some(p) => (p, true),
        None => (PathBuf::from("snippets.json"), true),
    }
}

/// What a first run writes: the default settings and three plain examples.
pub fn starter() -> Config {
    let sn = |id: &str, trigger: &str, text: &str, note: &str| Snippet {
        id: id.into(),
        triggers: vec![trigger.into()],
        text: text.into(),
        note: note.into(),
    };
    Config {
        version: 1,
        settings: Settings::default(),
        snippets: vec![
            sn(
                "ty",
                ".ty",
                "Thank you for your message. I will get back to you soon.",
                "An example: change it or delete it.",
            ),
            sn(
                "sig",
                ".sig",
                "Best regards,\nYour Name",
                "Put your own name here.",
            ),
            sn(
                "addr",
                ".addr",
                "12 Example Street\n12345 Sample Town",
                "Two lines: a snippet can hold line breaks.",
            ),
        ],
    }
}

/// Write the starter file if there is no file yet. True when it was written.
pub fn ensure_starter(path: &Path) -> std::io::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    write_atomic(path, to_file_text(&starter()).as_bytes())?;
    Ok(true)
}

pub fn load(path: &Path) -> Result<Config, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse(&raw)
}

/// A shortcut such as "ctrl+space".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: Key,
}

impl Hotkey {
    pub fn parse(s: &str) -> Option<Hotkey> {
        let (mut ctrl, mut alt, mut shift, mut win) = (false, false, false, false);
        let mut key: Option<Key> = None;
        for part in s.to_lowercase().split('+').map(str::trim) {
            match part {
                "ctrl" | "control" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                "win" | "super" | "meta" => win = true,
                name => {
                    if key.is_some() {
                        return None;
                    }
                    key = Some(key_named(name)?);
                }
            }
        }
        let key = key?;
        let function_key = key.is_function();
        if !(ctrl || alt || win || shift || function_key) {
            return None;
        }
        // Shift alone with a typing key would eat ordinary typing.
        if shift && !(ctrl || alt || win || function_key) {
            return None;
        }
        Some(Hotkey {
            ctrl,
            alt,
            shift,
            win,
            key,
        })
    }
}

fn key_named(name: &str) -> Option<Key> {
    Some(match name {
        "space" => Key::SPACE,
        "tab" => Key::TAB,
        "enter" | "return" => Key::ENTER,
        "esc" | "escape" => Key::ESCAPE,
        "backspace" => Key::BACKSPACE,
        "insert" => Key::INSERT,
        "delete" => Key::DELETE,
        "home" => Key::HOME,
        "end" => Key::END,
        "pageup" => Key::PAGE_UP,
        "pagedown" => Key::PAGE_DOWN,
        "up" => Key::UP,
        "down" => Key::DOWN,
        "left" => Key::LEFT,
        "right" => Key::RIGHT,
        k if k.chars().count() == 1 => {
            let c = k.chars().next()?;
            if !(c.is_ascii_lowercase() || c.is_ascii_digit()) {
                return None;
            }
            Key::of_char(c)?
        }
        k if k.starts_with('f') => {
            let n: u16 = k[1..].parse().ok()?;
            if !(1..=24).contains(&n) {
                return None;
            }
            Key::function(n)
        }
        _ => return None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn hotkeys() {
        let h = Hotkey::parse("ctrl+space").unwrap();
        assert!(h.ctrl && !h.alt && h.key == Key::SPACE);
        assert_eq!(Hotkey::parse("Ctrl+Shift+J").unwrap().key, Key::of_char('j').unwrap());
        assert_eq!(Hotkey::parse("f8").unwrap().key, Key::function(8));
        assert_eq!(Hotkey::parse("ctrl+7").unwrap().key, Key::of_char('7').unwrap());
        assert!(Hotkey::parse("space").is_none());
        assert!(Hotkey::parse("shift+a").is_none());
        assert!(Hotkey::parse("ctrl+").is_none());
    }

    #[test]
    fn rejects_duplicates() {
        let raw = r#"{"version":1,"snippets":[
            {"triggers":[".a1"],"text":"x"},{"triggers":[".A1"],"text":"y"}]}"#;
        assert!(parse(raw).unwrap_err().contains("used twice"));
    }

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn path_choice() {
        let e = env(&[("APPDATA", r"C:\Users\a\AppData\Roaming"), ("SNIPPETS_CONFIG", "")]);
        let (p, def) = choose_path(None, true, &e);
        assert!(def);
        assert_eq!(p, Path::new(r"C:\Users\a\AppData\Roaming").join("Snippets").join("snippets.json"));
        // The flag wins over the variable, the variable over the default.
        let e = env(&[("APPDATA", "C:/x"), ("SNIPPETS_CONFIG", "C:/env.json")]);
        assert_eq!(choose_path(Some("C:/flag.json".into()), true, &e), (PathBuf::from("C:/flag.json"), false));
        assert_eq!(choose_path(None, true, &e), (PathBuf::from("C:/env.json"), false));
        // Linux: XDG_CONFIG_HOME, else ~/.config. A relative XDG value is ignored, as the spec says.
        let e = env(&[("XDG_CONFIG_HOME", "/home/a/cfg"), ("HOME", "/home/a")]);
        assert_eq!(choose_path(None, false, &e).0, Path::new("/home/a/cfg").join("snippets").join("snippets.json"));
        let e = env(&[("XDG_CONFIG_HOME", "rel"), ("HOME", "/home/a")]);
        assert_eq!(choose_path(None, false, &e).0, Path::new("/home/a").join(".config").join("snippets").join("snippets.json"));
        let e = env(&[("HOME", "/home/a")]);
        assert_eq!(choose_path(None, false, &e).0, Path::new("/home/a").join(".config").join("snippets").join("snippets.json"));
        // Windows without APPDATA: the profile's roaming folder.
        let e = env(&[("USERPROFILE", "C:/Users/b")]);
        assert_eq!(choose_path(None, true, &e).0, Path::new("C:/Users/b").join("AppData").join("Roaming").join("Snippets").join("snippets.json"));
    }

    pub fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "snippets-test-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn starter_file() {
        let dir = temp_dir("starter");
        let path = dir.join("Snippets").join("snippets.json");
        assert!(ensure_starter(&path).unwrap());
        let cfg = load(&path).unwrap();
        assert_eq!(cfg.snippets.len(), 3);
        assert_eq!(cfg.settings, Settings::default());
        check_for_save(&cfg).unwrap();
        // A second run leaves the file alone, even one the user changed.
        std::fs::write(&path, r#"{"version":1,"snippets":[]}"#).unwrap();
        assert!(!ensure_starter(&path).unwrap());
        assert_eq!(load(&path).unwrap().snippets.len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write() {
        let dir = temp_dir("atomic");
        let path = dir.join("a.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Nothing left beside it.
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("a.json")]);
        // A target that cannot be replaced (a folder) fails and leaves no temp file.
        std::fs::create_dir(dir.join("d")).unwrap();
        assert!(write_atomic(&dir.join("d"), b"x").is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_limits() {
        let mut c = starter();
        c.settings.prefix_wait_ms = 2500;
        assert!(check_for_save(&c).is_err());
        let mut c = starter();
        c.settings.prefix = "a b".into();
        assert!(check_for_save(&c).is_err());
        let mut c = starter();
        c.snippets[0].text = "  \n ".into();
        assert!(check_for_save(&c).unwrap_err().contains(".ty"));
        let mut c = starter();
        c.snippets[1].text = "a\r\nb".into();
        let back = parse(&to_file_text(&c)).unwrap();
        assert_eq!(back.snippets[1].text, "a\nb");
    }

    #[test]
    fn skip_apps_setting() {
        // Absent: the default list.
        let c = parse(r#"{"version":1,"settings":{"prefix":"."}}"#).unwrap();
        assert_eq!(c.settings.skip_apps.len(), SKIP_APPS.len());
        assert!(skips(&c.settings.skip_apps, "RustDesk.exe"));
        let c = parse(r#"{"version":1}"#).unwrap();
        assert_eq!(c.settings.skip_apps, Settings::default().skip_apps);
        // Empty: nothing is left alone.
        let c = parse(r#"{"version":1,"settings":{"skip_apps":[]}}"#).unwrap();
        assert!(c.settings.skip_apps.is_empty());
        assert!(!skips(&c.settings.skip_apps, "RustDesk.exe"));
        // Custom: only those.
        let c = parse(r#"{"version":1,"settings":{"skip_apps":["notepad.exe","Code"]}}"#).unwrap();
        assert!(skips(&c.settings.skip_apps, "Notepad.EXE"));
        assert!(skips(&c.settings.skip_apps, "code.exe"));
        assert!(!skips(&c.settings.skip_apps, "RustDesk.exe"));
        assert!(parse(r#"{"version":1,"settings":{"skip_apps":["a.exe"," "]}}"#).is_err());
        // Written back out, the list stays as it was.
        let back = parse(&to_file_text(&c)).unwrap();
        assert_eq!(back.settings.skip_apps, vec!["notepad.exe", "Code"]);
    }

    #[test]
    fn linux_settings() {
        let c = parse(r#"{"version":1}"#).unwrap();
        assert_eq!(c.settings.keyboard_layout, "");
        assert!(c.settings.grab_keyboard);
        assert!(!parse(r#"{"version":1,"settings":{"grab_keyboard":false}}"#).unwrap().settings.grab_keyboard);
        assert!(skips(&c.settings.shift_paste_apps, "konsole"));
        let c = parse(r#"{"version":1,"settings":{"keyboard_layout":"de(nodeadkeys)","shift_paste_apps":["myterm"]}}"#)
            .unwrap();
        assert_eq!(c.settings.keyboard_layout, "de(nodeadkeys)");
        assert!(!skips(&c.settings.shift_paste_apps, "konsole"));
        assert!(parse(r#"{"version":1,"settings":{"keyboard_layout":"fr; rm"}}"#).is_err());
        assert!(parse(r#"{"version":1,"settings":{"shift_paste_apps":[""]}}"#).is_err());
        let back = parse(&to_file_text(&c)).unwrap();
        assert_eq!(back.settings, c.settings);
    }

    #[test]
    fn skip_matching() {
        let l = Settings::default().skip_apps;
        assert!(skips(&l, "rustdesk.exe"));
        assert!(skips(&l, r"C:\Program Files\Oracle\VirtualBox\VirtualBoxVM.exe"));
        assert!(skips(&l, "/usr/lib/virtualbox/VirtualBoxVM"));
        #[cfg(not(target_os = "linux"))]
        assert!(skips(&l, "MSTSC.EXE"));
        assert!(!skips(&l, "notepad.exe"));
        assert!(!skips(&l, "VirtualBox.exe")); // the manager window is a normal window
        assert!(!skips(&l, ""));
        assert!(!skips(&l, "rustdesk.exe.bak"));
    }

    #[test]
    fn fills_ids() {
        let raw = r#"{"version":1,"snippets":[{"triggers":[".cb"],"text":"x"}]}"#;
        assert_eq!(parse(raw).unwrap().snippets[0].id, "cb");
    }
}
