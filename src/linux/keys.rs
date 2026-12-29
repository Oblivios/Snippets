//! Linux key codes (the kernel's, as evdev gives them) and the shared numbering
//! (`core::Key`, Windows' virtual-key codes). Only this file knows both.

use crate::core::Key;

pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_V: u16 = 47;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_CAPSLOCK: u16 = 58;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;
pub const KEY_A: u16 = 30;
pub const KEY_Z: u16 = 44;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_TASK: u16 = 0x117;
pub const BTN_TOUCH: u16 = 0x14a;

/// The kernel's letter keys, in the order of a US keyboard's rows.
const LETTERS: [(u16, char); 26] = [
    (16, 'Q'), (17, 'W'), (18, 'E'), (19, 'R'), (20, 'T'), (21, 'Y'), (22, 'U'), (23, 'I'),
    (24, 'O'), (25, 'P'), (30, 'A'), (31, 'S'), (32, 'D'), (33, 'F'), (34, 'G'), (35, 'H'),
    (36, 'J'), (37, 'K'), (38, 'L'), (44, 'Z'), (45, 'X'), (46, 'C'), (47, 'V'), (48, 'B'),
    (49, 'N'), (50, 'M'),
];

/// Everything else that has a name in the shared numbering: (kernel code, Windows code).
const OTHERS: &[(u16, u16)] = &[
    (1, 0x1B),   // Esc
    (2, 0x31), (3, 0x32), (4, 0x33), (5, 0x34), (6, 0x35), (7, 0x36), (8, 0x37), (9, 0x38),
    (10, 0x39), (11, 0x30),
    (12, 0xBD),  // minus
    (13, 0xBB),  // equal
    (14, 0x08),  // Backspace
    (15, 0x09),  // Tab
    (26, 0xDB),  // [
    (27, 0xDD),  // ]
    (28, 0x0D),  // Enter
    (29, 0xA2),  // left Ctrl
    (39, 0xBA),  // ;
    (40, 0xDE),  // '
    (41, 0xC0),  // `
    (42, 0xA0),  // left Shift
    (43, 0xDC),  // backslash
    (51, 0xBC),  // ,
    (52, 0xBE),  // .
    (53, 0xBF),  // /
    (54, 0xA1),  // right Shift
    (55, 0x6A),  // keypad *
    (56, 0xA4),  // left Alt
    (57, 0x20),  // Space
    (58, 0x14),  // Caps Lock
    (59, 0x70), (60, 0x71), (61, 0x72), (62, 0x73), (63, 0x74), (64, 0x75), (65, 0x76),
    (66, 0x77), (67, 0x78), (68, 0x79), // F1 to F10
    (69, 0x90),  // Num Lock
    (70, 0x91),  // Scroll Lock
    (71, 0x67), (72, 0x68), (73, 0x69), // keypad 7 8 9
    (74, 0x6D),  // keypad -
    (75, 0x64), (76, 0x65), (77, 0x66), // keypad 4 5 6
    (78, 0x6B),  // keypad +
    (79, 0x61), (80, 0x62), (81, 0x63), (82, 0x60), // keypad 1 2 3 0
    (83, 0x6E),  // keypad .
    (86, 0xE2),  // the key left of Z on European keyboards
    (87, 0x7A), (88, 0x7B), // F11 F12
    (96, 0x0D),  // keypad Enter
    (97, 0xA3),  // right Ctrl
    (98, 0x6F),  // keypad /
    (99, 0x2C),  // Print Screen
    (100, 0xA5), // right Alt (AltGr)
    (102, 0x24), // Home
    (103, 0x26), // Up
    (104, 0x21), // Page Up
    (105, 0x25), // Left
    (106, 0x27), // Right
    (107, 0x23), // End
    (108, 0x28), // Down
    (109, 0x22), // Page Down
    (110, 0x2D), // Insert
    (111, 0x2E), // Delete
    (113, 0xAD), // mute
    (114, 0xAE), // volume down
    (115, 0xAF), // volume up
    (119, 0x13), // Pause
    (125, 0x5B), // left Win (Super)
    (126, 0x5C), // right Win
    (127, 0x5D), // menu
    (155, 0xB4), // mail
    (158, 0xA6), // browser back
    (159, 0xA7), // browser forward
    (163, 0xB0), // next track
    (164, 0xB3), // play/pause
    (165, 0xB1), // previous track
    (166, 0xB2), // stop
    (172, 0xAC), // browser home
    (173, 0xA8), // browser refresh
    (217, 0xAA), // search
];

/// A kernel code with no name in the shared numbering still gets a key of its own (its
/// character comes from the layout, see `Probe::char_of`), out of the way of all others.
const UNNAMED: u16 = 0x1000;

/// The shared key for a kernel key code.
pub fn key_of(code: u16) -> Key {
    if let Some((_, c)) = LETTERS.iter().find(|(k, _)| *k == code) {
        return Key(*c as u16);
    }
    if (183..=194).contains(&code) {
        return Key(0x7C + code - 183); // F13 to F24
    }
    match OTHERS.iter().find(|(k, _)| *k == code) {
        Some((_, vk)) => Key(*vk),
        None => Key(UNNAMED + code),
    }
}

/// The kernel key code for a shared key (the first one, where two share it: Enter).
pub fn code_of(key: Key) -> Option<u16> {
    if (0x41..=0x5A).contains(&key.0) {
        let c = key.0 as u8 as char;
        return LETTERS.iter().find(|(_, l)| *l == c).map(|(k, _)| *k);
    }
    if key.0 >= UNNAMED {
        return Some(key.0 - UNNAMED);
    }
    if (0x7C..=0x87).contains(&key.0) {
        return Some(183 + key.0 - 0x7C);
    }
    // Shift, Ctrl and Alt without a side: the left one
    let key = match key {
        Key::SHIFT => Key::LEFT_SHIFT,
        Key::CTRL => Key::LEFT_CTRL,
        Key::ALT => Key::LEFT_ALT,
        k => k,
    };
    OTHERS.iter().find(|(_, vk)| *vk == key.0).map(|(k, _)| *k)
}

/// Mouse buttons and a touch on a touchpad or screen: the caret may move.
pub fn is_click(code: u16) -> bool {
    (BTN_LEFT..=BTN_TASK).contains(&code) || code == BTN_TOUCH
}

/// The eight modifier keys, in the order of `core::MODIFIERS`.
pub const MODIFIER_CODES: [u16; 8] = [
    KEY_LEFTSHIFT,
    KEY_RIGHTSHIFT,
    KEY_LEFTCTRL,
    KEY_RIGHTCTRL,
    KEY_LEFTALT,
    KEY_RIGHTALT,
    KEY_LEFTMETA,
    KEY_RIGHTMETA,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MODIFIERS;

    #[test]
    fn names_go_both_ways() {
        assert_eq!(key_of(KEY_SPACE), Key::SPACE);
        assert_eq!(key_of(KEY_BACKSPACE), Key::BACKSPACE);
        assert_eq!(key_of(KEY_A), Key(0x41));
        assert_eq!(key_of(KEY_Z), Key(0x5A));
        assert_eq!(key_of(96), Key::ENTER);
        assert_eq!(code_of(Key::ENTER), Some(KEY_ENTER));
        assert_eq!(code_of(Key(0x56)), Some(KEY_V));
        assert_eq!(code_of(Key::CTRL), Some(KEY_LEFTCTRL));
        assert_eq!(key_of(240), Key(UNNAMED + 240));
        assert_eq!(code_of(key_of(240)), Some(240));
        for (code, vk) in MODIFIER_CODES.iter().zip(MODIFIERS) {
            assert_eq!(key_of(*code), vk);
            assert_eq!(code_of(vk), Some(*code));
        }
        for c in 1..=255u16 {
            let k = key_of(c);
            if c != 96 && k.0 < UNNAMED {
                assert_eq!(code_of(k), Some(c), "code {c}");
            }
        }
        assert!(key_of(103).moves_caret() && key_of(87).is_function() && key_of(115).is_media());
        assert!(is_click(BTN_LEFT) && is_click(BTN_TOUCH) && !is_click(KEY_ENTER));
    }
}
