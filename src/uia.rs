//! Taking back what Ctrl+Space wrote, to put the next choice in its place, without ever
//! touching the user's own text.
//!
//! Backspaces are only safe when the application holds exactly the characters we count:
//! one line, each character one visible letter (`core::simple`). Anything else (several lines,
//! which chat boxes turn into paragraphs and real lists; emoji; accents built from two
//! code points; tabs) is found and selected through UI Automation instead: the range
//! before the caret must read as what we wrote (`same`), or nothing is touched.

use windows::core::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::*;

/// A list marker at the start of a line ("1.", "12)", "-", "*", bullets), with the space
/// after it: how many characters it takes, or 0.
fn marker_len(line: &[char]) -> usize {
    let digits = line.iter().take_while(|c| c.is_ascii_digit()).count();
    let after = if digits > 0 && matches!(line.get(digits), Some('.') | Some(')')) {
        digits + 1
    } else if matches!(
        line.first(),
        Some('-')
            | Some('*')
            | Some('\u{2022}')
            | Some('\u{25E6}')
            | Some('\u{25AA}')
            | Some('\u{2023}')
    ) {
        1
    } else {
        return 0;
    };
    let spaces = line[after..]
        .iter()
        .take_while(|c| c.is_whitespace() && **c != '\n')
        .count();
    if spaces == 0 {
        0
    } else {
        after + spaces
    }
}

/// The text as it compares: list markers at line starts dropped, every run of spaces and
/// line breaks one space, nothing at either end. With, for each character kept, where it
/// was in the original (in characters).
fn norm_map(text: &str) -> (Vec<char>, Vec<usize>) {
    let raw: Vec<char> = text
        .chars()
        .map(|c| match c {
            '\r' | '\u{2028}' | '\u{2029}' | '\u{000B}' => '\n',
            '\u{00A0}' | '\u{202F}' => ' ',
            c => c,
        })
        .collect();
    let (mut out, mut map) = (Vec::new(), Vec::new());
    let mut i = 0;
    let mut line_start = true;
    while i < raw.len() {
        if line_start {
            let lead = raw[i..]
                .iter()
                .take_while(|c| c.is_whitespace() && **c != '\n')
                .count();
            let m = marker_len(&raw[i + lead..]);
            i += lead + m;
            line_start = false;
            continue;
        }
        let c = raw[i];
        if c.is_whitespace() || c == '\u{FFFC}' {
            if !out.is_empty() && out.last() != Some(&' ') {
                out.push(' ');
                map.push(i);
            }
            if c == '\n' {
                line_start = true;
            }
        } else {
            out.push(c);
            map.push(i);
        }
        i += 1;
    }
    if out.last() == Some(&' ') {
        out.pop();
        map.pop();
    }
    (out, map)
}

pub fn norm(text: &str) -> String {
    norm_map(text).0.into_iter().collect()
}

/// `range` is the text just before the caret, reaching back a little further than what
/// we wrote. Where, in it (in characters), what we wrote starts: the end of the range must
/// read as what we wrote once both are normalised.
fn start_in(range: &str, written: &str) -> Option<usize> {
    let (r, map) = norm_map(range);
    let w: Vec<char> = norm_map(written).0;
    if w.is_empty() || r.len() < w.len() || r[r.len() - w.len()..] != w[..] {
        return None;
    }
    let first = r.len() - w.len();
    // it must start a word: the user's own text ends with a space before it, or nothing
    if first > 0 && r[first - 1] != ' ' {
        return None;
    }
    Some(map[first])
}

/// Select, in the focused field, what we wrote just before the caret. True only when the
/// selection then reads back exactly as the text matched; otherwise the caller writes
/// nothing.
pub fn select_written(written: &str) -> bool {
    unsafe { locate(written, true).unwrap_or(false) }
}

/// Can what we wrote be found just before the caret? Nothing is selected.
pub fn find_written(written: &str) -> bool {
    unsafe { locate(written, false).unwrap_or(false) }
}

/// The caret, as an empty range: TextPattern2's, or else (Chrome has no TextPattern2) the
/// selection when it is exactly one empty range, which is the caret itself.
unsafe fn caret_of(
    field: &IUIAutomationElement,
    tp: &IUIAutomationTextPattern,
) -> Result<Option<IUIAutomationTextRange>> {
    if let Ok(tp2) = field.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) {
        let mut active = windows::Win32::Foundation::BOOL(0);
        if let Ok(c) = tp2.GetCaretRange(&mut active) {
            return Ok(Some(c));
        }
    }
    let sel = tp.GetSelection()?;
    if sel.Length()? != 1 {
        return Ok(None);
    }
    let r = sel.GetElement(0)?;
    let empty = r.CompareEndpoints(
        TextPatternRangeEndpoint_Start,
        &r,
        TextPatternRangeEndpoint_End,
    )? == 0;
    Ok(empty.then_some(r))
}

unsafe fn locate(written: &str, select: bool) -> Result<bool> {
    let ua: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
    let field = ua.GetFocusedElement()?;
    let tp: IUIAutomationTextPattern = field.GetCurrentPatternAs(UIA_TextPatternId)?;
    let Some(caret) = caret_of(&field, &tp)? else {
        return Ok(false); // a selection, not a caret: not straight after our paste
    };
    let n = written.chars().count() as i32;
    // reach back further than we wrote: an application may hold a line break as two
    // characters; the match below finds where ours starts
    let range = caret.Clone()?;
    range.MoveEndpointByUnit(
        TextPatternRangeEndpoint_Start,
        TextUnit_Character,
        -(n + n / 4 + 16),
    )?;
    let before = range.GetText(-1)?.to_string();
    let Some(skip) = start_in(&before, written) else {
        return Ok(false);
    };
    if skip > 0 {
        range.MoveEndpointByUnit(
            TextPatternRangeEndpoint_Start,
            TextUnit_Character,
            skip as i32,
        )?;
    }
    // it must end right at the caret, and read as what we wrote
    if range.CompareEndpoints(
        TextPatternRangeEndpoint_End,
        &caret,
        TextPatternRangeEndpoint_End,
    )? != 0
    {
        return Ok(false);
    }
    let matched = range.GetText(-1)?.to_string();
    if norm(&matched) != norm(written) {
        return Ok(false);
    }
    if !select {
        return Ok(true);
    }
    range.Select()?;
    // read the selection back: the paste goes over it only if it is exactly that text
    // (Chrome moves its selection a moment after Select(): read it again, 0.2 s at most)
    for _ in 0..10 {
        let sel = tp.GetSelection()?;
        let n = sel.Length()?;
        if n == 1 && sel.GetElement(0)?.GetText(-1)? == matched.as_str() {
            return Ok(true);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_breaks_compare_as_text() {
        let written = "Plan:\n1. one\n2. two\n\n- three";
        // a chat box: paragraphs and a real list, markers gone or drawn as bullets
        assert_eq!(norm("Plan:\r\none\r\ntwo\r\n\r\nthree"), norm(written));
        assert_eq!(
            norm("Plan:\n\u{2022} one\n\u{2022} two\nthree"),
            norm(written)
        );
        assert_eq!(norm(written), "Plan: one two three");
        // a number that is not a marker stays
        assert_eq!(norm("2.5 kg"), "2.5 kg");
    }

    #[test]
    fn finds_where_ours_starts() {
        let written = "Plan:\n1. one\n2. two";
        // the user's text, then ours as the box holds it (no markers)
        let range = "my own words Plan:\none\ntwo";
        assert_eq!(start_in(range, written), Some(13));
        // the box holds something else at the end: nothing
        assert_eq!(start_in("my own words Plan:\none\nthree", written), None);
        // ours glued to the end of the user's word: not where ours starts
        assert_eq!(start_in("xxPlan:\none\ntwo", written), None);
        assert_eq!(start_in("Plan: one two", written), Some(0));
    }
}
