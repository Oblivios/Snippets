//! Writing straight into a plain Edit or RichEdit box (classic Notepad, Windows 11
//! Notepad's RichEditD2DPT, WordPad, many settings boxes), without the clipboard: such a
//! box gives up on a paste when another program holds the clipboard for a moment, and it
//! never tries again.
//!
//! What is replaced (the letters typed, or what Ctrl+Space wrote) is selected with
//! EM_SETSEL and replaced with EM_REPLACESEL, which keeps the box's own Undo. Only when
//! the text just before the caret is exactly that. Messages, not keys: a message overtakes
//! keys still waiting in the box's queue, so Backspace keys and a message could land the
//! wrong way round, and a box read too early may not hold the last letters typed yet: it
//! is read again for a moment. If it never holds exactly that, nothing is written at all,
//! not even the clipboard way (Backspaces there once took one letter too few): a safe stop
//! beats a wrong write.

use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
/// A box that does not answer this fast is left to the clipboard way.
const WAIT_MS: u32 = 200;
/// Past this, a box is not read whole.
const MAX_LEN: usize = 1 << 20;
/// A box not (yet) holding what we expect is read again this often, this long.
const AGAIN_MS: u64 = 20;
const AGAIN_MAX_MS: u64 = 150;

/// What became of a write.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Outcome {
    /// Written in the box.
    Done,
    /// The focused control is not such a box: the caller goes its own way.
    NotABox,
    /// Such a box, but it does not hold exactly what was to be replaced, or did not
    /// answer: nothing may be written.
    Refused,
}

/// Why a box was not written into.
enum No {
    /// Worth reading again: the box may not have caught up with the keys yet.
    Differs,
    /// Not worth it (the box does not answer, or is too long).
    Fails,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// Line breaks held as "\r\n".
    Edit,
    /// Line breaks held as "\r", one position each.
    Rich,
}

fn kind(class: &str) -> Option<Kind> {
    let c = class.to_ascii_lowercase();
    if c == "edit" {
        Some(Kind::Edit)
    } else if c.starts_with("richedit") {
        Some(Kind::Rich)
    } else {
        None
    }
}

/// A text as the box holds it, in UTF-16.
fn held(text: &str, k: Kind) -> Vec<u16> {
    let t = text.replace('\r', "");
    let t = match k {
        Kind::Edit => t.replace('\n', "\r\n"),
        Kind::Rich => t.replace('\n', "\r"),
    };
    t.encode_utf16().collect()
}

/// Where what is replaced starts: `before` (the box's text up to the caret) must end with
/// exactly `old`.
fn start_of(before: &[u16], old: &[u16]) -> Option<usize> {
    (before.len() >= old.len() && before[before.len() - old.len()..] == *old)
        .then(|| before.len() - old.len())
}

unsafe fn send(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> Option<usize> {
    let mut out = 0usize;
    let ok = SendMessageTimeoutW(
        hwnd,
        msg,
        WPARAM(wp),
        LPARAM(lp),
        SMTO_ABORTIFHUNG,
        WAIT_MS,
        Some(&mut out),
    );
    (ok.0 != 0).then_some(out)
}

/// Where the box's selection starts and ends. Asked through the two pointers (Windows
/// carries them to the other program): the answer itself only holds 16 bits of each, too
/// few past 65535 characters.
unsafe fn selection(hwnd: HWND) -> Option<(usize, usize)> {
    let (mut a, mut b) = (u32::MAX, u32::MAX);
    send(hwnd, EM_GETSEL, &mut a as *mut u32 as usize, &mut b as *mut u32 as isize)?;
    (a != u32::MAX && b != u32::MAX).then_some((a as usize, b as usize))
}

/// The focused control of the window in front, when it is a box we can write into.
unsafe fn focused_box() -> Option<(HWND, Kind)> {
    let fg = GetForegroundWindow();
    let mut gi = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let tid = GetWindowThreadProcessId(fg, None);
    if tid == 0 || GetGUIThreadInfo(tid, &mut gi).is_err() || gi.hwndFocus.is_invalid() {
        return None;
    }
    let mut name = [0u16; 64];
    let n = GetClassNameW(gi.hwndFocus, &mut name);
    let class = String::from_utf16_lossy(&name[..n.max(0) as usize]);
    Some((gi.hwndFocus, kind(&class)?))
}

/// Replace `old`, just before the caret, by `new`. Unless `Done`, nothing has been changed.
pub fn replace(old: &str, new: &str) -> Outcome {
    unsafe { again(old, Some(new)) }
}

/// Is the focused control such a box, with exactly `old` just before the caret? Nothing is
/// changed (the look Ctrl+Space again makes before it shows the list).
pub fn find(old: &str) -> bool {
    unsafe { again(old, None) == Outcome::Done }
}

/// `replace_in`, read again while the box may still be catching up with the keys typed.
unsafe fn again(old: &str, new: Option<&str>) -> Outcome {
    let start = std::time::Instant::now();
    loop {
        let Some((hwnd, k)) = focused_box() else {
            return Outcome::NotABox;
        };
        match replace_in(hwnd, k, old, new) {
            Ok(()) => return Outcome::Done,
            Err(No::Differs) => {}
            Err(No::Fails) => return Outcome::Refused,
        }
        if start.elapsed().as_millis() as u64 + AGAIN_MS > AGAIN_MAX_MS {
            return Outcome::Refused;
        }
        crate::clip::wait_answering(AGAIN_MS);
    }
}

unsafe fn replace_in(hwnd: HWND, k: Kind, old: &str, new: Option<&str>) -> Result<(), No> {
    // EM_GETSEL and the others below time out when the box does not answer
    let (a, b) = selection(hwnd).ok_or(No::Fails)?;
    if a != b {
        // a selection, not a caret
        return Err(No::Differs);
    }
    let len = send(hwnd, WM_GETTEXTLENGTH, 0, 0).ok_or(No::Fails)?;
    if len > MAX_LEN {
        return Err(No::Fails);
    }
    let mut buf = vec![0u16; len + 1];
    let got = send(hwnd, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize).ok_or(No::Fails)?;
    buf.truncate(got);
    // a RichEdit hands out "\r\n" but counts a line break as one position
    let text: Vec<u16> = match k {
        Kind::Edit => buf,
        Kind::Rich => String::from_utf16_lossy(&buf)
            .replace("\r\n", "\r")
            .encode_utf16()
            .collect(),
    };
    let old_h = held(old, k);
    if a > text.len() {
        // the caret is past the text
        return Err(No::Differs);
    }
    let Some(start) = start_of(&text[..a], &old_h) else {
        // the text before the caret differs
        return Err(No::Differs);
    };
    let Some(new) = new else {
        return Ok(());
    };
    send(hwnd, EM_SETSEL, start, a as isize).ok_or(No::Fails)?;
    if selection(hwnd).ok_or(No::Fails)? != (start, a) {
        // the box selected something else
        return Err(No::Fails);
    }
    let mut new_h = held(new, k);
    new_h.push(0);
    // wParam TRUE: the box's own Undo takes it back. A time-out here may still land.
    send(hwnd, EM_REPLACESEL, 1, new_h.as_ptr() as isize).ok_or(No::Fails)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_by_class() {
        assert_eq!(kind("Edit"), Some(Kind::Edit));
        assert_eq!(kind("RICHEDIT50W"), Some(Kind::Rich));
        assert_eq!(kind("RichEditD2DPT"), Some(Kind::Rich));
        assert_eq!(kind("Chrome_RenderWidgetHostHWND"), None);
        assert_eq!(kind("WindowsForms10.EDIT.app.0.1"), None);
    }

    #[test]
    fn only_exactly_what_was_written() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let old = held("plan:\n1. one", Kind::Edit);
        assert_eq!(start_of(&w("mine plan:\r\n1. one"), &old), Some(5));
        assert_eq!(start_of(&w("mine plan:\r\n1. two"), &old), None);
        let old = held("plan:\n1. one", Kind::Rich);
        assert_eq!(start_of(&w("mine plan:\r1. one"), &old), Some(5));
        assert_eq!(
            start_of(&w("one"), &held("plan:\n1. one", Kind::Rich)),
            None
        );
    }

    /// A real box, never shown, on a thread of its own that answers its messages.
    fn a_box(rich: bool, text: String) -> HWND {
        use windows::core::{w, HSTRING};
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let _ = windows::Win32::System::LibraryLoader::LoadLibraryW(w!("msftedit.dll"));
            let class = if rich { w!("RICHEDIT50W") } else { w!("EDIT") };
            let style = WS_POPUP | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32);
            let ex = WINDOW_EX_STYLE(0);
            let h = CreateWindowExW(ex, class, w!(""), style, 0, 0, 200, 100, None, None, None, None)
                .unwrap();
            SendMessageW(h, 0x00C5, WPARAM(1 << 22), LPARAM(0)); // EM_SETLIMITTEXT
            let _ = SetWindowTextW(h, &HSTRING::from(text));
            SendMessageW(h, EM_SETSEL, WPARAM(1 << 22), LPARAM(1 << 22));
            tx.send(h.0 as isize).unwrap();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                DispatchMessageW(&m);
            }
        });
        HWND(rx.recv().unwrap() as _)
    }

    #[test]
    fn a_long_text_is_written_into_too() {
        for (rich, k) in [(false, Kind::Edit), (true, Kind::Rich)] {
            for lines in [10, 8_000] {
                let before = "ten chars\r\n".repeat(lines);
                let h = a_box(rich, format!("{before}.t"));
                unsafe {
                    let done = replace_in(h, k, ".t", Some("Thank you")).is_ok();
                    assert!(done, "{k:?}, {lines} lines");
                    let n = send(h, WM_GETTEXTLENGTH, 0, 0).unwrap();
                    let mut b = vec![0u16; n + 1];
                    send(h, WM_GETTEXT, b.len(), b.as_mut_ptr() as isize).unwrap();
                    let now = String::from_utf16_lossy(&b[..n]);
                    assert_eq!(now.replace("\r\n", "\n"), format!("{before}Thank you").replace("\r\n", "\n"));
                }
            }
        }
    }
}
