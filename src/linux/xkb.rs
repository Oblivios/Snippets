//! The keyboard layout: which character a key makes, and which key makes a character.
//!
//! The kernel gives key codes only; the desktop turns them into characters with an XKB
//! layout. Snippets compiles the same layout with libxkbcommon (loaded at run time): the
//! one named in the settings (`keyboard_layout`), else the desktop's own (KDE `kxkbrc`,
//! GNOME `input-sources`, X11 `setxkbmap -query`, the system default), else US.

use crate::core::Typed;
use std::collections::HashMap;
use std::ffi::CString;
use xkbcommon_dl::{
    xkb_context, xkb_context_flags, xkb_key_direction, xkb_keymap, xkb_keymap_compile_flags,
    xkb_rule_names, xkb_state, xkb_state_component, xkbcommon_option, XkbCommon,
};

/// An XKB layout by its names, as `setxkbmap` takes them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Names {
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
}

impl Names {
    /// "fr", "fr(oss)", "fr:oss", "de+nodeadkeys" or "us,fr" (only the first of a list is
    /// used: which one is active cannot be known from here).
    pub fn parse(s: &str) -> Option<Names> {
        let first = s.split(',').next().unwrap_or("").trim();
        if first.is_empty() {
            return None;
        }
        let (layout, variant) = if let Some((l, v)) = first.split_once('(') {
            (l, v.trim_end_matches(')'))
        } else if let Some((l, v)) = first.split_once([':', '+']) {
            (l, v)
        } else {
            (first, "")
        };
        let ok = |p: &str| p.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
        if layout.is_empty() || !ok(layout) || !ok(variant) {
            return None;
        }
        Some(Names {
            layout: layout.to_string(),
            variant: variant.to_string(),
            ..Names::default()
        })
    }

    /// As the settings page shows it: "fr" or "fr(oss)".
    pub fn label(&self) -> String {
        if self.variant.is_empty() {
            self.layout.clone()
        } else {
            format!("{}({})", self.layout, self.variant)
        }
    }
}

/// KDE's `kxkbrc`: `[Layout]` with `LayoutList=fr,us`, `VariantList=oss,` and `Use=true`.
pub fn from_kxkbrc(text: &str) -> Option<Names> {
    let mut in_layout = false;
    let (mut layouts, mut variants, mut options, mut model, mut used) =
        (String::new(), String::new(), String::new(), String::new(), true);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_layout = line == "[Layout]";
            continue;
        }
        if !in_layout {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "LayoutList" => layouts = v.trim().to_string(),
                "VariantList" => variants = v.trim().to_string(),
                "Options" => options = v.trim().to_string(),
                "Model" => model = v.trim().to_string(),
                "Use" => used = v.trim() != "false",
                _ => {}
            }
        }
    }
    if !used {
        return None;
    }
    let mut n = Names::parse(layouts.split(',').next()?)?;
    n.variant = variants.split(',').next().unwrap_or("").trim().to_string();
    n.options = options;
    n.model = model;
    Some(n)
}

/// GNOME: `gsettings get org.gnome.desktop.input-sources sources`, such as
/// `[('xkb', 'fr+oss'), ('xkb', 'us')]`. The first xkb source.
pub fn from_gsettings(text: &str) -> Option<Names> {
    let at = text.find("'xkb'")?;
    let rest = &text[at + 5..];
    let start = rest.find('\'')? + 1;
    let end = start + rest[start..].find('\'')?;
    Names::parse(&rest[start..end])
}

/// `setxkbmap -query`, or `/etc/default/keyboard` (`XKBLAYOUT="fr"`).
pub fn from_query(text: &str) -> Option<Names> {
    let mut n = Names::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once([':', '=']) else { continue };
        let v = v.trim().trim_matches('"').to_string();
        let first = v.split(',').next().unwrap_or("").trim().to_string();
        match k.trim() {
            "layout" | "XKBLAYOUT" => n.layout = first,
            "variant" | "XKBVARIANT" => n.variant = first,
            "model" | "XKBMODEL" => n.model = v,
            "options" | "XKBOPTIONS" => n.options = v,
            _ => {}
        }
    }
    let p = Names::parse(&n.layout)?;
    n.layout = p.layout;
    Some(n)
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(cmd)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The desktop's layout, and where it was read.
pub fn detect() -> (Names, &'static str) {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    let config = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(|h| std::path::Path::new(&h).join(".config")));
    if desktop.contains("kde") {
        if let Some(n) = config
            .as_ref()
            .and_then(|c| std::fs::read_to_string(c.join("kxkbrc")).ok())
            .and_then(|t| from_kxkbrc(&t))
        {
            return (n, "KDE keyboard settings");
        }
    }
    if desktop.contains("gnome") || desktop.contains("unity") || desktop.contains("cinnamon") {
        if let Some(n) = run("gsettings", &["get", "org.gnome.desktop.input-sources", "sources"])
            .and_then(|t| from_gsettings(&t))
        {
            return (n, "GNOME input sources");
        }
    }
    if std::env::var("WAYLAND_DISPLAY").is_err() && std::env::var("DISPLAY").is_ok() {
        if let Some(n) = run("setxkbmap", &["-query"]).and_then(|t| from_query(&t)) {
            return (n, "setxkbmap -query");
        }
    }
    for file in ["/etc/default/keyboard", "/etc/vconsole.conf"] {
        if let Some(n) = std::fs::read_to_string(file).ok().and_then(|t| from_query(&t)) {
            return (n, "system default");
        }
    }
    if let Some(n) = run("localectl", &["status"]).and_then(|t| {
        let t = t.replace("X11 Layout", "layout").replace("X11 Variant", "variant");
        from_query(&t)
    }) {
        return (n, "localectl");
    }
    (Names::parse("us").unwrap_or_default(), "default (US)")
}

/// How a character is typed: the key, with Shift and AltGr or not.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    pub code: u16,
    pub shift: bool,
    pub altgr: bool,
}

pub struct Keymap {
    x: &'static XkbCommon,
    ctx: *mut xkb_context,
    keymap: *mut xkb_keymap,
    state: *mut xkb_state,
    shift_mask: u32,
    level3_mask: u32,
    lock_mask: u32,
    /// Right Alt is AltGr (level 3) in this layout, not a second Alt.
    pub ralt_is_altgr: bool,
    typing: HashMap<char, Stroke>,
    pub names: Names,
}

// The pointers are only used from the thread that owns the Keymap.
unsafe impl Send for Keymap {}

const XKB_OFFSET: u32 = 8;
const ISO_LEVEL3_SHIFT: u32 = 0xfe03;

fn dead_char(sym: u32) -> Option<Option<char>> {
    // XKB dead keysyms (0xfe50 to 0xfe8f): the character each stands for
    if !(0xfe50..=0xfe8f).contains(&sym) {
        return None;
    }
    let c = match sym {
        0xfe50 => '`',
        0xfe51 => '´',
        0xfe52 => '^',
        0xfe53 => '~',
        0xfe54 => '¯',
        0xfe55 => '˘',
        0xfe56 => '˙',
        0xfe57 => '¨',
        0xfe58 => '°',
        0xfe59 => '˝',
        0xfe5a => 'ˇ',
        0xfe5b => '¸',
        0xfe5c => '˛',
        _ => return Some(None),
    };
    Some(Some(c))
}

impl Keymap {
    pub fn new(names: &Names) -> Result<Keymap, String> {
        let x = xkbcommon_option().ok_or("libxkbcommon is not installed")?;
        let c = |s: &str| CString::new(s).unwrap_or_default();
        let (rules, model, layout, variant, options) = (
            c("evdev"),
            c(&names.model),
            c(&names.layout),
            c(&names.variant),
            c(&names.options),
        );
        unsafe {
            let ctx = (x.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_ENVIRONMENT_NAMES);
            if ctx.is_null() {
                return Err("xkb: no context".into());
            }
            let rn = xkb_rule_names {
                rules: rules.as_ptr(),
                model: model.as_ptr(),
                layout: layout.as_ptr(),
                variant: variant.as_ptr(),
                options: options.as_ptr(),
            };
            let keymap = (x.xkb_keymap_new_from_names)(
                ctx,
                &rn,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (x.xkb_context_unref)(ctx);
                return Err(format!("xkb: unknown layout {}", names.label()));
            }
            let state = (x.xkb_state_new)(keymap);
            let mut k = Keymap {
                x,
                ctx,
                keymap,
                state,
                shift_mask: 0,
                level3_mask: 0,
                lock_mask: 0,
                ralt_is_altgr: false,
                typing: HashMap::new(),
                names: names.clone(),
            };
            k.shift_mask = k.mask_of(super::keys::KEY_LEFTSHIFT);
            k.level3_mask = k.mask_of(super::keys::KEY_RIGHTALT);
            let lock = (x.xkb_keymap_mod_get_index)(keymap, c"Lock".as_ptr());
            k.lock_mask = if lock < 32 { 1 << lock } else { 0 };
            k.ralt_is_altgr = k.sym(super::keys::KEY_RIGHTALT, false, false, false) == ISO_LEVEL3_SHIFT;
            if !k.ralt_is_altgr {
                k.level3_mask = 0;
            }
            k.build_typing();
            Ok(k)
        }
    }

    /// The modifiers a key sets while it is held down.
    unsafe fn mask_of(&self, code: u16) -> u32 {
        let x = self.x;
        let st = (x.xkb_state_new)(self.keymap);
        (x.xkb_state_update_key)(st, code as u32 + XKB_OFFSET, xkb_key_direction::XKB_KEY_DOWN);
        let m = (x.xkb_state_serialize_mods)(st, xkb_state_component::XKB_STATE_MODS_DEPRESSED);
        (x.xkb_state_unref)(st);
        m
    }

    fn sym(&self, code: u16, shift: bool, altgr: bool, caps: bool) -> u32 {
        let x = self.x;
        let depressed =
            if shift { self.shift_mask } else { 0 } | if altgr { self.level3_mask } else { 0 };
        let locked = if caps { self.lock_mask } else { 0 };
        unsafe {
            (x.xkb_state_update_mask)(self.state, depressed, 0, locked, 0, 0, 0);
            (x.xkb_state_key_get_one_sym)(self.state, code as u32 + XKB_OFFSET)
        }
    }

    /// The character this key makes with Shift, AltGr and Caps Lock as given.
    pub fn char_of(&self, code: u16, shift: bool, altgr: bool, caps: bool) -> Typed {
        let sym = self.sym(code, shift, altgr, caps);
        if sym == 0 {
            return Typed::Nothing;
        }
        if let Some(d) = dead_char(sym) {
            return Typed::Dead(d);
        }
        let u = unsafe { (self.x.xkb_keysym_to_utf32)(sym) };
        match char::from_u32(u) {
            Some(c) if u != 0 => Typed::Char(c),
            _ => Typed::Nothing,
        }
    }

    fn build_typing(&mut self) {
        // fewest modifiers first: the first way found for a character is kept
        for (shift, altgr) in [(false, false), (true, false), (false, true), (true, true)] {
            if altgr && !self.ralt_is_altgr {
                continue;
            }
            for code in 1u16..=255 {
                if let Typed::Char(c) = self.char_of(code, shift, altgr, false) {
                    // the keypad makes digits too, but only with Num Lock: never typed there
                    if (71..=83).contains(&code) || code == 55 || code == 98 || c.is_control() {
                        continue;
                    }
                    self.typing.entry(c).or_insert(Stroke { code, shift, altgr });
                }
            }
        }
    }

    /// How to type this character on this layout, if a key makes it.
    pub fn stroke(&self, c: char) -> Option<Stroke> {
        self.typing.get(&c).copied()
    }
}

impl Drop for Keymap {
    fn drop(&mut self) {
        unsafe {
            (self.x.xkb_state_unref)(self.state);
            (self.x.xkb_keymap_unref)(self.keymap);
            (self.x.xkb_context_unref)(self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_everywhere() {
        let n = Names::parse("fr(oss)").unwrap();
        assert_eq!((n.layout.as_str(), n.variant.as_str()), ("fr", "oss"));
        assert_eq!(n.label(), "fr(oss)");
        assert_eq!(Names::parse("de+nodeadkeys").unwrap().variant, "nodeadkeys");
        assert_eq!(Names::parse("us,fr").unwrap().layout, "us");
        assert_eq!(Names::parse(" "), None);
        assert_eq!(Names::parse("fr;rm -rf"), None);
        let k = "[Layout]\nDisplayNames=,\nLayoutList=fr,us\nUse=true\nVariantList=azerty,\nOptions=grp:alt_shift_toggle\n";
        let n = from_kxkbrc(k).unwrap();
        assert_eq!((n.layout.as_str(), n.variant.as_str()), ("fr", "azerty"));
        assert_eq!(n.options, "grp:alt_shift_toggle");
        assert_eq!(from_kxkbrc("[Layout]\nUse=false\nLayoutList=fr\n"), None);
        let g = from_gsettings("[('xkb', 'de+nodeadkeys'), ('xkb', 'us')]\n").unwrap();
        assert_eq!((g.layout.as_str(), g.variant.as_str()), ("de", "nodeadkeys"));
        assert_eq!(from_gsettings("@a(ss) []\n"), None);
        let q = from_query("rules:      evdev\nmodel:      pc105\nlayout:     fr,us\nvariant:    oss,\n").unwrap();
        assert_eq!((q.layout.as_str(), q.variant.as_str(), q.model.as_str()), ("fr", "oss", "pc105"));
        let d = from_query("XKBMODEL=\"pc105\"\nXKBLAYOUT=\"be\"\nXKBVARIANT=\"\"\nXKBOPTIONS=\"\"\n").unwrap();
        assert_eq!(d.layout, "be");
    }

    /// Needs libxkbcommon and its layouts (any Linux desktop has them): skipped elsewhere.
    #[test]
    fn layouts_type_their_characters() {
        let Ok(us) = Keymap::new(&Names::parse("us").unwrap()) else { return };
        assert_eq!(us.char_of(30, false, false, false), Typed::Char('a'));
        assert_eq!(us.char_of(30, true, false, false), Typed::Char('A'));
        assert_eq!(us.char_of(30, false, false, true), Typed::Char('A'));
        assert_eq!(us.char_of(52, false, false, false), Typed::Char('.'));
        assert_eq!(us.stroke('?'), Some(Stroke { code: 53, shift: true, altgr: false }));
        assert!(!us.ralt_is_altgr);
        let Ok(fr) = Keymap::new(&Names::parse("fr").unwrap()) else { return };
        assert!(fr.ralt_is_altgr);
        assert_eq!(fr.char_of(16, false, false, false), Typed::Char('a')); // AZERTY: A where Q is
        assert_eq!(fr.char_of(11, false, true, false), Typed::Char('@'));
        assert_eq!(fr.char_of(26, false, false, false), Typed::Dead(Some('^')));
        assert_eq!(fr.stroke('é'), Some(Stroke { code: 3, shift: false, altgr: false }));
    }
}
