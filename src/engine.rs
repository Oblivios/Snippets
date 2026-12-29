//! What to write for what was typed. No Windows here: everything is plain text in, a
//! decision out, so it can be tested and asked from the command line (`--resolve`).

use crate::config::Config;

/// One-to-one lowercase, so character positions stay the same.
pub fn low(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn lowv(s: &str) -> Vec<char> {
    s.chars().map(low).collect()
}

struct Trig {
    chars: Vec<char>,
    snippet: usize,
    /// Also the start of another snippet's trigger: `.cb` when `.cbip` exists.
    ambiguous: bool,
}

pub struct Engine {
    pub cfg: Config,
    trigs: Vec<Trig>,
    texts: Vec<Vec<char>>,
    notes: Vec<Vec<char>>,
    help: Vec<char>,
    prefix: Vec<char>,
}

#[derive(Debug, PartialEq, Clone)]
pub struct Match {
    pub snippet: usize,
    /// How many typed characters the trigger takes.
    pub len: usize,
    pub ambiguous: bool,
}

#[derive(Debug, PartialEq, Clone)]
pub enum Guess {
    None,
    One { snippet: usize, trigger: String },
    Many(Vec<usize>),
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub snippet: usize,
    pub score: i32,
    /// (start, length) in characters of the text, for the highlight.
    pub ranges: Vec<(usize, usize)>,
}

fn ends_with(buf: &[char], tail: &[char]) -> bool {
    buf.len() >= tail.len()
        && buf[buf.len() - tail.len()..]
            .iter()
            .map(|c| low(*c))
            .eq(tail.iter().copied())
}

fn starts_with(hay: &[char], needle: &[char]) -> bool {
    hay.len() >= needle.len() && hay[..needle.len()] == *needle
}

fn find_all(hay: &[char], needle: &[char]) -> Vec<usize> {
    let mut out = Vec::new();
    if needle.is_empty() || hay.len() < needle.len() {
        return out;
    }
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == *needle {
            out.push(i);
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

fn is_subsequence(hay: &[char], needle: &[char]) -> bool {
    let mut it = hay.iter();
    needle.iter().all(|c| it.any(|h| h == c))
}

const ROWS: [&[&str]; 2] = [
    &["azertyuiop", "qsdfghjklm", "wxcvbn"],
    &["qwertyuiop", "asdfghjkl", "zxcvbnm"],
];

/// Two letters that sit next to each other on an AZERTY or a QWERTY keyboard.
fn adjacent(a: char, b: char) -> bool {
    for layout in ROWS {
        let pos = |c: char| {
            layout.iter().enumerate().find_map(|(r, row)| {
                row.chars()
                    .position(|x| x == c)
                    .map(|i| (r as i32, i as i32))
            })
        };
        if let (Some((ra, ca)), Some((rb, cb))) = (pos(a), pos(b)) {
            let touch = match rb - ra {
                0 => (ca - cb).abs() == 1,
                1 => cb == ca || cb == ca - 1,
                -1 => cb == ca || cb == ca + 1,
                _ => false,
            };
            if touch {
                return true;
            }
        }
    }
    false
}

/// What people type after a dot that is not a trigger: every internet domain ending, then
/// file types, hidden files and the usual names in code (`.py`, `.fr`, `.git`, `.add`).
const ENDINGS: &str = include_str!("endings.txt");

fn is_ending(word: &[char]) -> bool {
    let w: String = word.iter().collect();
    let w = w.trim_end_matches(|c: char| !c.is_alphanumeric());
    ENDINGS.split_ascii_whitespace().any(|e| e == w)
}

/// Can the hand have written `w` for the trigger `t` (both without the prefix)? Among short
/// words almost anything is one letter from anything, so there the letters must say how it
/// happened: a key next to the right one, two letters swapped, a letter twice or a second key
/// caught beside it, or one missing from at least four.
fn is_slip(w: &[char], t: &[char]) -> bool {
    if t.len() >= 5 {
        return true;
    }
    let without = |v: &[char], i: usize| [&v[..i], &v[i + 1..]].concat();
    if w.len() == t.len() {
        let off: Vec<usize> = (0..w.len()).filter(|&i| w[i] != t[i]).collect();
        return match off[..] {
            [i] => adjacent(w[i], t[i]),
            [i, j] => j == i + 1 && w[i] == t[j] && w[j] == t[i],
            _ => false,
        };
    }
    if w.len() == t.len() + 1 {
        let caught = |i: usize, j: usize| w.get(j).map_or(false, |&c| c == w[i] || adjacent(c, w[i]));
        return (0..w.len())
            .any(|i| without(w, i) == t && (caught(i, i + 1) || (i > 0 && caught(i, i - 1))));
    }
    w.len() + 1 == t.len() && t.len() >= 4 && (0..t.len()).any(|i| without(t, i) == w)
}

/// Edit distance where swapping two neighbours counts as one mistake. Costs are doubled
/// so that hitting the key next to the right one can cost half (when `near` is true).
fn distance(a: &[char], b: &[char], near: bool) -> u32 {
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0u32; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = 2 * i as u32;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = 2 * j as u32;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = if a[i - 1] == b[j - 1] {
                0
            } else if near && adjacent(a[i - 1], b[j - 1]) {
                1
            } else {
                2
            };
            let mut best = (d[i - 1][j] + 2)
                .min(d[i][j - 1] + 2)
                .min(d[i - 1][j - 1] + sub);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 2);
            }
            d[i][j] = best;
        }
    }
    d[n][m]
}

impl Engine {
    pub fn new(cfg: Config) -> Engine {
        let mut trigs: Vec<Trig> = Vec::new();
        for (i, s) in cfg.snippets.iter().enumerate() {
            for t in &s.triggers {
                trigs.push(Trig {
                    chars: lowv(t),
                    snippet: i,
                    ambiguous: false,
                });
            }
        }
        for i in 0..trigs.len() {
            trigs[i].ambiguous = trigs.iter().any(|u| {
                u.snippet != trigs[i].snippet
                    && u.chars.len() > trigs[i].chars.len()
                    && starts_with(&u.chars, &trigs[i].chars)
            });
        }
        let texts = cfg.snippets.iter().map(|s| lowv(&s.text)).collect();
        let notes = cfg.snippets.iter().map(|s| lowv(&s.note)).collect();
        let help = lowv(&cfg.settings.help_trigger);
        let prefix = lowv(&cfg.settings.prefix);
        Engine {
            cfg,
            trigs,
            texts,
            notes,
            help,
            prefix,
        }
    }

    /// The buffer ends with the word that opens the list (`..help`), wherever it is.
    pub fn help_at_end(&self, buf: &[char]) -> Option<usize> {
        if !self.help.is_empty() && ends_with(buf, &self.help) {
            Some(self.help.len())
        } else {
            None
        }
    }

    /// The longest trigger the buffer ends with, when it starts a word.
    pub fn exact_at_end(&self, buf: &[char]) -> Option<Match> {
        let mut best: Option<Match> = None;
        for t in &self.trigs {
            if !ends_with(buf, &t.chars) {
                continue;
            }
            let start = buf.len() - t.chars.len();
            if start > 0 && buf[start - 1].is_alphanumeric() {
                continue;
            }
            if best.as_ref().map_or(true, |b| t.chars.len() > b.len) {
                best = Some(Match {
                    snippet: t.snippet,
                    len: t.chars.len(),
                    ambiguous: t.ambiguous,
                });
            }
        }
        best
    }

    /// Could these characters still become a trigger if more are typed?
    pub fn starts_a_trigger(&self, typed: &[char]) -> bool {
        let t: Vec<char> = typed.iter().map(|c| low(*c)).collect();
        self.trigs.iter().any(|g| starts_with(&g.chars, &t))
    }

    /// Where the last word of the buffer starts.
    pub fn last_word(buf: &[char]) -> usize {
        buf.iter()
            .rposition(|c| c.is_whitespace())
            .map_or(0, |i| i + 1)
    }

    /// A word that starts with the prefix and is one slip away from a trigger. Never a file
    /// type or a domain ending, and never a word no slip explains: a text nobody asked for is
    /// worse than a trigger to type again.
    pub fn autocorrect(&self, word: &[char]) -> Guess {
        let guess = self.closest(word);
        let n = self.prefix.len();
        let w: Vec<char> = word.iter().skip(n).map(|c| low(*c)).collect();
        let from: Vec<usize> = match &guess {
            Guess::None => return Guess::None,
            Guess::One { snippet, .. } => vec![*snippet],
            Guess::Many(v) => v.clone(),
        };
        let slip = self.trigs.iter().any(|t| {
            from.contains(&t.snippet)
                && starts_with(&t.chars, &self.prefix)
                && is_slip(&w, &t.chars[n..])
        });
        if !slip || (self.prefix == ['.'] && is_ending(&w)) {
            return Guess::None;
        }
        guess
    }

    /// The triggers closest to a word, whatever the reason.
    fn closest(&self, word: &[char]) -> Guess {
        if !self.cfg.settings.autocorrect || self.prefix.is_empty() {
            return Guess::None;
        }
        let w: Vec<char> = word.iter().map(|c| low(*c)).collect();
        if w.len() < self.prefix.len() + 2 || !starts_with(&w, &self.prefix) {
            return Guess::None;
        }
        if self.trigs.iter().any(|t| t.chars == w) {
            return Guess::None;
        }
        let allowed = if w.len() >= self.prefix.len() + 5 {
            4
        } else {
            2
        };
        // (plain distance, distance with near keys at half price, trigger index)
        let mut scored: Vec<(u32, u32, usize)> = Vec::new();
        for (i, t) in self.trigs.iter().enumerate() {
            if !starts_with(&t.chars, &self.prefix) {
                continue;
            }
            let d = distance(&w, &t.chars, false);
            if d <= allowed {
                scored.push((d, distance(&w, &t.chars, true), i));
            }
        }
        if scored.is_empty() {
            return Guess::None;
        }
        scored.sort();
        let best = (scored[0].0, scored[0].1);
        let mut top: Vec<usize> = Vec::new();
        for s in scored.iter().filter(|s| (s.0, s.1) == best) {
            if !top.contains(&self.trigs[s.2].snippet) {
                top.push(self.trigs[s.2].snippet);
            }
        }
        if top.len() == 1 {
            let t = &self.trigs[scored[0].2];
            return Guess::One {
                snippet: t.snippet,
                trigger: t.chars.iter().collect(),
            };
        }
        // Several equally close: every snippet within reach, closest first.
        let mut many: Vec<usize> = Vec::new();
        for s in &scored {
            if !many.contains(&self.trigs[s.2].snippet) {
                many.push(self.trigs[s.2].snippet);
            }
        }
        Guess::Many(many)
    }

    /// What the completion shortcut offers: how many typed characters it replaces and the
    /// snippets to cycle through, in order. Only `buf[typed..]` was typed by hand; what
    /// comes before it Snippets wrote itself (its length on screen is not known for sure),
    /// so it is never replaced, it only tells where a word starts.
    pub fn completion(&self, buf: &[char], typed: usize) -> Option<(usize, Vec<usize>)> {
        let from = buf.len().saturating_sub(160).max(typed);
        let lowbuf: Vec<char> = buf.iter().map(|c| low(*c)).collect();
        let mut starts: Vec<usize> = Vec::new();
        for i in from..buf.len() {
            if !buf[i].is_whitespace() && (i == 0 || buf[i - 1].is_whitespace()) {
                starts.push(i);
            }
        }
        for &i in &starts {
            let s = &lowbuf[i..];
            if s.iter().filter(|c| !c.is_whitespace()).count() < 2 {
                continue;
            }
            let mut longer: Vec<usize> = Vec::new();
            let mut same: Vec<usize> = Vec::new();
            for (n, t) in self.texts.iter().enumerate() {
                if starts_with(t, s) {
                    if t.len() > s.len() {
                        longer.push(n);
                    } else {
                        same.push(n);
                    }
                }
            }
            let mut out = longer;
            out.extend(same);
            let word: Vec<char> = s.iter().copied().filter(|c| !c.is_whitespace()).collect();
            if word.len() == s.len() {
                for t in &self.trigs {
                    if starts_with(&t.chars, &word) && !out.contains(&t.snippet) {
                        out.push(t.snippet);
                    }
                }
            }
            if !out.is_empty() {
                return Some((buf.len() - i, out));
            }
        }
        // Nothing starts with what was typed: fall back on the last word, anywhere.
        let i = *starts.last()?;
        let w = &lowbuf[i..];
        if w.len() < 3 || w.iter().any(|c| c.is_whitespace()) {
            return None;
        }
        let mut out: Vec<usize> = Vec::new();
        for (n, t) in self.texts.iter().enumerate() {
            let word_start = find_all(t, w)
                .into_iter()
                .any(|p| p == 0 || !t[p - 1].is_alphanumeric());
            if word_start {
                out.push(n);
            }
        }
        for t in &self.trigs {
            if !find_all(&t.chars, w).is_empty() && !out.contains(&t.snippet) {
                out.push(t.snippet);
            }
        }
        if out.is_empty() {
            None
        } else {
            Some((buf.len() - i, out))
        }
    }

    /// The list for the popup: every word of the query has to be found somewhere.
    pub fn search(&self, query: &str) -> Vec<Hit> {
        let q = lowv(query);
        let tokens: Vec<&[char]> = q
            .split(|c| c.is_whitespace())
            .filter(|t| !t.is_empty())
            .collect();
        let mut hits: Vec<Hit> = Vec::new();
        'snippets: for (n, text) in self.texts.iter().enumerate() {
            let mut score = 0;
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            for tok in &tokens {
                let mut best = 0;
                for t in self.trigs.iter().filter(|t| t.snippet == n) {
                    let bare: &[char] = if starts_with(&t.chars, &self.prefix) {
                        &t.chars[self.prefix.len()..]
                    } else {
                        &t.chars
                    };
                    let s = if t.chars == *tok || bare == *tok {
                        100
                    } else if starts_with(&t.chars, tok) || starts_with(bare, tok) {
                        80
                    } else if !find_all(&t.chars, tok).is_empty() {
                        60
                    } else if tok.len() >= 2 && is_subsequence(&t.chars, tok) {
                        15
                    } else {
                        0
                    };
                    best = best.max(s);
                }
                let found = find_all(text, tok);
                if !found.is_empty() {
                    let at_word = found
                        .iter()
                        .any(|&p| p == 0 || !text[p - 1].is_alphanumeric());
                    best = best.max(if at_word { 50 } else { 40 });
                    ranges.extend(found.iter().map(|&p| (p, tok.len())));
                }
                if best == 0 && !find_all(&self.notes[n], tok).is_empty() {
                    best = 20;
                }
                if best == 0 {
                    continue 'snippets;
                }
                score += best;
            }
            ranges.sort();
            hits.push(Hit {
                snippet: n,
                score,
                ranges,
            });
        }
        hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.snippet.cmp(&b.snippet)));
        hits
    }

    /// `--resolve`: what Snippets would do with this text, as JSON, for the page's "Try it".
    pub fn resolve(&self, typed: &str) -> serde_json::Value {
        let buf: Vec<char> = typed.chars().collect();
        let id = |i: usize| self.cfg.snippets[i].id.clone();
        let trigger_of = |m: &Match| -> String { buf[buf.len() - m.len..].iter().collect() };
        let expand = if let Some(m) = self.exact_at_end(&buf) {
            serde_json::json!({"how": "exact", "id": id(m.snippet), "trigger": trigger_of(&m), "candidates": [id(m.snippet)]})
        } else {
            match self.autocorrect(&buf[Engine::last_word(&buf)..]) {
                Guess::One { snippet, trigger } => {
                    serde_json::json!({"how": "autocorrect", "id": id(snippet), "trigger": trigger, "candidates": [id(snippet)]})
                }
                Guess::Many(v) => {
                    serde_json::json!({"how": "ambiguous", "id": null, "trigger": null,
                    "candidates": v.into_iter().map(id).collect::<Vec<_>>()})
                }
                Guess::None => {
                    serde_json::json!({"how": null, "id": null, "trigger": null, "candidates": []})
                }
            }
        };
        let complete: Vec<String> = self
            .completion(&buf, 0)
            .map(|(_, v)| v.into_iter().map(id).collect())
            .unwrap_or_default();
        serde_json::json!({"typed": typed, "expand": expand, "complete": complete})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    fn engine() -> Engine {
        Engine::new(
            parse(
                r#"{"version":1,"snippets":[
            {"id":"cbip","triggers":[".cbip","cbip"],"text":"confirm your main booking for two people near a door, in person (and then send me the invoice)"},
            {"id":"cb","triggers":[".cb"],"text":"confirm your main booking for two people near a door"},
            {"id":"lmtg","triggers":[".lmtg"],"text":"see you at noon !"},
            {"id":"wk","triggers":[".wk"],"text":"where is it ?"},
            {"id":"ordn","triggers":[".ordn"],"text":"is this consultation done ? where is it held now ?"}]}"#,
            )
            .unwrap(),
        )
    }

    fn c(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn exact() {
        let e = engine();
        let m = e.exact_at_end(&c("hello .cb")).unwrap();
        assert_eq!((m.snippet, m.len, m.ambiguous), (1, 3, true));
        let m = e.exact_at_end(&c(".cbip")).unwrap();
        assert_eq!((m.snippet, m.len, m.ambiguous), (0, 5, false));
        assert_eq!(e.exact_at_end(&c("so cbip")).unwrap().len, 4);
        assert_eq!(e.exact_at_end(&c(".WK")).unwrap().snippet, 3);
        // inside a word or a file name: nothing
        assert!(e.exact_at_end(&c("main.cb")).is_none());
        assert!(e.exact_at_end(&c("xcbip")).is_none());
        assert!(e.exact_at_end(&c(".c")).is_none());
    }

    #[test]
    fn help() {
        let e = engine();
        assert_eq!(e.help_at_end(&c("anything..help")), Some(6));
        assert_eq!(e.help_at_end(&c(".help")), None);
    }

    #[test]
    fn misclicks() {
        let e = engine();
        // one wrong key
        assert_eq!(
            e.autocorrect(&c(".lmtf")),
            Guess::One {
                snippet: 2,
                trigger: ".lmtg".into()
            }
        );
        assert_eq!(
            e.autocorrect(&c(".ordm")),
            Guess::One {
                snippet: 4,
                trigger: ".ordn".into()
            }
        );
        // two letters swapped
        assert_eq!(
            e.autocorrect(&c(".lmgt")),
            Guess::One {
                snippet: 2,
                trigger: ".lmtg".into()
            }
        );
        // a missing letter
        assert_eq!(
            e.autocorrect(&c(".ord")),
            Guess::One {
                snippet: 4,
                trigger: ".ordn".into()
            }
        );
        // a letter twice, and a second key caught beside the right one
        for typed in [".lmtgg", ".lmtgh", ".wkk", ".wkl"] {
            assert!(matches!(e.autocorrect(&c(typed)), Guess::One { .. }), "{typed}");
        }
        // q is next to w on a QWERTY, far on an AZERTY: still the only close one
        assert_eq!(
            e.autocorrect(&c(".qk")),
            Guess::One {
                snippet: 3,
                trigger: ".wk".into()
            }
        );
        // .cbi is one key from both .cb and .cbip
        assert_eq!(e.autocorrect(&c(".cbi")), Guess::Many(vec![0, 1]));
        // an exact trigger, a word without the dot, something far: nothing
        assert_eq!(e.autocorrect(&c(".cb")), Guess::None);
        assert_eq!(e.autocorrect(&c("lmtf")), Guess::None);
        assert_eq!(e.autocorrect(&c(".json")), Guess::None);
        assert_eq!(e.autocorrect(&c(".a")), Guess::None);
    }

    /// The three snippets everyone starts with.
    fn starter() -> Engine {
        Engine::new(
            parse(
                r#"{"version":1,"snippets":[
            {"id":"ty","triggers":[".ty"],"text":"Thank you"},
            {"id":"sig","triggers":[".sig"],"text":"Best regards"},
            {"id":"addr","triggers":[".addr"],"text":"1 Example Street"}]}"#,
            )
            .unwrap(),
        )
    }

    #[test]
    fn file_types_and_domains_are_not_misclicks() {
        for e in [starter(), engine()] {
            for w in ENDINGS.split_ascii_whitespace() {
                for end in ["", ",", ")", ":", "..."] {
                    let typed = format!(".{w}{end}");
                    assert_eq!(e.autocorrect(&c(&typed)), Guess::None, "{typed}");
                }
            }
        }
        for w in [".py", ".ts", ".PY", ".sit", ".svg", ".fig", ".tf", ".add", ".fr", ".git", ".env"] {
            assert_eq!(starter().autocorrect(&c(w)), Guess::None, "{w}");
        }
        // a trigger that is also a file type still works: only the guess is off
        let own = r#"{"version":1,"snippets":[{"triggers":[".md"],"text":"x"}]}"#;
        assert!(Engine::new(parse(own).unwrap()).exact_at_end(&c(".md")).is_some());
        // with another prefix these words mean nothing special
        let semi = r#"{"version":1,"settings":{"prefix":";"},"snippets":[{"triggers":[";ty"],"text":"x"}]}"#;
        assert!(matches!(
            Engine::new(parse(semi).unwrap()).autocorrect(&c(";gy")),
            Guess::One { .. }
        ));
    }

    #[test]
    fn a_short_word_no_slip_explains_is_left_alone() {
        let e = starter();
        // one letter off, but far from it on the keyboard
        for w in [".ny", ".ta", ".ey", ".sog", ".sigx", ".tya", ".si"] {
            assert_eq!(e.autocorrect(&c(w)), Guess::None, "{w}");
        }
        for (w, id) in [(".ry", 0), (".tyy", 0), (".sih", 1), (".isg", 1), (".sigg", 1), (".adrr", 2), (".adddr", 2)] {
            match e.autocorrect(&c(w)) {
                Guess::One { snippet, .. } => assert_eq!(snippet, id, "{w}"),
                g => panic!("{w}: {g:?}"),
            }
        }
    }

    #[test]
    fn completes_and_cycles() {
        let e = engine();
        assert_eq!(e.completion(&c("confirm your"), 0), Some((12, vec![0, 1])));
        assert_eq!(
            e.completion(&c("ok so Confirm your"), 0),
            Some((12, vec![0, 1]))
        );
        assert_eq!(e.completion(&c("see"), 0), Some((3, vec![2])));
        assert_eq!(e.completion(&c("whe"), 0), Some((3, vec![3])));
        // the start of a trigger works too
        assert_eq!(e.completion(&c(".c"), 0), Some((2, vec![0, 1])));
        // the short text is the start of the long one: the longer comes first
        assert_eq!(
            e.completion(&c("confirm your main booking for two people near a door"), 0),
            Some((52, vec![0, 1]))
        );
        // a word from the middle of a text
        assert_eq!(e.completion(&c("consultation"), 0), Some((12, vec![4])));
        assert_eq!(e.completion(&c("zzz"), 0), None);
        assert_eq!(e.completion(&c(""), 0), None);
    }

    #[test]
    fn completes_only_what_was_typed() {
        let e = engine();
        // "confirm " came in with a paste, "your" was typed: only "your" may be replaced
        assert_eq!(e.completion(&c("confirm your"), 8), Some((4, vec![0, 1])));
        assert_eq!(e.completion(&c("confirm ok see"), 11), Some((3, vec![2])));
        // a pasted text that ends mid-word: what follows is not the start of a word
        assert_eq!(e.completion(&c("oversee"), 4), None);
        // nothing typed since the paste
        assert_eq!(e.completion(&c("see"), 3), None);
    }

    #[test]
    fn searches() {
        let e = engine();
        assert_eq!(e.search("").len(), 5);
        let h = e.search("cb");
        assert_eq!(h.iter().map(|h| h.snippet).collect::<Vec<_>>(), vec![1, 0]);
        let h = e.search("person");
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].ranges, vec![(57, 6)]);
        assert_eq!(e.search("it where").len(), 2);
        assert!(e.search("zzz").is_empty());
    }

    #[test]
    fn resolve_json() {
        let e = engine();
        let v = e.resolve(".lmtf");
        assert_eq!(v["expand"]["how"], "autocorrect");
        assert_eq!(v["expand"]["id"], "lmtg");
        let v = e.resolve("confirm your");
        assert_eq!(v["expand"]["how"], serde_json::Value::Null);
        assert_eq!(v["complete"][0], "cbip");
    }
}
