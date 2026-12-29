//! Typing on the user's behalf: one SendInput call per job, so nothing they type can
//! land in the middle of it.

use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Marks our own key events so the hook lets them through untouched.
pub const MAGIC: usize = 0x534E_4950;
/// The last key of a job that lifted modifiers (see `mark_end`).
pub const MAGIC_END: usize = 0x534E_4951;

const VK_MASK: u16 = 0xE8; // unassigned: keeps a released Alt or Win from opening a menu

pub struct Batch {
    v: Vec<INPUT>,
    /// A paste in this batch: where its Ctrl+V sits, the text, how newlines would be typed.
    paste: Option<(usize, String, bool)>,
    /// Before anything else, select this text (what we wrote, just before the caret) so
    /// the paste goes over it. If it cannot be found as it is, the batch is dropped.
    select: Option<String>,
    /// What the Backspaces (or the selection) take away, as typed: in a plain Edit or
    /// RichEdit box it is replaced directly, without keys or clipboard (see `direct`).
    direct: Option<String>,
    /// Where the Backspaces sit: first event, how many events.
    back: Option<(usize, usize)>,
    /// What the list shows if such a box refuses the write (see `app::not_written`).
    refused: Option<crate::core::Refused>,
    /// Where the closing marker sits (see `mark_end`), when there is one.
    end: Option<usize>,
}

fn key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

fn unit(u: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: u,
                dwFlags: if up {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_UNICODE
                },
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

impl Batch {
    pub fn new() -> Batch {
        Batch {
            v: Vec::new(),
            paste: None,
            select: None,
            direct: None,
            back: None,
            refused: None,
            end: None,
        }
    }

    pub fn tap(&mut self, vk: u16) {
        self.v.push(key(vk, false));
        self.v.push(key(vk, true));
    }

    /// Lift the modifier keys the user is holding, so Ctrl+Backspace is not what the app sees.
    pub fn release(&mut self, held: &[u16]) {
        for &vk in held {
            if matches!(vk, 0xA4 | 0xA5 | 0x5B | 0x5C) {
                self.tap(VK_MASK);
            }
            self.v.push(key(vk, true));
        }
    }

    /// Put them back down: the user is still holding them.
    pub fn press(&mut self, held: &[u16]) {
        for &vk in held {
            self.v.push(key(vk, false));
        }
    }

    /// Ends a job that lifted modifier keys with a marker the hook recognises. Only when
    /// the marker comes back do we know every key queued before the job has been seen,
    /// so only then is it safe to decide which modifiers to put back down.
    pub fn mark_end(&mut self, held: &[u16]) {
        if held.is_empty() {
            return;
        }
        let mut k = key(VK_MASK, false);
        k.Anonymous.ki.dwExtraInfo = MAGIC_END;
        self.end = Some(self.v.len());
        self.v.push(k);
        self.v.push(key(VK_MASK, true));
    }

    pub fn backspaces(&mut self, n: usize) {
        self.back = Some((self.v.len(), 2 * n));
        for _ in 0..n {
            self.tap(VK_BACK.0);
        }
    }

    /// Returns how many characters the application now holds for this text.
    pub fn text(&mut self, s: &str, enter_for_newline: bool) -> usize {
        let mut n = 0;
        for c in s.chars() {
            match c {
                '\r' => continue,
                '\n' => {
                    if enter_for_newline {
                        self.tap(VK_RETURN.0);
                    } else {
                        self.v.push(key(VK_SHIFT.0, false));
                        self.tap(VK_RETURN.0);
                        self.v.push(key(VK_SHIFT.0, true));
                    }
                }
                '\t' => self.tap(VK_TAB.0),
                c => {
                    let mut b = [0u16; 2];
                    for u in c.encode_utf16(&mut b).iter() {
                        self.v.push(unit(*u, false));
                        self.v.push(unit(*u, true));
                    }
                }
            }
            n += 1;
        }
        n
    }

    /// Puts the text in at once, as a paste does (see `clip`). Returns the same count as
    /// `text`. If the clipboard cannot be had, the text is typed instead.
    pub fn paste(&mut self, s: &str, enter_for_newline: bool) -> usize {
        let n = crate::core::typed_len(s);
        if n == 0 {
            return 0;
        }
        if self.paste.is_some() {
            return self.text(s, enter_for_newline);
        }
        self.paste = Some((self.v.len(), s.to_string(), enter_for_newline));
        self.v.push(key(VK_CONTROL.0, false));
        self.tap(0x56); // V
        self.v.push(key(VK_CONTROL.0, true));
        n
    }

    /// The paste is to go over `written`, found and selected through UI Automation (see
    /// `uia`). Only for a batch that pastes: it is sent from the message loop.
    pub fn over(&mut self, written: &str) {
        self.select = Some(written.to_string());
    }

    /// The paste replaces `old` (what the Backspaces take away, or the selection): in a
    /// plain Edit or RichEdit box, it is written there directly, or not at all (`refused`
    /// says what the list then shows).
    pub fn replacing(&mut self, old: &str, refused: crate::core::Refused) {
        self.direct = Some(old.to_string());
        self.refused = Some(refused);
    }

    /// Only the closing marker (nothing when no modifier was lifted): what still goes out
    /// when the paste is given up, so the modifiers held go back down.
    fn marker(&self) -> &[INPUT] {
        &self.v[self.end.unwrap_or(self.v.len())..]
    }

    pub fn send(self) {
        if self.paste.is_some() || crate::clip::busy() {
            crate::clip::defer(self);
        } else {
            self.send_now();
        }
    }

    /// Called from the message loop for a batch that pastes, never from the hook.
    pub fn send_now(mut self) {
        if let (Some(old), Some((at, text, _))) = (self.direct.take(), self.paste.as_ref()) {
            let done = crate::direct::replace(&old, text);
            if done != crate::direct::Outcome::NotABox {
                // done in the box itself, or not at all: only the keys around it still go
                // (modifiers lifted and put back, what follows the snippet), never the
                // Backspaces nor a paste
                let mut keys: Vec<INPUT> = Vec::with_capacity(self.v.len());
                for (i, k) in self.v[..*at].iter().enumerate() {
                    if !self.back.map_or(false, |(b, n)| i >= b && i < b + n) {
                        keys.push(*k);
                    }
                }
                keys.extend_from_slice(&self.v[at + 4..]);
                send_keys(&keys);
                if done == crate::direct::Outcome::Refused {
                    crate::app::not_written(self.refused.take());
                }
                return;
            }
        }
        if let Some(written) = self.select.take() {
            if !crate::uia::select_written(&written) {
                crate::app::cannot_switch();
                return; // not found as we wrote it: nothing is touched
            }
        }
        let send = send_keys;
        if let Some((at, text, enter)) = self.paste.take() {
            if crate::clip::put(&text) {
                // what comes before the Ctrl+V goes now; the Ctrl+V once the clipboard is free
                let front = unsafe { GetForegroundWindow() };
                send(&self.v[..at]);
                crate::clip::settle();
                if unsafe { GetForegroundWindow() } != front {
                    // another window came to the front during the wait: the text is not
                    // for it, and neither is the Space or Enter that follows
                    send(self.marker());
                    crate::clip::restore();
                    crate::app::not_written(self.refused.take());
                    return;
                }
                // marked first: the application may read while the keys are still going out
                crate::clip::pasted();
                send(&self.v[at..]);
                return;
            }
            let mut typed = Batch::new();
            typed.text(&text, enter);
            self.v.splice(at..at + 4, typed.v);
        }
        send(&self.v);
    }
}

/// How many of the keys SendInput took, of how many.
fn send_keys(v: &[INPUT]) {
    for chunk in v.chunks(2000) {
        unsafe { SendInput(chunk, std::mem::size_of::<INPUT>() as i32) };
    }
}

/// A real key that was held back during a paste goes in now, as it was typed.
pub fn replay(k: &crate::clip::Held) {
    let mut flags = if k.down {
        KEYBD_EVENT_FLAGS(0)
    } else {
        KEYEVENTF_KEYUP
    };
    if k.flags & 1 != 0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let mut i = key(k.vk as u16, !k.down);
    if k.vk == 0xE7 {
        // a character sent by another program (on-screen keyboard): as it came
        i = unit(k.scan as u16, !k.down);
    } else {
        i.Anonymous.ki.wScan = k.scan as u16;
        i.Anonymous.ki.dwFlags = flags;
    }
    unsafe {
        SendInput(&[i], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
impl Batch {
    /// For the tests: how many Backspaces this batch sends, and the text it pastes.
    pub fn summary(&self) -> (usize, Option<String>) {
        let back = self
            .v
            .iter()
            .filter(|i| unsafe {
                i.Anonymous.ki.wVk == VK_BACK && i.Anonymous.ki.dwFlags == KEYBD_EVENT_FLAGS(0)
            })
            .count();
        (back, self.paste.as_ref().map(|p| p.1.clone()))
    }

    /// For the tests: how many keys go out when the paste is given up.
    pub fn given_up(&self) -> usize {
        self.marker().len()
    }

    /// For the tests: what this batch selects first, to paste over it.
    pub fn selects(&self) -> Option<String> {
        self.select.clone()
    }
}
