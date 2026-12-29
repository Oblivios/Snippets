//! The typing logic, replayed with no window: key scripts go in, a pretend text box shows
//! what the application would hold.

use super::*;
use std::collections::{HashMap, VecDeque};

const LSHIFT: Key = Key::LEFT_SHIFT;
const LCTRL: Key = Key::LEFT_CTRL;
const SPACE: Key = Key::SPACE;
const BACK: Key = Key::BACKSPACE;
const ENTER: Key = Key::ENTER;
const ESC: Key = Key::ESCAPE;
const DOWN: Key = Key::DOWN;
const UP: Key = Key::UP;
const LEFT: Key = Key::LEFT;
const F9: Key = Key::function(9);
/// A dead key: ^ on a French keyboard.
const DEAD_CIRC: Key = Key::RIGHT_BRACKET;

fn letter(c: char) -> Key {
    Key::of_char(c).unwrap()
}

// ── a pretend machine ────────────────────────────────────────────────────────────────

/// What the probe answers: a clock, a window, which modifiers are down, a keyboard layout
/// (US letters, digits, a few signs, a dead ^), and the list as the pretend platform holds it.
struct Desk {
    now: u64,
    window: isize,
    focus: isize,
    down: [bool; 8],
    list: List,
    /// The program each window belongs to (others: "notepad.exe").
    apps: HashMap<isize, String>,
}

impl Probe for Desk {
    fn now(&mut self) -> u64 {
        self.now
    }
    fn window(&mut self) -> isize {
        self.window
    }
    fn focus(&mut self, _window: isize) -> isize {
        self.focus
    }
    fn mods(&mut self) -> [bool; 8] {
        self.down
    }
    fn char_of(&mut self, key: Key, _scan: u32, shift: bool, _altgr: bool) -> Typed {
        let c = match key {
            Key::PERIOD => '.',
            Key::COMMA => ',',
            Key::SLASH if shift => '?',
            Key::SLASH => '/',
            Key::QUOTE => '\'',
            DEAD_CIRC => return Typed::Dead(Some('^')),
            k => match ('a'..='z').chain('0'..='9').find(|c| Key::of_char(*c) == Some(k)) {
                Some(c) if shift => c.to_ascii_uppercase(),
                Some(c) => c,
                None => return Typed::Nothing,
            },
        };
        Typed::Char(c)
    }
    fn list(&mut self) -> List {
        self.list
    }
    fn app(&mut self, window: isize) -> String {
        self.apps.get(&window).cloned().unwrap_or_else(|| "notepad.exe".into())
    }
}

/// The list as the pretend platform draws it.
#[derive(Debug, Default)]
struct Shown {
    cands: Vec<usize>,
    sel: usize,
    note: Option<String>,
    /// The big list: its search, and what Escape types back.
    query: String,
    preset: Option<Vec<usize>>,
    restore: Option<String>,
}

/// The typing logic, a pretend platform and a pretend text box (the caret at its end).
struct Run {
    t: Typist,
    d: Desk,
    /// What the application holds.
    screen: String,
    timers: HashMap<Timer, u64>,
    shown: Shown,
    /// A plain box (Edit, RichEdit): writes replace the text directly, or are refused.
    plain_box: bool,
    /// What Ctrl+Space wrote can be found before the caret (UI Automation).
    findable: bool,
    /// Every action, in order, and the modifiers put back down.
    log: Vec<Action>,
    pressed: Vec<Vec<Key>>,
    used: Vec<usize>,
}

fn mod_slot(key: Key) -> Option<usize> {
    MODIFIERS.iter().position(|m| *m == key)
}

impl Run {
    fn new(cfg: &str) -> Run {
        let mut t = Typist::new();
        t.set_config(config::parse(cfg).unwrap());
        Run {
            t,
            d: Desk {
                now: 1_000_000,
                window: 10,
                focus: 11,
                down: [false; 8],
                list: List::Closed,
                apps: HashMap::new(),
            },
            screen: String::new(),
            timers: HashMap::new(),
            shown: Shown::default(),
            plain_box: false,
            findable: true,
            log: Vec::new(),
            pressed: Vec::new(),
            used: Vec::new(),
        }
    }

    /// Feed an event, do its actions, and the events they lead to.
    fn feed(&mut self, ev: Event) -> bool {
        let mut queue = VecDeque::from([ev]);
        let mut first = None;
        while let Some(ev) = queue.pop_front() {
            let key = match &ev {
                Event::Key {
                    key,
                    scan,
                    down: true,
                } => Some((*key, *scan)),
                _ => None,
            };
            let out = self.t.handle(ev, &mut self.d);
            first.get_or_insert(out.swallow);
            self.used.extend(&out.used);
            for a in out.actions {
                self.log.push(a.clone());
                self.act(a, &mut queue);
            }
            // a key the core did not take reaches the application
            if let (Some((vk, scan)), false) = (key, out.swallow) {
                self.app_key(vk, scan);
            }
        }
        first.unwrap_or(false)
    }

    fn act(&mut self, a: Action, queue: &mut VecDeque<Event>) {
        match a {
            Action::Write(w) => self.write(w, queue),
            Action::Press(keys) => self.pressed.push(keys),
            Action::OpenList {
                delete,
                preset,
                note,
                restore,
            } => {
                self.erase(delete);
                self.shown = Shown {
                    cands: preset.clone().unwrap_or_default(),
                    note,
                    preset,
                    restore,
                    ..Shown::default()
                };
                self.search();
                self.d.list = List::Big;
            }
            Action::ListKey(k) => self.list_key(k, queue),
            Action::ShowChoice { cands, note, .. } => {
                // the platform asks where the choice is once it has found the caret
                if let Some(sel) = self.t.choice_sel() {
                    self.shown = Shown {
                        cands,
                        sel,
                        note: note.map(str::to_string),
                        ..Shown::default()
                    };
                    self.d.list = List::Compact;
                }
            }
            Action::ShowNote {
                cands, sel, note, ..
            } => {
                self.shown = Shown {
                    cands,
                    sel,
                    note: Some(note.to_string()),
                    ..Shown::default()
                };
                self.d.list = List::Compact;
            }
            Action::NoteChoice(n) => self.shown.note = Some(n.to_string()),
            Action::MoveChoice(sel) => self.shown.sel = sel,
            Action::HideList => self.d.list = List::Closed,
            Action::StartTimer(t, ms) => {
                self.timers.insert(t, self.d.now + ms as u64);
            }
            Action::StopTimer(t) => {
                self.timers.remove(&t);
            }
            Action::LookForWritten => {
                let text = self.t.over_text().unwrap();
                if !self.findable || !self.screen.ends_with(&text) {
                    queue.push_back(Event::NotFound);
                }
            }
        }
    }

    fn erase(&mut self, n: usize) {
        for _ in 0..n {
            self.screen.pop();
        }
    }

    fn write(&mut self, w: Write, queue: &mut VecDeque<Event>) {
        let text = match &w.put {
            Put::Paste { text, .. } | Put::Type(text) => text.replace('\r', ""),
        };
        let direct = self.plain_box && matches!(w.put, Put::Paste { .. });
        match (&w.replaces, direct) {
            (Some((old, refused)), true) => {
                // written in the box itself, or not at all; the keys around it still go
                if self.screen.ends_with(old.as_str()) {
                    self.screen.truncate(self.screen.len() - old.len());
                    self.screen.push_str(&text);
                } else {
                    queue.push_back(Event::Refused(refused.clone()));
                }
            }
            _ => {
                match &w.erase {
                    Erase::Nothing => {}
                    Erase::Back(n) => self.erase(*n),
                    Erase::Select(old) => {
                        if !self.findable || !self.screen.ends_with(old.as_str()) {
                            queue.push_back(Event::SwitchFailed);
                            return; // not found as we wrote it: nothing is touched
                        }
                        self.screen.truncate(self.screen.len() - old.len());
                    }
                }
                self.screen.push_str(&text);
            }
        }
        match w.tail {
            Tail::None => {}
            Tail::Char(c) => self.screen.push(c),
            Tail::Key(k) => self.app_key(k, 0),
        }
        if !w.lift.is_empty() {
            queue.push_back(Event::JobEnd);
        }
    }

    fn search(&mut self) {
        let e = self.t.engine();
        self.shown.cands = match (&self.shown.preset, self.shown.query.is_empty()) {
            (Some(list), true) => list.clone(),
            _ => e.search(&self.shown.query).iter().map(|h| h.snippet).collect(),
        };
        self.shown.sel = 0;
    }

    fn list_key(&mut self, k: ListKey, queue: &mut VecDeque<Event>) {
        let n = self.shown.cands.len();
        match k {
            ListKey::Nav(Key::ENTER | Key::TAB) => {
                if let Some(&s) = self.shown.cands.get(self.shown.sel) {
                    self.d.list = List::Closed;
                    queue.push_back(Event::ListChose(s));
                }
            }
            ListKey::Nav(Key::DOWN) if n > 0 => self.shown.sel = (self.shown.sel + 1) % n,
            ListKey::Nav(Key::UP) if n > 0 => self.shown.sel = (self.shown.sel + n - 1) % n,
            ListKey::Nav(_) => {}
            ListKey::Char(c) => {
                self.shown.query.push(c);
                self.search();
            }
            ListKey::Back { whole } => {
                if whole {
                    self.shown.query.clear();
                } else {
                    self.shown.query.pop();
                }
                self.search();
            }
            ListKey::Cancel => {
                self.d.list = List::Closed;
                queue.push_back(Event::ListCancelled(self.shown.restore.take()));
            }
            ListKey::Close => self.d.list = List::Closed,
        }
    }

    /// What a key does in the application, when it gets it.
    fn app_key(&mut self, vk: Key, scan: u32) {
        let ctrl = self.d.down[2] || self.d.down[3];
        if ctrl {
            return;
        }
        match vk {
            Key::PACKET => self.screen.extend(char::from_u32(scan)),
            BACK => {
                self.screen.pop();
            }
            SPACE => self.screen.push(' '),
            ENTER => self.screen.push('\n'),
            Key::TAB => self.screen.push('\t'),
            _ => {
                let shift = self.d.down[0] || self.d.down[1];
                if let Typed::Char(c) = self.d.char_of(vk, 0, shift, false) {
                    self.screen.push(c);
                }
            }
        }
    }

    // ── the script ──────────────────────────────────────────────────────────────────

    /// Let time pass; the timers due meanwhile fire, in order.
    fn wait(&mut self, ms: u64) {
        let until = self.d.now + ms;
        loop {
            let next = self
                .timers
                .iter()
                .filter(|(_, due)| **due <= until)
                .min_by_key(|(_, due)| **due)
                .map(|(t, due)| (*t, *due));
            let Some((t, due)) = next else { break };
            self.timers.remove(&t);
            self.d.now = self.d.now.max(due);
            self.feed(Event::Timer(t));
        }
        self.d.now = until;
    }

    fn down(&mut self, key: Key) -> bool {
        if let Some(i) = mod_slot(key) {
            self.d.down[i] = true;
        }
        self.feed(Event::Key {
            key,
            scan: 0,
            down: true,
        })
    }

    fn up(&mut self, key: Key) -> bool {
        if let Some(i) = mod_slot(key) {
            self.d.down[i] = false;
        }
        self.feed(Event::Key {
            key,
            scan: 0,
            down: false,
        })
    }

    /// One key pressed and let go, 30 ms later the next.
    fn tap(&mut self, key: Key) -> bool {
        let took = self.down(key);
        self.up(key);
        self.wait(30);
        took
    }

    /// Type a text key by key, as a person would (30 ms a key).
    fn type_text(&mut self, s: &str) {
        for c in s.chars() {
            let (key, shift) = match c {
                'a'..='z' | '0'..='9' => (letter(c), false),
                'A'..='Z' => (letter(c), true),
                '.' => (Key::PERIOD, false),
                ',' => (Key::COMMA, false),
                '?' => (Key::SLASH, true),
                '/' => (Key::SLASH, false),
                '\'' => (Key::QUOTE, false),
                ' ' => (SPACE, false),
                '\n' => (ENTER, false),
                _ => {
                    // anything else comes as a character (an on-screen keyboard does that)
                    let scan = c as u32;
                    self.feed(Event::Key {
                        key: Key::PACKET,
                        scan,
                        down: true,
                    });
                    self.feed(Event::Key {
                        key: Key::PACKET,
                        scan,
                        down: false,
                    });
                    self.wait(30);
                    continue;
                }
            };
            if shift {
                self.down(LSHIFT);
            }
            self.tap(key);
            if shift {
                self.up(LSHIFT);
            }
        }
    }

    /// Ctrl+Space tapped quickly: Ctrl down, Space, Ctrl up.
    fn quick_ctrl_space(&mut self) {
        self.down(LCTRL);
        self.tap(SPACE);
        self.up(LCTRL);
        self.wait(30);
    }

    fn writes(&self) -> Vec<&Write> {
        self.log
            .iter()
            .filter_map(|a| match a {
                Action::Write(w) => Some(w),
                _ => None,
            })
            .collect()
    }

    fn list_rows(&self) -> Option<(Vec<usize>, usize)> {
        (self.d.list != List::Closed).then(|| (self.shown.cands.clone(), self.shown.sel))
    }

    fn buf(&self) -> String {
        self.t.buf.iter().collect()
    }
}

/// A config close to a real one: triggers with the prefix and without, aliases, a trigger
/// that starts longer ones, texts of one line and of several.
const REAL: &str = r#"{"version":1,"settings":{SETTINGS},"snippets":[
    {"id":"cbip","triggers":[".cbip","cbip"],"text":"confirm your main booking, in person"},
    {"id":"cb","triggers":[".cb"],"text":"confirm your main booking"},
    {"id":"cbl","triggers":[".cbl"],"text":"confirm your list:\n1. one\n2. two"},
    {"id":"lmtg","triggers":[".lmtg",".seeyou"],"text":"see you at noon !"},
    {"id":"wk","triggers":[".wk",".next"],"text":"where is it ?"},
    {"id":"ordn","triggers":[".ordn"],"text":"is this consultation done ? where is it held now ?"},
    {"id":"pl","triggers":[".pl"],"text":"Plan for today:\n1. read\n2. write"}]}"#;

fn real() -> Run {
    Run::new(&REAL.replace("{SETTINGS}", "{}"))
}

fn real_with(settings: &str) -> Run {
    Run::new(&REAL.replace("{SETTINGS}", settings))
}

// ── the 19 real typing cases, checked by hand, replayed ─────────────────────────────────

#[test]
fn case_01_a_trigger_is_written_at_once() {
    let mut r = real();
    r.type_text("ok .lmtg");
    assert_eq!(r.screen, "ok see you at noon !");
    let w = r.writes()[0].clone();
    // the last letter never reached the box: four Backspaces for ".lmt"
    assert_eq!(w.erase, Erase::Back(4));
    assert_eq!(w.replaces.as_ref().map(|r| r.0.as_str()), Some(".lmt"));
    assert_eq!(r.used, vec![3]);
    r.type_text(" thanks");
    assert_eq!(r.screen, "ok see you at noon ! thanks");
}

#[test]
fn case_02_triggers_ignore_case() {
    let mut r = real();
    r.type_text(".LMTG");
    assert_eq!(r.screen, "see you at noon !");
}

#[test]
fn case_03_a_trigger_without_the_prefix() {
    let mut r = real();
    r.type_text("so cbip");
    assert_eq!(r.screen, "so confirm your main booking, in person");
}

#[test]
fn case_04_a_trigger_inside_a_word_is_left_alone() {
    let mut r = real();
    r.type_text("main.cb and xcbip ");
    r.wait(1000);
    assert_eq!(r.screen, "main.cb and xcbip ");
    assert!(r.writes().is_empty());
}

#[test]
fn case_05_the_wait_on_rw_then_it_is_written() {
    let mut r = real();
    r.type_text(".cb");
    // `.cb` also starts `.cbip` and `.cbl`: nothing yet
    assert_eq!(r.screen, ".cb");
    r.wait(200);
    assert_eq!(r.screen, ".cb");
    r.wait(200); // 350 ms after the last key
    assert_eq!(r.screen, "confirm your main booking");
}

#[test]
fn case_06_the_wait_on_rw_ends_with_a_space() {
    let mut r = real();
    r.type_text(".cb ok");
    assert_eq!(r.screen, "confirm your main booking ok");
    assert!(r.timers.is_empty());
}

#[test]
fn case_07_the_wait_on_rw_ends_with_the_longer_trigger() {
    let mut r = real();
    r.type_text(".cbip");
    assert_eq!(r.screen, "confirm your main booking, in person");
    r.wait(1000);
    assert_eq!(r.writes().len(), 1);
}

#[test]
fn case_08_the_wait_on_rw_ends_with_punctuation() {
    let mut r = real();
    r.type_text(".cb, then");
    assert_eq!(r.screen, "confirm your main booking, then");
    assert_eq!(r.writes()[0].tail, Tail::Char(','));
}

#[test]
fn case_09_aliases_write_the_same_text() {
    let mut r = real();
    r.type_text(".seeyou ");
    r.type_text(".next");
    assert_eq!(r.screen, "see you at noon ! where is it ?");
    r.type_text(" .wk");
    assert_eq!(r.screen, "see you at noon ! where is it ? where is it ?");
}

#[test]
fn case_10_a_misclick_with_one_guess_is_written_on_space() {
    let mut r = real();
    r.type_text(".lmtf ");
    assert_eq!(r.screen, "see you at noon ! ");
    // two letters swapped
    r.type_text(".lmgt ");
    assert_eq!(r.screen, "see you at noon ! see you at noon ! ");
}

#[test]
fn case_11_a_misclick_with_several_guesses_opens_the_list() {
    let mut r = real();
    r.type_text("so .cbi ");
    // one slip from `.cbip`, `.cb` and `.cbl`: the word goes, the list shows the three,
    // the space waits with it
    assert_eq!(r.screen, "so ");
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 0)));
    assert_eq!(r.shown.note.as_deref(), Some("3 possible for .cbi"));
    assert!(r.tap(DOWN));
    assert!(r.tap(ENTER));
    assert_eq!(r.screen, "so confirm your main booking");
    assert_eq!(r.d.list, List::Closed);
}

#[test]
fn case_12_backspace_takes_back_a_one_line_snippet() {
    let mut r = real();
    r.type_text("ok .lmtg");
    assert!(r.tap(BACK));
    assert_eq!(r.screen, "ok .lmtg");
    // the space after it is only a space: the word is not written again
    r.type_text(" ");
    assert_eq!(r.screen, "ok .lmtg ");
    assert_eq!(r.writes().len(), 2);
}

#[test]
fn case_13_backspace_after_several_lines_is_a_plain_backspace() {
    let mut r = real();
    r.type_text(".pl");
    assert_eq!(r.screen, "Plan for today:\n1. read\n2. write");
    assert!(!r.tap(BACK));
    assert_eq!(r.screen, "Plan for today:\n1. read\n2. writ");
    assert_eq!(r.writes().len(), 1);
}

#[test]
fn case_14_backspace_takes_back_a_guess_and_its_space() {
    let mut r = real();
    r.type_text("ok .lmtf ");
    assert_eq!(r.screen, "ok see you at noon ! ");
    r.tap(BACK);
    assert_eq!(r.screen, "ok .lmtf ");
}

#[test]
fn case_15_the_completion_cycle_three_times() {
    let mut r = real();
    r.type_text("I said: confirm your");
    r.quick_ctrl_space();
    assert_eq!(r.screen, "I said: confirm your main booking, in person");
    r.quick_ctrl_space();
    assert_eq!(r.screen, "I said: confirm your main booking");
    r.quick_ctrl_space();
    assert_eq!(r.screen, "I said: confirm your list:\n1. one\n2. two");
    // several lines: found and selected, not Backspaces
    r.quick_ctrl_space();
    assert_eq!(r.screen, "I said: confirm your main booking, in person");
    let w = r.writes();
    assert_eq!(w[1].erase, Erase::Back(36));
    assert_eq!(w[2].erase, Erase::Back(25));
    assert_eq!(
        w[3].erase,
        Erase::Select("confirm your list:\n1. one\n2. two".into())
    );
    // no list flashed on any of the quick taps
    assert!(!r.log.iter().any(|a| matches!(a, Action::ShowChoice { .. })));
}

#[test]
fn case_16_completion_held_moves_through_the_list() {
    let mut r = real();
    r.type_text("confirm your");
    r.down(LCTRL);
    r.tap(SPACE);
    r.wait(200); // still held: the list shows
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 0)));
    r.tap(SPACE);
    r.tap(SPACE);
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 2)));
    r.down(LSHIFT);
    r.tap(SPACE);
    r.up(LSHIFT);
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 1)));
    assert_eq!(r.screen, "confirm your"); // nothing written while choosing
    r.up(LCTRL);
    assert_eq!(r.screen, "confirm your main booking");
    assert_eq!(r.d.list, List::Closed);
}

#[test]
fn case_17_the_list_by_keyboard() {
    let mut r = real();
    r.type_text("hi ..help");
    assert_eq!(r.screen, "hi ");
    assert_eq!(r.d.list, List::Big);
    r.type_text("noon");
    assert_eq!(r.shown.query, "noon");
    assert_eq!(r.shown.cands[r.shown.sel], 3);
    r.tap(ENTER);
    assert_eq!(r.screen, "hi see you at noon !");
    // written from the list, one line: Backspace takes it back
    r.tap(BACK);
    assert_eq!(r.screen, "hi ");
}

#[test]
fn case_18_the_list_and_its_escape() {
    let mut r = real();
    r.type_text("so .cbi ");
    assert_eq!(r.d.list, List::Big);
    r.tap(DOWN);
    assert!(r.tap(ESC));
    assert_eq!(r.d.list, List::Closed);
    // what was typed comes back, and is not guessed again
    assert_eq!(r.screen, "so .cbi ");
    r.type_text("ok ");
    assert_eq!(r.screen, "so .cbi ok ");
    // the big list from `..help`: Escape, nothing to put back
    r.type_text("..help");
    r.tap(ESC);
    assert_eq!(r.screen, "so .cbi ok ");
}

#[test]
fn case_19_triggers_on_space_and_enter_when_set_so() {
    let mut r = real_with(r#"{"expand":"space"}"#);
    r.type_text(".lmtg");
    assert_eq!(r.screen, ".lmtg");
    r.type_text(" ");
    assert_eq!(r.screen, "see you at noon ! ");
    // Enter ends it too, and the Enter goes after the text
    r.type_text(".wk\n");
    assert_eq!(r.screen, "see you at noon ! where is it ?\n");
    // after Enter it cannot be taken back: the line is a new one
    assert!(!r.tap(BACK));
}

// ── holding Ctrl, re-tap, the typed-text memory ──────────────────────────────────────

#[test]
fn hold_ctrl_one_match_is_written_on_the_press() {
    let mut r = real();
    r.type_text("ok see");
    r.down(LCTRL);
    assert!(r.tap(SPACE));
    assert_eq!(r.screen, "ok see you at noon !");
    // Ctrl is still held after the write: it goes back down for the application
    assert_eq!(r.pressed, vec![vec![LCTRL]]);
    r.up(LCTRL);
}

#[test]
fn hold_ctrl_a_quick_tap_never_shows_the_list() {
    let mut r = real();
    r.type_text("confirm your");
    r.down(LCTRL);
    r.down(SPACE);
    r.up(SPACE);
    r.wait(100);
    r.up(LCTRL); // before the 150 ms
    r.wait(500);
    assert_eq!(r.screen, "confirm your main booking, in person");
    assert!(!r.log.iter().any(|a| matches!(a, Action::ShowChoice { .. })));
    // let go before the write: nothing to put back down
    assert!(r.pressed.is_empty());
}

#[test]
fn hold_ctrl_escape_writes_nothing_and_other_keys_go_on() {
    let mut r = real();
    r.type_text("confirm your");
    r.down(LCTRL);
    r.tap(SPACE);
    r.wait(200);
    assert!(r.tap(ESC));
    assert_eq!(r.d.list, List::Closed);
    r.up(LCTRL);
    assert_eq!(r.screen, "confirm your");
    assert!(r.writes().is_empty());

    // another key: the choice is dropped, the key is the application's (Ctrl+A)
    r.down(LCTRL);
    r.tap(SPACE);
    assert!(!r.tap(letter('a')));
    r.up(LCTRL);
    assert!(r.writes().is_empty());
}

#[test]
fn retap_switches_to_the_next_and_backspace_brings_back_the_typed() {
    let mut r = real();
    r.type_text("confirm your");
    r.quick_ctrl_space();
    r.quick_ctrl_space();
    assert_eq!(r.screen, "confirm your main booking");
    r.tap(BACK);
    assert_eq!(r.screen, "confirm your");
    assert_eq!(r.buf(), "confirm your");
}

#[test]
fn retap_held_shows_the_list_on_the_next() {
    let mut r = real();
    r.type_text("confirm your");
    r.quick_ctrl_space();
    r.down(LCTRL);
    r.tap(SPACE);
    r.wait(200);
    // the list is on the second, lit with what had been typed
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 1)));
    let shown = r.log.iter().find_map(|a| match a {
        Action::ShowChoice { typed, .. } => Some(typed.clone()),
        _ => None,
    });
    assert_eq!(shown.as_deref(), Some("confirm your"));
    r.tap(SPACE);
    r.up(LCTRL);
    assert_eq!(r.screen, "confirm your list:\n1. one\n2. two");
}

#[test]
fn retap_only_straight_after_and_only_with_several() {
    // another key in between: Ctrl+Space completes afresh (nothing typed by hand: not ours)
    let mut r = real();
    r.type_text("confirm your");
    r.quick_ctrl_space();
    r.tap(LEFT);
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);
    assert_eq!(r.writes().len(), 1);

    // too late
    let mut r = real();
    r.type_text("confirm your");
    r.quick_ctrl_space();
    r.wait(RETAP_MS + 1);
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);

    // one match: nothing to switch to, the key is the application's
    let mut r = real();
    r.type_text("see");
    r.quick_ctrl_space();
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);
    assert_eq!(r.screen, "see you at noon !");
}

#[test]
fn retap_that_cannot_find_its_text_writes_nothing_and_says_so() {
    let mut r = real();
    r.type_text("confirm your");
    r.quick_ctrl_space();
    r.quick_ctrl_space();
    r.quick_ctrl_space(); // the third: several lines
    r.findable = false;
    r.down(LCTRL);
    r.tap(SPACE);
    // the look found nothing: the list opens at once, with the note
    assert_eq!(r.d.list, List::Compact);
    assert_eq!(r.shown.note.as_deref(), Some(CANNOT));
    r.up(LCTRL);
    assert_eq!(r.screen, "confirm your list:\n1. one\n2. two");
    assert_eq!(r.writes().len(), 3);
    // the note stays a moment, then goes
    r.wait(NOTE_MS as u64 - 100);
    assert_eq!(r.d.list, List::Compact);
    r.wait(200);
    assert_eq!(r.d.list, List::Closed);
}

#[test]
fn retap_whose_select_fails_at_send_time_forgets_what_it_wrote() {
    let mut r = real();
    r.type_text("confirm your");
    r.quick_ctrl_space();
    r.quick_ctrl_space();
    r.quick_ctrl_space(); // several lines on screen
    // the look before finds it; then the text changes before the switch goes out
    r.down(LCTRL);
    r.tap(SPACE);
    r.screen.push('!');
    r.up(LCTRL);
    assert_eq!(r.screen, "confirm your list:\n1. one\n2. two!");
    assert_eq!(r.shown.note.as_deref(), Some(CANNOT));
    assert_eq!(r.d.list, List::Compact);
    assert!(r.t.last_write.is_none());
    assert!(r.buf().is_empty());
}

#[test]
fn a_plain_box_that_refuses_gets_nothing_written() {
    let mut r = real();
    r.plain_box = true;
    r.type_text("ok .lmtg");
    assert_eq!(r.screen, "ok see you at noon !");
    // the box does not hold what we counted (it took a key we did not see)
    r.type_text(" confirm your");
    r.screen.push('x');
    r.quick_ctrl_space();
    assert_eq!(r.screen, "ok see you at noon ! confirm yourx");
    assert_eq!(r.shown.note.as_deref(), Some(NOT_WRITTEN));
    assert!(r.t.last_write.is_none());
    assert!(r.buf().is_empty());
    // nothing to take back either
    assert!(!r.tap(BACK));
}

#[test]
fn the_typed_prefix_marker_keeps_our_own_text() {
    // a trigger written, then "con": only "con" is replaced
    let mut r = real();
    r.type_text(".lmtg con");
    r.quick_ctrl_space();
    assert_eq!(r.screen, "see you at noon ! confirm your main booking, in person");
    assert_eq!(r.writes()[1].erase, Erase::Back(3));

    // "where" came from a snippet: completing there finds nothing typed by hand
    let mut r = real();
    r.type_text(".wk");
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);
    assert_eq!(r.screen, "where is it ?");
}

#[test]
fn a_click_or_another_box_forgets_what_was_typed() {
    let mut r = real();
    r.type_text("confirm your");
    r.feed(Event::Click { on_list: false });
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);
    assert_eq!(r.screen, "confirm your");

    // the focus moved to another box of the same window
    let mut r = real();
    r.type_text("confirm your");
    r.d.focus = 99;
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);

    // another window
    let mut r = real();
    r.type_text("confirm");
    r.d.window = 77;
    r.type_text(" your");
    assert_eq!(r.buf(), " your");

    // a click drops a choice: nothing is written
    let mut r = real();
    r.type_text("confirm your");
    r.down(LCTRL);
    r.tap(SPACE);
    r.wait(200);
    r.feed(Event::Click { on_list: false });
    assert_eq!(r.d.list, List::Closed);
    r.up(LCTRL);
    assert!(r.writes().is_empty());
}

#[test]
fn a_click_on_the_big_list_keeps_it() {
    let mut r = real();
    r.type_text("..help");
    r.feed(Event::Click { on_list: true });
    assert_eq!(r.d.list, List::Big);
    r.feed(Event::Click { on_list: false });
    assert_eq!(r.d.list, List::Closed);
}

#[test]
fn forgotten_after_two_minutes_idle() {
    let mut r = real();
    r.type_text("confirm your");
    r.wait(FORGET_MS - 1000);
    r.type_text(" main");
    assert_eq!(r.buf(), "confirm your main");
    r.wait(FORGET_MS + 1);
    r.type_text(" message");
    assert_eq!(r.buf(), " message");
}

#[test]
fn a_shortcut_without_modifier_opens_the_list_at_once() {
    let mut r = real_with(r#"{"complete_shortcut":"f9"}"#);
    r.type_text("confirm your");
    assert!(r.tap(F9));
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 0)));
    r.tap(DOWN);
    r.tap(F9);
    r.tap(UP);
    assert_eq!(r.list_rows(), Some((vec![0, 1, 2], 1)));
    assert!(r.tap(ENTER));
    assert_eq!(r.screen, "confirm your main booking");
}

#[test]
fn a_dead_key_joins_the_next_letter() {
    let mut r = real();
    r.type_text("t");
    r.tap(DEAD_CIRC);
    r.type_text("ete");
    assert_eq!(r.buf(), "tête");
    // a dead key then a letter it does not join: both count
    let mut r = real();
    r.tap(DEAD_CIRC);
    r.type_text("z");
    assert_eq!(r.buf(), "^z");
}

#[test]
fn paused_or_disabled_types_nothing() {
    let mut r = real();
    r.t.set_paused(true);
    r.type_text(".lmtg ");
    assert_eq!(r.screen, ".lmtg ");
    r.t.set_paused(false);
    r.type_text(".lmtg");
    assert_eq!(r.screen, ".lmtg see you at noon !");

    let mut r = real_with(r#"{"enabled":false}"#);
    r.type_text(".lmtg ");
    assert_eq!(r.screen, ".lmtg ");
}

// ── the completion shortcut, undo and what was typed ──────────────────────────────────

const CFG: &str = r#"{"version":1,"settings":{"complete_shortcut":"SHORTCUT"},"snippets":[
    {"id":"cbip","triggers":[".cbip"],"text":"confirm your main booking, in person"},
    {"id":"cb","triggers":[".cb"],"text":"confirm your main booking"},
    {"id":"cbl","triggers":[".cbl"],"text":"confirm your list:\n1. one\n2. two"},
    {"id":"lmtg","triggers":[".lmtg"],"text":"see you at noon !"},
    {"id":"pl","triggers":[".pl"],"text":"first line\nsecond line"},
    {"id":"cbo","triggers":[".cbo"],"text":"confirm"}]}"#;

fn app_with(shortcut: &str) -> (Typist, Desk) {
    let mut a = Typist::new();
    a.set_config(config::parse(&CFG.replace("SHORTCUT", shortcut)).unwrap());
    let d = Desk {
        now: 1_000_000,
        window: 10,
        focus: 11,
        down: [false; 8],
        list: List::Closed,
        apps: HashMap::new(),
    };
    (a, d)
}

/// The window in front and the time are the ones seen last, so a key is not taken for a
/// move somewhere else.
fn here(a: &mut Typist, d: &Desk) {
    a.last_fg = d.window;
    a.last_focus = d.focus;
    a.last_key = d.now;
}

fn down(a: &mut Typist, d: &mut Desk, key: Key) -> Out {
    here(a, d);
    a.handle(
        Event::Key {
            key,
            scan: 0,
            down: true,
        },
        d,
    )
}

fn up(a: &mut Typist, d: &mut Desk, key: Key) -> Out {
    a.handle(
        Event::Key {
            key,
            scan: 0,
            down: false,
        },
        d,
    )
}

fn typed(a: &mut Typist, s: &str) {
    a.buf.extend(s.chars());
}

impl Write {
    /// Backspaces sent and text pasted.
    fn summary(&self) -> (usize, Option<String>) {
        let back = match self.erase {
            Erase::Back(n) => n,
            _ => 0,
        };
        let paste = match &self.put {
            Put::Paste { text, .. } if typed_len(text) > 0 => Some(text.clone()),
            _ => None,
        };
        (back, paste)
    }
}

/// The write an answer holds (the first, and the only one expected).
fn wrote(out: Out) -> (usize, Option<String>) {
    job(out).summary()
}

fn job(out: Out) -> Write {
    out.actions
        .into_iter()
        .find_map(|a| match a {
            Action::Write(w) => Some(w),
            _ => None,
        })
        .expect("expected a job that writes")
}

fn quiet(out: &Out) -> bool {
    !out.actions.iter().any(|a| matches!(a, Action::Write(_)))
}

fn timer(a: &mut Typist, d: &mut Desk, t: Timer) -> Out {
    a.handle(Event::Timer(t), d)
}

#[test]
fn one_match_is_written_on_the_press() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "ok see");
    up(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, LCTRL);
    let out = down(&mut a, &mut d, SPACE);
    assert!(out.swallow);
    assert_eq!(wrote(out), (3, Some("see you at noon !".into())));
    assert!(a.choice.is_none());
    // Ctrl+Space again: only our own text before the caret, nothing typed to replace
    let r = down(&mut a, &mut d, SPACE);
    assert!(!r.swallow && quiet(&r));
}

#[test]
fn several_matches_cycle_and_write_on_release() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    assert!(quiet(&down(&mut a, &mut d, SPACE))); // eaten, nothing written yet
    assert!(down(&mut a, &mut d, SPACE).swallow);
    assert!(down(&mut a, &mut d, SPACE).swallow);
    // still held after the wait: the list shows, on the third
    let out = timer(&mut a, &mut d, Timer::List);
    match out.actions.as_slice() {
        [Action::ShowChoice { cands, typed, .. }] => {
            assert_eq!(cands, &vec![0, 1, 2]);
            assert_eq!(typed, "confirm your");
            assert_eq!(a.choice_sel(), Some(2));
        }
        _ => panic!("the list should show"),
    }
    down(&mut a, &mut d, LSHIFT);
    assert_eq!(
        down(&mut a, &mut d, SPACE).actions,
        vec![Action::MoveChoice(1)]
    );
    up(&mut a, &mut d, LSHIFT);
    let out = up(&mut a, &mut d, LCTRL);
    assert!(!out.swallow);
    assert_eq!(wrote(out), (12, Some("confirm your main booking".into())));
    assert!(a.choice.is_none());
    assert_eq!(a.typed_from, a.buf.len()); // the written text is not hand-typed
}

#[test]
fn a_quick_tap_writes_the_first_without_a_list() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    assert!(quiet(&down(&mut a, &mut d, SPACE)));
    let out = up(&mut a, &mut d, LCTRL);
    assert_eq!(
        wrote(out),
        (12, Some("confirm your main booking, in person".into()))
    );
    // the wait ends after the choice: no flash
    assert!(timer(&mut a, &mut d, Timer::List).actions.is_empty());
}

#[test]
fn escape_and_other_keys_write_nothing() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    let out = down(&mut a, &mut d, ESC);
    assert!(out.swallow && quiet(&out));
    assert!(quiet(&up(&mut a, &mut d, LCTRL)));
    assert_eq!(a.buf.iter().collect::<String>(), "confirm your");

    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    // Ctrl+A: the choice is dropped and the shortcut goes to the application
    let r = down(&mut a, &mut d, letter('a'));
    assert!(!r.swallow && quiet(&r));
    assert!(a.choice.is_none());
    assert!(quiet(&up(&mut a, &mut d, LCTRL)));
}

#[test]
fn a_shortcut_without_modifier_opens_the_list_and_enter_writes() {
    let (mut a, mut d) = app_with("f9");
    typed(&mut a, "confirm your");
    assert!(quiet(&down(&mut a, &mut d, F9)));
    assert!(matches!(
        timer(&mut a, &mut d, Timer::List).actions.as_slice(),
        [Action::ShowChoice { typed, note: None, .. }] if typed == "confirm your"
    ));
    let r = down(&mut a, &mut d, DOWN);
    assert!(r.swallow && r.actions == vec![Action::MoveChoice(1)]);
    let r = down(&mut a, &mut d, F9);
    assert!(r.swallow && r.actions == vec![Action::MoveChoice(2)]);
    let r = down(&mut a, &mut d, UP);
    assert!(r.swallow && r.actions == vec![Action::MoveChoice(1)]);
    let out = down(&mut a, &mut d, ENTER);
    assert!(out.swallow);
    assert_eq!(wrote(out), (12, Some("confirm your main booking".into())));
}

#[test]
fn backspace_takes_back_only_a_single_line() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "see");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    up(&mut a, &mut d, LCTRL);
    let out = down(&mut a, &mut d, BACK);
    assert!(out.swallow);
    assert_eq!(wrote(out), (17, None)); // "see you at noon !" out, "see" typed back
    assert_eq!(a.buf.iter().collect::<String>(), "see");

    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "first");
    down(&mut a, &mut d, LCTRL);
    assert_eq!(
        wrote(down(&mut a, &mut d, SPACE)),
        (5, Some("first line\nsecond line".into()))
    );
    up(&mut a, &mut d, LCTRL);
    // several lines: a plain Backspace for the application
    let r = down(&mut a, &mut d, BACK);
    assert!(!r.swallow && quiet(&r));
}

#[test]
fn only_the_hand_typed_run_is_replaced() {
    // a trigger written, then "con" typed: the prefix is "con" only
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, ".lmtg");
    a.expand(3, 5, 5, Tail::Key(SPACE));
    typed(&mut a, "con");
    down(&mut a, &mut d, LCTRL);
    assert!(quiet(&down(&mut a, &mut d, SPACE)));
    assert_eq!(a.choice.as_ref().map(|c| c.len), Some(3));
    let out = up(&mut a, &mut d, LCTRL);
    assert_eq!(wrote(out).0, 3);

    // "confirm" came from a snippet, " your" was typed: only "your" may go
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, ".cbo");
    a.expand(5, 4, 4, Tail::None);
    typed(&mut a, " your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    assert_eq!(a.choice.as_ref().map(|c| c.len), Some(4));
}

#[test]
fn undo_after_ctrl_space_keeps_the_next_space_plain() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, ".lm");
    down(&mut a, &mut d, LCTRL);
    assert_eq!(
        wrote(down(&mut a, &mut d, SPACE)),
        (3, Some("see you at noon !".into()))
    );
    up(&mut a, &mut d, LCTRL);
    assert!(down(&mut a, &mut d, BACK).swallow);
    assert!(a.suppress);
    assert_eq!(a.buf.iter().collect::<String>(), ".lm");
    // the space after it is only a space, the word is not guessed again
    let r = down(&mut a, &mut d, SPACE);
    assert!(!r.swallow && quiet(&r));
    assert!(!a.suppress);
}

#[test]
fn what_was_typed_is_forgotten_after_a_while_or_in_another_box() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "abc");
    down(&mut a, &mut d, BACK);
    assert_eq!(a.buf.len(), 2);

    here(&mut a, &d);
    a.last_key -= FORGET_MS + 1000;
    a.handle(
        Event::Key {
            key: BACK,
            scan: 0,
            down: true,
        },
        &mut d,
    );
    assert!(a.buf.is_empty());

    typed(&mut a, "abc");
    here(&mut a, &d);
    a.last_focus ^= 0x5A5A; // the focus moved to another control of the same window
    a.handle(
        Event::Key {
            key: BACK,
            scan: 0,
            down: true,
        },
        &mut d,
    );
    assert!(a.buf.is_empty());
}

#[test]
fn ctrl_space_again_puts_the_next_one_in_place() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    let out = up(&mut a, &mut d, LCTRL); // quick tap: the first one
    assert_eq!(
        wrote(out).1.as_deref(),
        Some("confirm your main booking, in person")
    );
    // again: the second one replaces it, Backspaces for exactly what was written
    down(&mut a, &mut d, LCTRL);
    assert!(quiet(&down(&mut a, &mut d, SPACE)));
    let out = up(&mut a, &mut d, LCTRL);
    assert_eq!(wrote(out), (36, Some("confirm your main booking".into())));
    // and again: the third, a list of several lines, then round to the first
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    let out = up(&mut a, &mut d, LCTRL);
    assert_eq!(
        wrote(out),
        (25, Some("confirm your list:\n1. one\n2. two".into()))
    );
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    let w = job(up(&mut a, &mut d, LCTRL));
    // several lines: not Backspaces, found and selected through UI Automation
    assert_eq!(w.summary().0, 0);
    assert_eq!(
        w.erase,
        Erase::Select("confirm your list:\n1. one\n2. two".into())
    );
    // Backspace's undo still brings back what was typed, after a one-line text
    up(&mut a, &mut d, LCTRL);
    assert_eq!(wrote(down(&mut a, &mut d, BACK)), (36, None));
    assert_eq!(a.buf.iter().collect::<String>(), "confirm your");
}

#[test]
fn ctrl_space_again_only_straight_after() {
    // another key in between: a normal completion (nothing typed by hand: not ours)
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    up(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, LEFT);
    down(&mut a, &mut d, LCTRL);
    let r = down(&mut a, &mut d, SPACE);
    assert!(!r.swallow && a.choice.is_none());
    up(&mut a, &mut d, LCTRL);
    // too late
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    up(&mut a, &mut d, LCTRL);
    a.last_write.as_mut().unwrap().at -= RETAP_MS + 1;
    down(&mut a, &mut d, LCTRL);
    let r = down(&mut a, &mut d, SPACE);
    assert!(!r.swallow);
    up(&mut a, &mut d, LCTRL);
    // a single match: nothing to switch to, the key goes on
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "see");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    let r = down(&mut a, &mut d, SPACE);
    assert!(!r.swallow && quiet(&r));
}

#[test]
fn a_refused_write_is_forgotten() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    let out = up(&mut a, &mut d, LCTRL);
    assert!(!quiet(&out));
    assert!(a.last_write.is_some());
    // the box refused it: nothing on screen to switch or undo
    a.forget_write();
    assert!(a.last_write.is_none());
    assert!(matches!(a.last, Last::None));
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    // Ctrl+Space again starts afresh: there is nothing typed to complete
    assert!(a.choice.as_ref().map_or(true, |c| c.over.is_none()));
}

#[test]
fn cannot_switch_writes_nothing_and_keeps_the_note() {
    let (mut a, mut d) = app_with("ctrl+space");
    typed(&mut a, "confirm your");
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    down(&mut a, &mut d, SPACE);
    up(&mut a, &mut d, LCTRL); // the second
    down(&mut a, &mut d, LCTRL);
    down(&mut a, &mut d, SPACE);
    up(&mut a, &mut d, LCTRL); // the third: several lines
    down(&mut a, &mut d, LCTRL);
    let out = down(&mut a, &mut d, SPACE);
    // several lines: the look is asked for at once
    assert!(out.actions.contains(&Action::LookForWritten));
    // the look found nothing: the list opens with the note
    let out = a.handle(Event::NotFound, &mut d);
    assert!(matches!(
        out.actions.as_slice(),
        [Action::ShowChoice {
            note: Some(CANNOT),
            ..
        }]
    ));
    let out = up(&mut a, &mut d, LCTRL);
    assert!(quiet(&out));
    assert!(out
        .actions
        .contains(&Action::StartTimer(Timer::Note, NOTE_MS)));
    assert!(a.choice.is_none());
}

#[test]
fn picks() {
    assert_eq!(pick(true, SPACE, SPACE, false, false), Pick::Next);
    assert_eq!(pick(true, SPACE, SPACE, true, false), Pick::Prev);
    assert_eq!(pick(true, SPACE, ESC, false, false), Pick::Cancel);
    assert_eq!(pick(true, SPACE, ENTER, false, false), Pick::Other);
    assert_eq!(pick(true, SPACE, DOWN, false, false), Pick::Other);
    assert_eq!(pick(false, F9, ENTER, false, false), Pick::Write);
    assert_eq!(pick(false, F9, DOWN, false, false), Pick::Next);
    let mut c = Choice {
        len: 1,
        cands: vec![4, 5, 6],
        idx: 0,
        fg: 0,
        hold: true,
        shown: false,
        over: None,
        cannot: false,
    };
    c.step(true);
    assert_eq!(c.idx, 2);
    c.step(false);
    assert_eq!(c.idx, 0);
}

#[test]
fn simple_texts() {
    assert!(simple("confirm your main booking"));
    assert!(simple("café, déjà vu"));
    assert!(!simple("two\nlines"));
    assert!(!simple("a\ttab"));
    assert!(!simple("smile \u{1F600}"));
    assert!(!simple("e\u{0301}"));
    assert!(!simple("\u{2764}\u{FE0F}"));
    assert!(!simple(""));
}

// ── programs left alone (skip_apps) ─────────────────────────────────────────────────

const VM: isize = 20;

fn with_vm(settings: &str) -> Run {
    let mut r = real_with(settings);
    r.d.apps.insert(VM, "VirtualBoxVM.exe".into());
    r
}

/// In a window left alone every key reaches the application, nothing is written, listed
/// or taken back.
fn nothing_happens(r: &mut Run) {
    let before = r.writes().len();
    r.type_text(".lmtg .lmtf ..help ");
    r.wait(1000);
    r.down(LCTRL);
    assert!(!r.tap(SPACE));
    r.up(LCTRL);
    r.wait(500);
    assert!(!r.tap(BACK));
    r.type_text(".cb");
    r.wait(1000);
    // the Backspace went to the application as a plain Backspace
    assert_eq!(r.screen, ".lmtg .lmtf ..help.cb");
    assert_eq!(r.writes().len(), before);
    assert_eq!(r.d.list, List::Closed);
    assert!(r.timers.is_empty() || r.timers.keys().all(|t| *t != Timer::Pending));
}

#[test]
fn skip_a_vm_window_by_default() {
    let mut r = with_vm("{}");
    r.d.window = VM;
    nothing_happens(&mut r);
    // same keys in an ordinary window still work
    r.d.window = 10;
    r.screen.clear();
    r.type_text(".lmtg");
    assert_eq!(r.screen, "see you at noon !");
}

#[test]
fn skip_list_from_the_file() {
    // empty: nothing is left alone, the VM window gets snippets like any other
    let mut r = with_vm(r#"{"skip_apps":[]}"#);
    r.d.window = VM;
    r.type_text(".lmtg");
    assert_eq!(r.screen, "see you at noon !");
    // custom: only the programs named
    let mut r = with_vm(r#"{"skip_apps":["NOTEPAD.EXE"]}"#);
    r.d.window = VM;
    r.type_text(".lmtg");
    assert_eq!(r.screen, "see you at noon !");
    r.d.window = 10;
    r.screen.clear();
    nothing_happens(&mut r);
}

#[test]
fn skip_memory_resets_going_in_and_out() {
    let mut r = with_vm("{}");
    // half a trigger in the editor, a word in the VM, back: the half is forgotten
    r.type_text(".lm");
    r.d.window = VM;
    r.type_text("tg");
    r.d.window = 10;
    r.type_text("tg");
    assert_eq!(r.screen, ".lmtgtg");
    assert!(r.writes().is_empty());
    // a snippet written in the editor cannot be taken back from the VM
    r.screen.clear();
    r.type_text(" .lmtg");
    r.d.window = VM;
    assert!(!r.tap(BACK));
    assert_eq!(r.writes().len(), 1);
    // nor once back in the editor
    r.d.window = 10;
    assert!(!r.tap(BACK));
    assert_eq!(r.writes().len(), 1);
}

#[test]
fn skip_a_wait_that_ends_in_a_vm_writes_nothing() {
    let mut r = with_vm("{}");
    r.type_text(".cb");
    assert!(r.timers.contains_key(&Timer::Pending));
    // the VM window comes to the front before the wait is over (a click, Alt+Tab)
    r.d.window = VM;
    r.wait(1000);
    assert!(r.writes().is_empty());
    assert_eq!(r.screen, ".cb");
}

#[test]
fn skip_closes_a_list_left_open() {
    let mut r = with_vm("{}");
    r.type_text("so .cbi ");
    assert_eq!(r.d.list, List::Big);
    r.d.window = VM;
    assert!(!r.tap(letter('a')));
    assert_eq!(r.d.list, List::Closed);
}

// ── what an outside review found (2026-12) ──────────────────────────────────────────────

/// A dead key as Windows treats it (checked with ToUnicodeEx on a French layout): it
/// waits in the application; the next letter joins it, and a Backspace takes only it away.
fn type_dead(r: &mut Run) {
    r.tap(DEAD_CIRC);
}

#[test]
fn a_wait_that_ends_in_another_window_writes_nothing() {
    let mut r = real();
    r.type_text(".cb");
    // a dialog takes the focus before the 350 ms are over, with no key and no click
    r.d.window = 12;
    r.wait(1000);
    assert!(r.writes().is_empty());
    // the same for another text box of the same window
    let mut r = real();
    r.type_text(".cb");
    r.d.focus = 99;
    r.wait(1000);
    assert!(r.writes().is_empty());
}

#[test]
fn backspace_does_not_count_an_emoji_text() {
    // one line, but the application takes the last sign away in one Backspace where we
    // count two characters: taking it back would eat the user's own text
    for text in ["Thanks \u{1F44D}\u{1F3FD}", "I \u{2764}\u{FE0F} it", "a\tb"] {
        let cfg = serde_json::json!({"version": 1, "snippets": [{"triggers": [".ok"], "text": text}]});
        let mut r = Run::new(&cfg.to_string());
        r.type_text("Hello .ok");
        assert_eq!(r.screen, format!("Hello {text}"));
        assert!(!r.tap(BACK), "{text:?}: a plain Backspace for the application");
        assert_eq!(r.writes().len(), 1);
    }
}

#[test]
fn backspace_after_a_dead_key_takes_only_the_dead_key() {
    let mut r = real();
    r.type_text(".l");
    type_dead(&mut r);
    r.t.handle(Event::Key { key: BACK, scan: 0, down: true }, &mut r.d);
    assert_eq!(r.buf(), ".l");
    r.type_text("mtg");
    assert_eq!(r.writes().len(), 1);
}

#[test]
fn space_after_a_dead_key_gives_the_sign_alone() {
    let mut r = real();
    type_dead(&mut r);
    assert!(!r.tap(SPACE));
    r.type_text("e");
    // on screen: ^e, not ê
    assert_eq!(r.buf(), "^e");
}

#[test]
fn a_dead_key_ends_the_wait() {
    let mut r = real();
    r.type_text(".cb");
    type_dead(&mut r);
    // the application holds a waiting ^: Backspaces now would come out one short
    r.wait(1000);
    assert!(r.writes().is_empty());
    let mut r = real();
    r.type_text(".cb");
    type_dead(&mut r);
    r.type_text(",");
    assert!(r.writes().is_empty());
}

#[test]
fn a_trigger_that_ends_with_a_dead_key_letter_lets_the_letter_through() {
    let mut r = Run::new(r#"{"version":1,"snippets":[{"triggers":[".fê"],"text":"party"}]}"#);
    r.type_text(".f");
    type_dead(&mut r);
    // the application must get the e, or its ^ still waits and eats our first Backspace
    assert!(!r.down(letter('e')));
    r.wait(500);
    let w = r.writes();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].erase, Erase::Back(3));
}

#[test]
fn us_international_dead_keys_join() {
    assert_eq!(compose('\'', 'e'), Some('é'));
    assert_eq!(compose('\'', 'c'), Some('ç'));
    assert_eq!(compose('"', 'u'), Some('ü'));
}

#[test]
fn a_character_past_ffff_is_not_lost_from_the_count() {
    // an emoji sent as two halves (VK_PACKET): not a character we can count
    let mut r = real();
    r.type_text(".lm");
    for scan in [0xD83D, 0xDE00] {
        r.t.handle(Event::Key { key: Key::PACKET, scan, down: true }, &mut r.d);
    }
    r.type_text("tg");
    assert!(r.writes().is_empty());
}
