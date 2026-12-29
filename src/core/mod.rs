//! The typing logic, with no operating system in it: events in, actions out.
//!
//! `Typist` decides everything about what is typed: the memory of what was typed, when a
//! trigger is written, the wait on a trigger that starts a longer one, the misclick guess,
//! Backspace's undo, the completion shortcut (hold Ctrl and tap Space, Ctrl+Space again),
//! and which keys the list takes. It never touches the screen, the clipboard or a window:
//! it returns `Action`s, and the platform does them (`Platform`, see `perform`). What it
//! needs to know about the machine at the moment it decides (the time, the window in front,
//! the character a key makes) it asks through `Probe`.
//!
//! Keys are given as they were pressed (`Event::Key`), not already sorted into "a letter",
//! "the end of a word" or "the shortcut": what a key means depends on the state (Space ends
//! a word, or is the shortcut, or moves the list while Ctrl is held), so the sorting is
//! part of the decision. A key is a `Key` (see `key.rs` for the numbering every platform
//! shares).
//!
//! Everything here is plain Rust: it builds and its tests run on any system.

use crate::config::{self, Hotkey};
use crate::engine::{Engine, Guess};
use std::rc::Rc;

mod key;
#[cfg(test)]
mod tests;

pub use key::Key;

/// Ctrl+Space with several matches: the list shows only if Ctrl is still held this long
/// after, so a quick tap never flashes it.
pub const LIST_DELAY_MS: u32 = 150;
/// After this long without a key, what was typed before no longer counts: the caret may
/// have moved in ways we cannot see.
pub const FORGET_MS: u64 = 120_000;
/// Ctrl+Space again within this long after it wrote, with nothing in between: the next one.
pub const RETAP_MS: u64 = 30_000;
/// The "can't switch" note stays this long after Ctrl is let go, so it can be read.
pub const NOTE_MS: u32 = 2000;
/// A trigger whose last letter was made with a dead key: that letter goes to the
/// application first (its dead key is still waiting there), and the text follows this
/// much later.
pub const JOINED_MS: u32 = 30;
pub const CANNOT: &str = "Can't switch here: Ctrl+Z, then Ctrl+Space";
/// A first write a plain box refused (see `direct`): nothing to take back.
pub const NOT_WRITTEN: &str = "Nothing written: try again";
/// Left and right Shift, Ctrl, Alt, Win: the keys we track by hand.
pub const MODIFIERS: [Key; 8] = [
    Key::LEFT_SHIFT,
    Key::RIGHT_SHIFT,
    Key::LEFT_CTRL,
    Key::RIGHT_CTRL,
    Key::LEFT_ALT,
    Key::RIGHT_ALT,
    Key::LEFT_WIN,
    Key::RIGHT_WIN,
];

/// What the list shows when a plain box refuses a write (see `Event::Refused`).
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub cands: Vec<usize>,
    pub idx: usize,
    pub typed: String,
    pub note: &'static str,
}

/// The character a key makes, as the platform's keyboard layout says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Typed {
    Char(char),
    /// A dead key (^ on a French keyboard): it joins the next character, if it can. `None`
    /// when the layout said "dead" but gave no character.
    Dead(Option<char>),
    Nothing,
}

/// The list window, as it is now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum List {
    Closed,
    /// The big list, with its search field (`..help`, a misclick with several guesses).
    Big,
    /// The completion shortcut's small list near the caret (or its note).
    Compact,
}

/// The core's one-shot timers. The platform starts one when asked and gives
/// `Event::Timer` back once, when it is due (a new start replaces the old).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timer {
    /// The wait on a trigger that starts a longer one (`.cb` before `.cbip`).
    Pending,
    /// Show the small list, if Ctrl is still held.
    List,
    /// Close the small list's note.
    Note,
}

/// What the core asks of the machine while it decides. Asked at the moment it decides, on
/// the thread that decides.
pub trait Probe {
    /// Milliseconds, never going back.
    fn now(&mut self) -> u64;
    /// The window in front (any number that tells windows apart, 0 for none).
    fn window(&mut self) -> isize;
    /// The control with the keyboard focus inside that window (0 when unknown). A new text
    /// box in the same window means the caret is somewhere else.
    fn focus(&mut self, window: isize) -> isize;
    /// Which modifier keys are down right now, in the order of `MODIFIERS`.
    fn mods(&mut self) -> [bool; 8];
    /// The character this key makes in the window in front, with Shift and AltGr as given.
    /// Must leave the keyboard's own state alone (dead keys still work for the application).
    fn char_of(&mut self, key: Key, scan: u32, shift: bool, altgr: bool) -> Typed;
    /// The list window, as it is now.
    fn list(&mut self) -> List;
    /// The program that owns this window: its file name (Windows: "RustDesk.exe"), empty
    /// when unknown. Asked for every key, so the platform keeps the last answer.
    fn app(&mut self, window: isize) -> String;
}

/// Something that happened, for the core to decide on.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A real key went down or up (not one we sent ourselves).
    Key { key: Key, scan: u32, down: bool },
    /// A mouse button went down; `on_list` when it was on the list's panel.
    Click { on_list: bool },
    /// A timer the core started is due.
    Timer(Timer),
    /// A write that lifted modifier keys has gone out in full (its last key came back):
    /// those still held go back down.
    JobEnd,
    /// The big list wrote this snippet (Enter, Tab, a click on a row).
    ListChose(usize),
    /// The big list closed without a choice; the text to put back, if any.
    ListCancelled(Option<String>),
    /// Ctrl+Space again: what it wrote cannot be found before the caret (the look made on
    /// `Action::LookForWritten`).
    NotFound,
    /// Ctrl+Space again: what it wrote could not be selected when the switch went out.
    /// Nothing was touched.
    SwitchFailed,
    /// A plain box refused a write: nothing was written.
    Refused(Refused),
}

/// What is taken away before the new text goes in.
#[derive(Debug, Clone, PartialEq)]
pub enum Erase {
    Nothing,
    /// This many Backspaces: the typed letters (counted one by one as they came), or a
    /// one-line text we wrote (see `simple`).
    Back(usize),
    /// Find this text (what we wrote, just before the caret) and select it, so the paste
    /// goes over it. If it cannot be found as it is, nothing at all is written.
    Select(String),
}

/// How the new text goes in.
#[derive(Debug, Clone, PartialEq)]
pub enum Put {
    /// At once, as a paste does (with the clipboard put back after). If the clipboard
    /// cannot be had, typed instead, line breaks as Enter when `enter_newline`, else
    /// Shift+Enter.
    Paste { text: String, enter_newline: bool },
    /// Typed key by key.
    Type(String),
}

/// What goes after the new text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tail {
    None,
    /// A character, typed.
    Char(char),
    /// A key tapped (the Space, Enter or Tab that ended the trigger).
    Key(Key),
}

/// One write: sent as one job, so nothing typed meanwhile lands in the middle of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    /// Modifier keys held by the user: lifted first (Ctrl+Backspace is not what the
    /// application must see), and marked at the end so `Event::JobEnd` comes back.
    pub lift: Vec<Key>,
    pub erase: Erase,
    /// The text the erase takes away, as typed, and what the list shows if it cannot be
    /// replaced: a plain box (Edit, RichEdit) is written into directly instead of keys
    /// and clipboard, or not at all (`Event::Refused`).
    pub replaces: Option<(String, Refused)>,
    pub put: Put,
    pub tail: Tail,
}

/// A key while the big list is open.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ListKey {
    /// Arrows, Page Up and Down, Enter and Tab.
    Nav(Key),
    Char(char),
    /// Backspace; with Ctrl, the whole search.
    Back { whole: bool },
    /// Escape: closed, what was typed goes back (`Event::ListCancelled`).
    Cancel,
    /// Closed without a word (Alt or Win went to the application).
    Close,
}

/// What the core wants done, in this order.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Write(Write),
    /// Put these modifier keys back down: the user is still holding them.
    Press(Vec<Key>),
    /// Erase `delete` typed characters, then open the big list: `preset` instead of the
    /// search when given, a note above it, and `restore` to type back if it is cancelled.
    OpenList {
        delete: usize,
        preset: Option<Vec<usize>>,
        note: Option<String>,
        restore: Option<String>,
    },
    ListKey(ListKey),
    /// The small list near the caret, on the choice's current row (ask `Typist::choice_sel`
    /// once the caret is found: keys may have moved it meanwhile; no choice any more, no
    /// list). `typed` is lit in each row.
    ShowChoice {
        cands: Vec<usize>,
        typed: String,
        note: Option<&'static str>,
    },
    /// The small list on `sel`, with a note, though no choice is open (it closes on
    /// `Timer::Note`).
    ShowNote {
        cands: Vec<usize>,
        sel: usize,
        typed: String,
        note: &'static str,
    },
    NoteChoice(&'static str),
    MoveChoice(usize),
    HideList,
    StartTimer(Timer, u32),
    StopTimer(Timer),
    /// Ctrl+Space again over a text Backspaces cannot take back: look now whether it can be
    /// found before the caret (`Typist::over_text`); if not, `Event::NotFound`.
    LookForWritten,
}

/// The answer to an event.
#[derive(Debug, Default)]
pub struct Out {
    /// A key the core has taken: the application must not get it.
    pub swallow: bool,
    pub actions: Vec<Action>,
    /// Snippets written, for the use counts.
    pub used: Vec<usize>,
}

/// What a platform does with the core's actions (see `perform`). Windows: `app::Win`.
pub trait Platform {
    fn write(&mut self, w: Write);
    fn press(&mut self, keys: Vec<Key>);
    fn open_list(
        &mut self,
        delete: usize,
        preset: Option<Vec<usize>>,
        note: Option<String>,
        restore: Option<String>,
    );
    fn list_key(&mut self, k: ListKey);
    fn show_choice(&mut self, cands: Vec<usize>, typed: String, note: Option<&'static str>);
    fn show_note(&mut self, cands: Vec<usize>, sel: usize, typed: String, note: &'static str);
    fn note_choice(&mut self, note: &'static str);
    fn move_choice(&mut self, sel: usize);
    fn hide_list(&mut self);
    fn start_timer(&mut self, t: Timer, ms: u32);
    fn stop_timer(&mut self, t: Timer);
    fn look_for_written(&mut self);
}

/// Do the actions, in order.
pub fn perform(p: &mut dyn Platform, actions: Vec<Action>) {
    for a in actions {
        match a {
            Action::Write(w) => p.write(w),
            Action::Press(keys) => p.press(keys),
            Action::OpenList {
                delete,
                preset,
                note,
                restore,
            } => p.open_list(delete, preset, note, restore),
            Action::ListKey(k) => p.list_key(k),
            Action::ShowChoice { cands, typed, note } => p.show_choice(cands, typed, note),
            Action::ShowNote {
                cands,
                sel,
                typed,
                note,
            } => p.show_note(cands, sel, typed, note),
            Action::NoteChoice(n) => p.note_choice(n),
            Action::MoveChoice(sel) => p.move_choice(sel),
            Action::HideList => p.hide_list(),
            Action::StartTimer(t, ms) => p.start_timer(t, ms),
            Action::StopTimer(t) => p.stop_timer(t),
            Action::LookForWritten => p.look_for_written(),
        }
    }
}

/// How many characters the application holds for this text, typed or pasted.
pub fn typed_len(s: &str) -> usize {
    s.chars().filter(|c| *c != '\r').count()
}

/// Can Backspaces take this text back? One line, and every character one grapheme the
/// application counts as one: no tab or control, nothing above U+FFFF (emoji), no
/// combining mark, variation selector or joiner.
pub fn simple(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| {
            let u = c as u32;
            !(c.is_control()
                || u > 0xFFFF
                || (0x0300..=0x036F).contains(&u)
                || (0x1AB0..=0x1AFF).contains(&u)
                || (0x1DC0..=0x1DFF).contains(&u)
                || (0x20D0..=0x20FF).contains(&u)
                || (0xFE20..=0xFE2F).contains(&u)
                || (0xFE00..=0xFE0F).contains(&u)
                || (0x200B..=0x200F).contains(&u)
                || (0xD800..=0xDFFF).contains(&u))
        })
}

enum Last {
    None,
    /// A one-line snippet was written: Backspace brings back what was typed. Only after a
    /// `simple` text. Several lines may be held as paragraphs or a list, and one Backspace
    /// can take a whole emoji where we count several characters: the length on screen is
    /// not known, and Backspaces could eat text that is not ours.
    Expanded { typed: String, inserted: usize },
}

/// What Ctrl+Space wrote last, to put the next one in its place if it is pressed again
/// straight away (see `Typist::retap`).
struct Written {
    text: String,
    /// What had been typed, which it replaced (Backspace's undo brings it back).
    typed: String,
    cands: Vec<usize>,
    idx: usize,
    at: u64,
}

/// The completion shortcut found several snippets. Nothing is written until the choice is
/// made, like Alt+Tab: Space while Ctrl is held moves on, letting go of Ctrl writes it.
struct Choice {
    /// How many typed characters the chosen snippet replaces.
    len: usize,
    cands: Vec<usize>,
    idx: usize,
    /// The window it will be written into.
    fg: isize,
    /// The shortcut has Ctrl, Alt or Win: letting go of it writes. Without one (`f9`)
    /// the list opens at once and Enter writes.
    hold: bool,
    shown: bool,
    /// Ctrl+Space again: the choice replaces what it wrote, instead of typed letters.
    over: Option<Written>,
    /// What it wrote cannot be found as it was: nothing will be written.
    cannot: bool,
}

impl Choice {
    fn step(&mut self, back: bool) {
        let n = self.cands.len();
        self.idx = if back { (self.idx + n - 1) % n } else { (self.idx + 1) % n };
    }
}

/// What a key does while a choice is open.
#[derive(Debug, PartialEq)]
enum Pick {
    Next,
    Prev,
    Write,
    Cancel,
    /// Not ours: the choice is dropped and the key goes on as usual.
    Other,
}

fn pick(hold: bool, hotkey: Key, vk: Key, shift: bool, hotkey_shift: bool) -> Pick {
    match vk {
        Key::ESCAPE => Pick::Cancel,
        _ if vk == hotkey => {
            if shift && !hotkey_shift {
                Pick::Prev
            } else {
                Pick::Next
            }
        }
        Key::ENTER | Key::TAB if !hold => Pick::Write,
        Key::DOWN if !hold => Pick::Next,
        Key::UP if !hold => Pick::Prev,
        _ => Pick::Other,
    }
}

fn mod_index(vk: Key) -> Option<usize> {
    match vk {
        Key::SHIFT => Some(0),
        Key::CTRL => Some(2),
        Key::ALT => Some(4),
        v => MODIFIERS.iter().position(|m| *m == v),
    }
}

fn compose(dead: char, c: char) -> Option<char> {
    let table: &[(char, &str, &str)] = &[
        ('^', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
        ('¨', "aeiouyAEIOU", "äëïöüÿÄËÏÖÜ"),
        ('`', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
        ('´', "aeiouyAEIOUY", "áéíóúýÁÉÍÓÚÝ"),
        ('~', "anoANO", "ãñõÃÑÕ"),
        // the US International keyboard's own dead keys
        ('\'', "aeiouycAEIOUYC", "áéíóúýçÁÉÍÓÚÝÇ"),
        ('"', "aeiouyAEIOU", "äëïöüÿÄËÏÖÜ"),
    ];
    if c == ' ' {
        return Some(dead);
    }
    table.iter().find(|t| t.0 == dead).and_then(|t| {
        t.1.chars()
            .position(|x| x == c)
            .and_then(|i| t.2.chars().nth(i))
    })
}

pub struct Typist {
    engine: Rc<Engine>,
    hotkey: Option<Hotkey>,
    paused: bool,
    /// What was typed since the caret last moved somewhere we cannot follow.
    buf: Vec<char>,
    /// Where the run typed by hand starts in `buf`. Everything before it Snippets wrote
    /// itself (pasted, or typed back): its length on screen is not known for sure, so the
    /// completion shortcut never replaces it, only keys seen one by one.
    typed_from: usize,
    mods: [bool; 8],
    /// Modifier keys our last job lifted, to put back down if they are still held.
    released: Vec<Key>,
    last_fg: isize,
    /// The control with the keyboard focus inside that window.
    last_focus: isize,
    last_key: u64,
    last: Last,
    choice: Option<Choice>,
    last_write: Option<Written>,
    pending: Option<crate::engine::Match>,
    /// After an undo: the next space must not expand the same word again.
    suppress: bool,
    dead: Option<char>,
    /// The answer being built.
    out: Out,
    /// The list was closed while deciding this event (the platform has not done it yet).
    hid: bool,
    /// The window in front belongs to a program in `skip_apps` (remote control, virtual
    /// machine): every key goes on untouched and nothing is remembered.
    skipping: bool,
}

impl Default for Typist {
    fn default() -> Self {
        Typist::new()
    }
}

impl Typist {
    /// No snippets and no shortcut until `set_config`.
    pub fn new() -> Typist {
        Typist {
            engine: Rc::new(Engine::new(config::Config::default())),
            hotkey: None,
            paused: false,
            buf: Vec::new(),
            typed_from: 0,
            mods: [false; 8],
            released: Vec::new(),
            last_fg: 0,
            last_focus: 0,
            last_key: 0,
            last: Last::None,
            choice: None,
            last_write: None,
            pending: None,
            suppress: false,
            dead: None,
            out: Out::default(),
            hid: false,
            skipping: false,
        }
    }

    // ── what the platform may ask ───────────────────────────────────────────────────

    pub fn engine(&self) -> Rc<Engine> {
        self.engine.clone()
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// The row the open choice is on, if a choice is open.
    pub fn choice_sel(&self) -> Option<usize> {
        self.choice.as_ref().map(|c| c.idx)
    }

    /// What Ctrl+Space again is about to replace, while that choice is open.
    pub fn over_text(&self) -> Option<String> {
        self.choice
            .as_ref()
            .and_then(|c| c.over.as_ref().map(|w| w.text.clone()))
    }

    // ── what the platform tells ─────────────────────────────────────────────────────

    /// New settings: what was typed before no longer counts.
    pub fn set_config(&mut self, cfg: config::Config) -> Out {
        self.hotkey = Hotkey::parse(&cfg.settings.complete_shortcut);
        self.engine = Rc::new(Engine::new(cfg));
        self.reset();
        self.take(false)
    }

    pub fn set_paused(&mut self, paused: bool) -> Out {
        self.paused = paused;
        self.reset();
        self.take(false)
    }

    /// Something happened that the platform could not follow (a key the desktop repeats at
    /// its own pace, keys lost on the way): what was typed before no longer counts.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn forget(&mut self) -> Out {
        self.reset();
        self.take(false)
    }

    /// Read which modifiers are down (at start).
    pub fn sync_mods(&mut self, p: &mut dyn Probe) {
        self.mods = p.mods();
    }

    pub fn handle(&mut self, ev: Event, p: &mut dyn Probe) -> Out {
        self.hid = false;
        let swallow = match ev {
            Event::Key { key, scan, down } => self.key(key, scan, down, p),
            Event::Click { on_list } => {
                self.click(on_list, p);
                false
            }
            Event::Timer(Timer::Pending) => {
                // The window changed to one left alone, or the focus went somewhere else
                // with no key and no click (a dialog that opens by itself): what was typed
                // is not there, so write nothing.
                let fg = p.window();
                let moved = fg != self.last_fg || p.focus(fg) != self.last_focus;
                if self.skipped(p) || moved {
                    self.reset();
                } else if let Some(m) = self.pending.take() {
                    let w = self.expand(m.snippet, m.len, m.len, Tail::None);
                    self.out.actions.push(Action::Write(w));
                }
                false
            }
            Event::Timer(Timer::List) => {
                self.list_due(p);
                false
            }
            Event::Timer(Timer::Note) => {
                if self.choice.is_none() && p.list() == List::Compact {
                    self.hide();
                }
                false
            }
            Event::JobEnd => {
                self.repress();
                false
            }
            Event::ListChose(snippet) => {
                self.list_chose(snippet);
                false
            }
            Event::ListCancelled(text) => {
                if let Some(text) = text {
                    self.push_text(&text);
                    self.suppress = true;
                    self.out.actions.push(Action::Write(Write {
                        lift: Vec::new(),
                        erase: Erase::Nothing,
                        replaces: None,
                        put: Put::Type(text),
                        tail: Tail::None,
                    }));
                }
                false
            }
            Event::NotFound => {
                self.cannot();
                false
            }
            Event::SwitchFailed => {
                self.switch_failed();
                false
            }
            Event::Refused(r) => {
                self.forget_write();
                self.out.actions.push(Action::ShowNote {
                    cands: r.cands,
                    sel: r.idx,
                    typed: r.typed,
                    note: r.note,
                });
                self.out.actions.push(Action::StartTimer(Timer::Note, NOTE_MS));
                false
            }
        };
        self.take(swallow)
    }

    /// Is the window in front one of the programs left alone? On a change into or out of
    /// one, what was typed before no longer counts.
    fn skipped(&mut self, p: &mut dyn Probe) -> bool {
        let fg = p.window();
        let skip = config::skips(&self.engine.cfg.settings.skip_apps, &p.app(fg));
        if skip != self.skipping {
            self.skipping = skip;
            self.reset();
            if skip && p.list() != List::Closed {
                self.hide();
            }
        }
        skip
    }

    fn take(&mut self, swallow: bool) -> Out {
        let mut out = std::mem::take(&mut self.out);
        out.swallow = swallow;
        out
    }

    // ── deciding ────────────────────────────────────────────────────────────────────

    fn held(&self) -> (bool, bool, bool, bool) {
        let m = &self.mods;
        (m[2] || m[3], m[4] || m[5], m[0] || m[1], m[6] || m[7])
    }

    fn held_vks(&self) -> Vec<Key> {
        MODIFIERS
            .iter()
            .zip(self.mods)
            .filter(|(_, d)| *d)
            .map(|(v, _)| *v)
            .collect()
    }

    /// Our job has been typed in full. Whatever modifier it lifted and is still held
    /// goes back down, so a held Ctrl is a held Ctrl again for the application.
    fn repress(&mut self) {
        let still: Vec<Key> = std::mem::take(&mut self.released)
            .into_iter()
            .filter(|vk| {
                MODIFIERS
                    .iter()
                    .position(|m| m == vk)
                    .map_or(false, |i| self.mods[i])
            })
            .collect();
        if !still.is_empty() {
            self.out.actions.push(Action::Press(still));
        }
    }

    fn hide(&mut self) {
        self.out.actions.push(Action::HideList);
        self.hid = true;
    }

    fn cancel_pending(&mut self) {
        if self.pending.take().is_some() {
            self.out.actions.push(Action::StopTimer(Timer::Pending));
        }
    }

    fn bump(&mut self, snippet: usize) {
        if snippet < self.engine.cfg.snippets.len() {
            self.out.used.push(snippet);
        }
    }

    /// The last thing we wrote is now final: forget how to take it back.
    fn settle(&mut self) {
        self.last = Last::None;
    }

    fn reset(&mut self) {
        self.cancel_pending();
        self.drop_choice();
        self.last_write = None;
        self.settle();
        self.clear_buf();
        self.suppress = false;
        self.dead = None;
    }

    fn clear_buf(&mut self) {
        self.buf.clear();
        self.typed_from = 0;
    }

    /// Keep only the first `keep` characters of what was typed.
    fn trim(&mut self, keep: usize) {
        self.buf.truncate(keep);
        self.typed_from = self.typed_from.min(self.buf.len());
    }

    fn enter_newline(&self) -> bool {
        self.engine.cfg.settings.newline == "enter"
    }

    /// Text we put in ourselves: it goes before the hand-typed run.
    fn push_text(&mut self, text: &str) {
        self.buf.extend(text.chars().filter(|c| *c != '\r'));
        self.typed_from = self.buf.len();
        if self.buf.len() > 600 {
            let cut = self.buf.len() - 400;
            self.buf.drain(..cut);
            self.typed_from = self.typed_from.saturating_sub(cut);
        }
    }

    /// Turn the key into the character it types in the window in front, and whether a dead
    /// key before it is part of it (the application then still holds that dead key).
    fn translate(&mut self, vk: Key, scan: u32, p: &mut dyn Probe) -> Option<(char, bool)> {
        if vk == Key::PACKET {
            return char::from_u32(scan).map(|c| (c, false));
        }
        let (ctrl, alt, shift, _) = self.held();
        let c = match p.char_of(vk, scan, shift, ctrl && alt) {
            Typed::Dead(d) => {
                // the application now holds the dead key, and it would swallow the first
                // Backspace of a write: a trigger still waiting is not written
                self.cancel_pending();
                self.dead = d;
                return None;
            }
            Typed::Nothing => return None,
            Typed::Char(c) => c,
        };
        if let Some(d) = self.dead.take() {
            if let Some(joined) = compose(d, c) {
                return Some((joined, true));
            }
            self.buf.push(d);
        }
        Some((c, false))
    }

    /// Replace the last `len` typed characters by a snippet. `on_screen` says how many of
    /// them the application already has (the key being handled may not have reached it).
    fn expand(&mut self, snippet: usize, len: usize, on_screen: usize, tail: Tail) -> Write {
        let text = self.engine.cfg.snippets[snippet].text.clone();
        let mut typed: String = self.buf[self.buf.len() - len..].iter().collect();
        let held = self.held_vks();
        self.released.clone_from(&held);
        let replaces = (
            typed.chars().take(on_screen).collect::<String>(),
            Refused {
                cands: vec![snippet],
                idx: 0,
                typed: typed.clone(),
                note: NOT_WRITTEN,
            },
        );
        let mut inserted = typed_len(&text);
        let enter_newline = self.enter_newline();
        self.trim(self.buf.len() - len);
        self.push_text(&text);
        let mut undoable = simple(&text);
        match tail {
            Tail::None => {}
            Tail::Char(c) => {
                self.push_text(&c.to_string());
                typed.push(c);
                inserted += 1;
            }
            Tail::Key(Key::SPACE) => {
                self.push_text(" ");
                typed.push(' ');
                inserted += 1;
            }
            Tail::Key(_) => {
                self.clear_buf();
                undoable = false;
            }
        }
        self.bump(snippet);
        self.last = if undoable {
            Last::Expanded { typed, inserted }
        } else {
            Last::None
        };
        Write {
            lift: held,
            erase: Erase::Back(on_screen),
            replaces: Some(replaces),
            put: Put::Paste {
                text,
                enter_newline,
            },
            tail,
        }
    }

    /// Backspace right after we wrote something: take it back.
    fn undo(&mut self) -> Option<Write> {
        let (typed, inserted) = match &self.last {
            Last::Expanded { typed, inserted } => (typed.clone(), *inserted),
            Last::None => return None,
        };
        self.last = Last::None;
        let held = self.held_vks();
        self.released.clone_from(&held);
        self.trim(self.buf.len().saturating_sub(inserted));
        self.push_text(&typed);
        self.suppress = true;
        Some(Write {
            lift: held,
            erase: Erase::Back(inserted),
            replaces: None,
            put: Put::Type(typed),
            tail: Tail::None,
        })
    }

    /// The completion shortcut: finish what is being typed. One match is written at once;
    /// several open a choice (see `Choice`). Nothing matches: the key is not ours.
    fn complete(&mut self, h: Hotkey, p: &mut dyn Probe) -> bool {
        self.cancel_pending();
        self.drop_choice();
        if let Some(w) = self.last_write.take() {
            let now = p.now();
            if now.saturating_sub(w.at) <= RETAP_MS && w.cands.len() > 1 {
                return self.retap(h, w, p);
            }
        }
        let Some((len, cands)) = self.engine.completion(&self.buf, self.typed_from) else {
            return false;
        };
        let typed: String = self.buf[self.buf.len() - len..].iter().collect();
        let text = &self.engine.cfg.snippets[cands[0]].text;
        if cands.len() == 1 && typed_len(text) == len && text.to_lowercase() == typed.to_lowercase()
        {
            return false; // already written in full, nothing else starts like it
        }
        self.settle();
        if cands.len() == 1 {
            let w = self.write_completion(len, cands, 0, p);
            self.out.actions.push(Action::Write(w));
            return true;
        }
        let hold = h.ctrl || h.alt || h.win;
        let fg = p.window();
        self.choice = Some(Choice {
            len,
            cands,
            idx: 0,
            fg,
            hold,
            shown: false,
            over: None,
            cannot: false,
        });
        // Without a modifier to hold, the list opens at once. Either way the platform
        // opens it later, never while deciding (finding the caret can take a moment).
        self.out.actions.push(Action::StartTimer(
            Timer::List,
            if hold { LIST_DELAY_MS } else { 1 },
        ));
        true
    }

    /// Ctrl+Space again, straight after it wrote: a choice on the next one, which will
    /// replace what it wrote. A quick tap writes it when Ctrl is let go, so tap after tap
    /// goes through them one by one; holding Ctrl shows the list first. What it wrote is
    /// taken back with Backspaces only when they are safe (`simple`); otherwise the
    /// platform finds it (Windows: UI Automation), and if it cannot be, nothing is written
    /// (a note says so). That look starts now, so the note can show in time.
    fn retap(&mut self, h: Hotkey, w: Written, p: &mut dyn Probe) -> bool {
        let hold = h.ctrl || h.alt || h.win;
        let fg = p.window();
        let idx = (w.idx + 1) % w.cands.len();
        let check = !simple(&w.text);
        self.choice = Some(Choice {
            len: 0,
            cands: w.cands.clone(),
            idx,
            fg,
            hold,
            shown: false,
            over: Some(w),
            cannot: false,
        });
        self.out.actions.push(Action::StartTimer(
            Timer::List,
            if hold { LIST_DELAY_MS } else { 1 },
        ));
        if check {
            self.out.actions.push(Action::LookForWritten);
        }
        true
    }

    /// Put the choice's snippet in place of what Ctrl+Space wrote, `w`.
    fn write_over(&mut self, w: Written, idx: usize, p: &mut dyn Probe) -> Write {
        let snippet = w.cands[idx];
        let next = self.engine.cfg.snippets[snippet].text.clone();
        let held = self.held_vks();
        self.released.clone_from(&held);
        let erase = if simple(&w.text) {
            Erase::Back(w.text.chars().count())
        } else {
            Erase::Select(w.text.clone())
        };
        let replaces = (
            w.text.clone(),
            Refused {
                cands: w.cands.clone(),
                idx: w.idx,
                typed: w.typed.clone(),
                note: CANNOT,
            },
        );
        let inserted = typed_len(&next);
        let enter_newline = self.enter_newline();
        let wlen = w.text.chars().filter(|c| *c != '\r').count();
        self.trim(self.buf.len().saturating_sub(wlen));
        self.push_text(&next);
        self.bump(snippet);
        self.last = if simple(&next) {
            Last::Expanded {
                typed: w.typed.clone(),
                inserted,
            }
        } else {
            Last::None
        };
        self.last_write = Some(Written {
            text: next.clone(),
            typed: w.typed,
            cands: w.cands,
            idx,
            at: p.now(),
        });
        Write {
            lift: held,
            erase,
            replaces: Some(replaces),
            put: Put::Paste {
                text: next,
                enter_newline,
            },
            tail: Tail::None,
        }
    }

    /// What it wrote cannot be found as it was: the list says so, and nothing is written.
    fn cannot(&mut self) {
        let Some(c) = self.choice.as_mut() else { return };
        c.cannot = true;
        if c.shown {
            self.out.actions.push(Action::NoteChoice(CANNOT));
            return;
        }
        c.shown = true;
        let typed = c.over.as_ref().map(|w| w.typed.clone()).unwrap_or_default();
        let cands = c.cands.clone();
        self.out.actions.push(Action::ShowChoice {
            cands,
            typed,
            note: Some(CANNOT),
        });
    }

    /// The switch found nothing to replace when it came to it: what we believed is on
    /// screen is not, so forget it. The list shows the note for a moment.
    fn switch_failed(&mut self) {
        let Some(w) = self.last_write.take() else { return };
        self.last = Last::None;
        self.clear_buf();
        self.out.actions.push(Action::ShowNote {
            cands: w.cands,
            sel: w.idx,
            typed: w.typed,
            note: CANNOT,
        });
        self.out.actions.push(Action::StartTimer(Timer::Note, NOTE_MS));
    }

    /// A write did not happen: no Ctrl+Space again over it, no Backspace undo, and what
    /// was typed before it is no longer known.
    fn forget_write(&mut self) {
        self.last_write = None;
        self.last = Last::None;
        self.clear_buf();
    }

    /// Delete the typed prefix (only that), then one paste.
    fn write_completion(
        &mut self,
        len: usize,
        cands: Vec<usize>,
        idx: usize,
        p: &mut dyn Probe,
    ) -> Write {
        let snippet = cands[idx];
        let len = len.min(self.buf.len() - self.typed_from);
        let text = self.engine.cfg.snippets[snippet].text.clone();
        let typed: String = self.buf[self.buf.len() - len..].iter().collect();
        let held = self.held_vks();
        self.released.clone_from(&held);
        let replaces = (
            typed.clone(),
            Refused {
                cands: cands.clone(),
                idx,
                typed: typed.clone(),
                note: NOT_WRITTEN,
            },
        );
        let inserted = typed_len(&text);
        let enter_newline = self.enter_newline();
        self.trim(self.buf.len() - len);
        self.push_text(&text);
        self.bump(snippet);
        self.last = if simple(&text) {
            Last::Expanded {
                typed: typed.clone(),
                inserted,
            }
        } else {
            Last::None
        };
        self.last_write = Some(Written {
            text: text.clone(),
            typed,
            cands,
            idx,
            at: p.now(),
        });
        Write {
            lift: held,
            erase: Erase::Back(len),
            replaces: Some(replaces),
            put: Put::Paste {
                text,
                enter_newline,
            },
            tail: Tail::None,
        }
    }

    /// The big list wrote a snippet.
    fn list_chose(&mut self, snippet: usize) {
        let Some(text) = self.engine.cfg.snippets.get(snippet).map(|s| s.text.clone()) else {
            return;
        };
        let held = self.held_vks();
        self.released.clone_from(&held);
        let inserted = typed_len(&text);
        let enter_newline = self.enter_newline();
        self.settle();
        self.push_text(&text);
        self.bump(snippet);
        if simple(&text) {
            self.last = Last::Expanded {
                typed: String::new(),
                inserted,
            };
        }
        self.out.actions.push(Action::Write(Write {
            lift: held,
            erase: Erase::Nothing,
            replaces: None,
            put: Put::Paste {
                text,
                enter_newline,
            },
            tail: Tail::None,
        }));
    }

    /// Close the choice without writing anything.
    fn drop_choice(&mut self) {
        if let Some(c) = self.choice.take() {
            self.out.actions.push(Action::StopTimer(Timer::List));
            if c.shown {
                self.hide();
            }
        }
    }

    /// Write the snippet the choice is on, if we are still in the window it was made in.
    fn commit_choice(&mut self, p: &mut dyn Probe) {
        let Some(c) = self.choice.as_mut() else { return };
        if c.cannot {
            // nothing is written; the note stays a moment so it can be read
            self.choice = None;
            self.out.actions.push(Action::StopTimer(Timer::List));
            self.out.actions.push(Action::StartTimer(Timer::Note, NOTE_MS));
            return;
        }
        let (len, idx, fg) = (c.len, c.idx, c.fg);
        let over = c.over.take();
        let cands = c.cands.clone();
        self.drop_choice();
        if p.window() != fg {
            return;
        }
        let w = match over {
            Some(w) => self.write_over(w, idx, p),
            None => self.write_completion(len, cands, idx, p),
        };
        self.out.actions.push(Action::Write(w));
    }

    /// Are the shortcut's Ctrl, Alt and Win (those it has) all still down?
    fn hold_down(&self, h: Hotkey) -> bool {
        let (ctrl, alt, _, win) = self.held();
        (!h.ctrl || ctrl) && (!h.alt || alt) && (!h.win || win)
    }

    /// A modifier went up. Letting go of the shortcut's modifier writes the one shown.
    fn let_go(&mut self, p: &mut dyn Probe) {
        let Some(h) = self.hotkey else { return };
        let Some(c) = self.choice.as_ref() else { return };
        if !c.hold || self.hold_down(h) {
            return;
        }
        self.commit_choice(p);
    }

    /// A key while the choice is open. None: not ours, the choice is gone and the key
    /// goes on as usual.
    fn choosing(&mut self, vk: Key, shift: bool, p: &mut dyn Probe) -> Option<bool> {
        let h = self.hotkey?;
        let c = self.choice.as_mut()?;
        match pick(c.hold, h.key, vk, shift, h.shift) {
            k @ (Pick::Next | Pick::Prev) => {
                c.step(k == Pick::Prev);
                if c.shown {
                    let idx = c.idx;
                    self.out.actions.push(Action::MoveChoice(idx));
                }
                Some(true)
            }
            Pick::Write => {
                self.commit_choice(p);
                Some(true)
            }
            Pick::Cancel => {
                self.drop_choice();
                Some(true)
            }
            Pick::Other => {
                self.drop_choice();
                None
            }
        }
    }

    /// `Timer::List`: Ctrl is still held after the short wait, show the list.
    fn list_due(&mut self, p: &mut dyn Probe) {
        let Some(h) = self.hotkey else { return };
        let held = self.hold_down(h);
        let Some(c) = self.choice.as_mut() else { return };
        if c.shown || !held || p.window() != c.fg {
            return;
        }
        c.shown = true;
        let typed: String = match &c.over {
            Some(w) => w.typed.clone(),
            None => self.buf[self.buf.len().saturating_sub(c.len)..].iter().collect(),
        };
        let note = c.cannot.then_some(CANNOT);
        let cands = c.cands.clone();
        self.out
            .actions
            .push(Action::ShowChoice { cands, typed, note });
    }

    /// Space, Enter or Tab: the end of a word.
    fn terminator(&mut self, vk: Key) -> bool {
        if let Some(d) = self.dead.take() {
            // the application puts the dead key's own sign in: alone for Space, and before
            // the line break or the tab for the others
            if vk == Key::SPACE {
                return self.typed_char(d, true);
            }
            self.reset();
            return false;
        }
        let pend = self.pending.take();
        if pend.is_some() {
            self.out.actions.push(Action::StopTimer(Timer::Pending));
        }
        self.settle();
        if !self.suppress {
            let mut target: Option<(usize, usize)> = pend.map(|p| (p.snippet, p.len));
            if target.is_none() && self.engine.cfg.settings.expand == "space" {
                target = self
                    .engine
                    .exact_at_end(&self.buf)
                    .map(|m| (m.snippet, m.len));
            }
            if target.is_none() {
                let ws = Engine::last_word(&self.buf);
                let len = self.buf.len() - ws;
                match self.engine.autocorrect(&self.buf[ws..]) {
                    Guess::One { snippet, .. } => target = Some((snippet, len)),
                    Guess::Many(list) => {
                        let word: String = self.buf[ws..].iter().collect();
                        self.trim(ws);
                        let note = format!("{} possible for {}", list.len(), word);
                        let restore = if vk == Key::SPACE { format!("{word} ") } else { word };
                        self.out.actions.push(Action::OpenList {
                            delete: len,
                            preset: Some(list),
                            note: Some(note),
                            restore: Some(restore),
                        });
                        return true;
                    }
                    Guess::None => {}
                }
            }
            if let Some((snippet, len)) = target {
                let w = self.expand(snippet, len, len, Tail::Key(vk));
                self.out.actions.push(Action::Write(w));
                return true;
            }
        }
        self.suppress = false;
        if vk == Key::SPACE {
            self.buf.push(' ');
        } else {
            self.clear_buf();
        }
        false
    }

    /// A character typed. `joined`: a dead key is part of it, so the application must get
    /// this key whatever happens (else its dead key goes on waiting).
    fn typed_char(&mut self, c: char, joined: bool) -> bool {
        if let Some(m) = self.pending.take() {
            self.out.actions.push(Action::StopTimer(Timer::Pending));
            // `.cb` is waiting to see whether `.cbip` is coming
            let mut probe: Vec<char> = self.buf[self.buf.len() - m.len..].to_vec();
            probe.push(c);
            // (one that waits only for its dead key is written whatever comes)
            if !m.ambiguous || (!c.is_alphanumeric() && !self.engine.starts_a_trigger(&probe)) {
                let w = self.expand(m.snippet, m.len, m.len, Tail::Char(c));
                self.out.actions.push(Action::Write(w));
                return true;
            }
        }
        self.settle();
        self.suppress = false;
        self.buf.push(c);
        if self.buf.len() > 600 {
            self.buf.drain(..200);
            self.typed_from = self.typed_from.saturating_sub(200);
        }
        if let Some(len) = self.engine.help_at_end(&self.buf) {
            self.trim(self.buf.len() - len);
            self.out.actions.push(Action::OpenList {
                delete: len - 1,
                preset: None,
                note: None,
                restore: None,
            });
            return true;
        }
        if self.engine.cfg.settings.expand == "instant" {
            if let Some(m) = self.engine.exact_at_end(&self.buf) {
                if m.ambiguous {
                    let wait = self.engine.cfg.settings.prefix_wait_ms.max(1);
                    self.pending = Some(m);
                    self.out.actions.push(Action::StartTimer(Timer::Pending, wait));
                    return false;
                }
                if joined {
                    self.pending = Some(m);
                    self.out.actions.push(Action::StartTimer(Timer::Pending, JOINED_MS));
                    return false;
                }
                let w = self.expand(m.snippet, m.len, m.len - 1, Tail::None);
                self.out.actions.push(Action::Write(w));
                return true;
            }
        }
        false
    }

    /// A mouse button went down.
    fn click(&mut self, on_list: bool, p: &mut dyn Probe) {
        if self.choice.is_some() {
            // a click drops the choice: nothing is written
            self.reset();
        } else if p.list() != List::Closed {
            if !on_list {
                self.hide();
            }
        } else {
            // the caret may have moved: what was typed before no longer counts
            self.reset();
        }
    }

    /// A real key. True: it is ours, the application must not get it.
    fn key(&mut self, vk: Key, scan: u32, down: bool, p: &mut dyn Probe) -> bool {
        const PASS: bool = false;
        // Keys typed by other programs (remote desktop, on-screen keyboard) count like
        // real ones. Only our own are left out, and those never get this far.
        if let Some(i) = mod_index(vk) {
            self.mods[i] = down;
            if !down {
                self.let_go(p); // the modifier's release still goes through
            }
            return PASS;
        }
        if !down || self.skipped(p) {
            return PASS;
        }
        let fg = p.window();
        let now = p.now();
        let focus = p.focus(fg);
        let idle = now.saturating_sub(self.last_key);
        if fg != self.last_fg || idle > 3000 {
            self.mods = p.mods();
        }
        if fg != self.last_fg || focus != self.last_focus || idle > FORGET_MS {
            self.last_fg = fg;
            self.last_focus = focus;
            self.reset();
        }
        self.last_key = now;
        let (ctrl, alt, shift, win) = self.held();
        let altgr = ctrl && alt;
        if self.hotkey.map_or(true, |h| h.key != vk) {
            self.last_write = None; // Ctrl+Space again only counts as the very next key
        }

        let list = if self.choice.is_some() {
            if let Some(r) = self.choosing(vk, shift, p) {
                return r;
            }
            self.reset(); // any other key: nothing is written, the key goes on as usual
            if self.hid {
                List::Closed
            } else {
                p.list()
            }
        } else {
            match p.list() {
                List::Compact => {
                    self.hide(); // a list left over from a choice that ended elsewhere
                    List::Closed
                }
                l => l,
            }
        };

        if list != List::Closed {
            let k = match vk {
                Key::ESCAPE => (true, Some(ListKey::Cancel)),
                Key::UP | Key::DOWN | Key::PAGE_UP | Key::PAGE_DOWN | Key::ENTER | Key::TAB => {
                    (true, Some(ListKey::Nav(vk)))
                }
                Key::BACKSPACE => (true, Some(ListKey::Back { whole: ctrl })),
                _ if (alt || win) && !altgr => (false, Some(ListKey::Close)),
                _ if ctrl && !altgr => (true, None),
                _ => match self.translate(vk, scan, p) {
                    Some((c, _)) if !c.is_control() => (true, Some(ListKey::Char(c))),
                    _ => (true, None),
                },
            };
            if let Some(lk) = k.1 {
                self.out.actions.push(Action::ListKey(lk));
            }
            return k.0;
        }
        if self.paused || !self.engine.cfg.settings.enabled {
            self.clear_buf();
            return PASS;
        }

        if let Some(h) = self.hotkey {
            if vk == h.key && ctrl == h.ctrl && alt == h.alt && shift == h.shift && win == h.win {
                let r = self.complete(h, p);
                if !r {
                    self.reset();
                }
                return r;
            }
        }
        if (ctrl || alt || win) && !altgr {
            self.reset(); // a shortcut: whatever it did, we no longer know what is on screen
            return PASS;
        }
        match vk {
            Key::BACKSPACE => {
                self.cancel_pending();
                if self.dead.take().is_some() {
                    return PASS; // it takes away only the dead key, which is not in `buf`
                }
                if self.engine.cfg.settings.undo_backspace {
                    if let Some(w) = self.undo() {
                        self.out.actions.push(Action::Write(w));
                        return true;
                    }
                }
                self.settle();
                self.buf.pop();
                self.typed_from = self.typed_from.min(self.buf.len());
                return PASS;
            }
            Key::ENTER | Key::TAB | Key::SPACE => return self.terminator(vk),
            Key::ESCAPE | Key::INSERT | Key::DELETE | Key::MENU => {
                self.reset();
                return PASS;
            }
            k if k.moves_caret() || k.is_function() => {
                self.reset();
                return PASS;
            }
            Key::PAUSE
            | Key::CAPS_LOCK
            | Key::PRINT_SCREEN
            | Key::NUM_LOCK
            | Key::SCROLL_LOCK
            | Key::NONE => return PASS,
            k if k.is_media() => return PASS,
            _ => {}
        }
        match self.translate(vk, scan, p) {
            Some((c, _)) if c.is_control() => {
                self.reset();
                PASS
            }
            Some((c, joined)) => self.typed_char(c, joined),
            None if vk == Key::PACKET => {
                self.reset(); // half of a character past U+FFFF: on screen, but not counted
                PASS
            }
            None => PASS,
        }
    }
}
