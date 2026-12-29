//! Which key: the one numbering every platform uses here. The numbers are Windows'
//! virtual-key codes (the Windows side passes them as they come; the Linux side maps its
//! own key codes to them). Only this file shows them: everywhere else a key has a name.

/// A key, not the character it makes (that depends on the keyboard layout, see
/// `Probe::char_of`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key(pub u16);

impl Key {
    pub const BACKSPACE: Key = Key(0x08);
    pub const TAB: Key = Key(0x09);
    pub const ENTER: Key = Key(0x0D);
    /// Shift, Ctrl and Alt when the side is not told.
    pub const SHIFT: Key = Key(0x10);
    pub const CTRL: Key = Key(0x11);
    pub const ALT: Key = Key(0x12);
    pub const PAUSE: Key = Key(0x13);
    pub const CAPS_LOCK: Key = Key(0x14);
    pub const ESCAPE: Key = Key(0x1B);
    pub const SPACE: Key = Key(0x20);
    pub const PAGE_UP: Key = Key(0x21);
    pub const PAGE_DOWN: Key = Key(0x22);
    pub const END: Key = Key(0x23);
    pub const HOME: Key = Key(0x24);
    pub const LEFT: Key = Key(0x25);
    pub const UP: Key = Key(0x26);
    pub const RIGHT: Key = Key(0x27);
    pub const DOWN: Key = Key(0x28);
    pub const PRINT_SCREEN: Key = Key(0x2C);
    pub const INSERT: Key = Key(0x2D);
    pub const DELETE: Key = Key(0x2E);
    pub const LEFT_WIN: Key = Key(0x5B);
    pub const RIGHT_WIN: Key = Key(0x5C);
    /// The context-menu key.
    pub const MENU: Key = Key(0x5D);
    pub const F1: Key = Key(0x70);
    pub const F24: Key = Key(0x87);
    pub const NUM_LOCK: Key = Key(0x90);
    pub const SCROLL_LOCK: Key = Key(0x91);
    pub const LEFT_SHIFT: Key = Key(0xA0);
    pub const RIGHT_SHIFT: Key = Key(0xA1);
    pub const LEFT_CTRL: Key = Key(0xA2);
    pub const RIGHT_CTRL: Key = Key(0xA3);
    pub const LEFT_ALT: Key = Key(0xA4);
    /// AltGr on most European layouts.
    pub const RIGHT_ALT: Key = Key(0xA5);
    /// The first and last of the browser, volume, media and launch keys.
    const MEDIA_FIRST: Key = Key(0xA6);
    const MEDIA_LAST: Key = Key(0xB7);
    /// A key that carries a character in its scan code (Windows' VK_PACKET: an on-screen
    /// keyboard, a remote desktop).
    pub const PACKET: Key = Key(0xE7);
    /// No real key (some keyboards send it with Fn).
    pub const NONE: Key = Key(0xFF);

    /// F1 to F24.
    pub const fn function(n: u16) -> Key {
        Key(Key::F1.0 + n - 1)
    }

    /// The key of a letter (A to Z) or a digit, as written on a US keyboard.
    pub fn of_char(c: char) -> Option<Key> {
        let c = c.to_ascii_uppercase();
        (c.is_ascii_uppercase() || c.is_ascii_digit()).then_some(Key(c as u16))
    }

    pub fn is_function(self) -> bool {
        (Key::F1.0..=Key::F24.0).contains(&self.0)
    }

    /// Page Up and Down, End, Home and the arrows: the caret moves.
    pub fn moves_caret(self) -> bool {
        (Key::PAGE_UP.0..=Key::DOWN.0).contains(&self.0)
    }

    /// Browser, volume, media and launch keys.
    pub fn is_media(self) -> bool {
        (Key::MEDIA_FIRST.0..=Key::MEDIA_LAST.0).contains(&self.0)
    }
}

/// Punctuation keys, named by what they make on a US keyboard (other layouts put other
/// characters there: ask `Probe::char_of`). Used by the tests and the Linux key map.
#[allow(dead_code)]
impl Key {
    pub const COMMA: Key = Key(0xBC);
    pub const PERIOD: Key = Key(0xBE);
    pub const SLASH: Key = Key(0xBF);
    /// On a French keyboard: the dead ^.
    pub const RIGHT_BRACKET: Key = Key(0xDD);
    pub const QUOTE: Key = Key(0xDE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_groups() {
        assert_eq!(Key::function(9), Key(0x78));
        assert_eq!(Key::function(24), Key::F24);
        assert!(Key::function(12).is_function() && !Key::SPACE.is_function());
        assert!(Key::HOME.moves_caret() && Key::DOWN.moves_caret() && !Key::INSERT.moves_caret());
        assert!(Key(0xAD).is_media() && !Key::RIGHT_ALT.is_media());
        assert_eq!(Key::of_char('j'), Some(Key(0x4A)));
        assert_eq!(Key::of_char('7'), Some(Key(0x37)));
        assert_eq!(Key::of_char('.'), None);
    }
}
