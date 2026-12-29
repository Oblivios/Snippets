//! The list, drawn on Linux with tiny-skia and the system's fonts (fontdue): the same
//! panel as on Windows (`draw.rs`): the snippets on the left, the whole text of the one
//! you are on at the right. The same code paints the live list and the `--shot` picture
//! the settings page shows.

use crate::engine::{Engine, Hit};
use crate::files::Uses;
use std::cell::RefCell;
use std::collections::HashMap;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, Point,
    SpreadMode, Stroke, Transform,
};

/// Room around the panel for its shadow, in logical pixels.
pub const MARGIN: f32 = 44.0;
pub const PANEL_W: f32 = 840.0;
pub const PANEL_H: f32 = 432.0;
pub const MAX_ROWS: usize = 9;
pub const SPLIT_MIN: f32 = 170.0;
pub const SPLIT_MAX: f32 = 540.0;
pub const SPLIT_DEFAULT: f32 = 286.0;
const COMPACT_ROW: f32 = 46.0;
const BODY_TOP: f32 = 54.0;
const BODY_BOTTOM: f32 = 24.0;
const BODY_SIZES: [f32; 3] = [14.0, 13.0, 12.0];
const FADE: f32 = 54.0;

const TEXT: u32 = 0xECEEF2;
const DIM: u32 = 0x8C93A0;
const FAINT: u32 = 0x636A77;
const ACCENT: u32 = 0x8DBBFF;

fn compact_rows_h(rows: usize) -> f32 {
    20.0 + rows.clamp(1, MAX_ROWS) as f32 * COMPACT_ROW
}

pub fn compact_rows(panel_h: f32) -> usize {
    (((panel_h - 20.0) / COMPACT_ROW).floor() as usize).clamp(1, MAX_ROWS)
}

fn body_w(split: f32) -> f32 {
    PANEL_W - split.clamp(SPLIT_MIN, SPLIT_MAX) - 68.0
}

fn col(hex: u32, a: f32) -> Color {
    Color::from_rgba(
        ((hex >> 16) & 255) as f32 / 255.0,
        ((hex >> 8) & 255) as f32 / 255.0,
        (hex & 255) as f32 / 255.0,
        a.clamp(0.0, 1.0),
    )
    .unwrap_or(Color::BLACK)
}

/// Everything a frame needs to know.
pub struct View<'a> {
    pub query: &'a str,
    pub caret_on: bool,
    pub hits: &'a [Hit],
    pub sel: usize,
    pub top: usize,
    pub engine: &'a Engine,
    pub uses: &'a Uses,
    pub note: Option<&'a str>,
    pub split: f32,
    pub compact: bool,
    pub mark: &'a str,
    pub panel_h: f32,
}

/// Where things ended up, in logical pixels inside the picture, for the mouse.
#[derive(Default, Clone, Debug)]
pub struct Layout {
    pub panel: [f32; 4],
    pub rows: Vec<(usize, [f32; 4])>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Face {
    Ui,
    Mono,
}

struct Glyph {
    m: fontdue::Metrics,
    cov: Vec<u8>,
}

/// Drawn glyphs, by face, boldness, character and size.
type GlyphCache = HashMap<(Face, bool, char, u32), Option<std::rc::Rc<Glyph>>>;

/// The system's fonts: a sans-serif and a monospace one, each with its bold if found.
pub struct Fonts {
    faces: Vec<(Face, bool, fontdue::Font)>,
    cache: RefCell<GlyphCache>,
}

fn fc_match(pattern: &str) -> Option<Vec<u8>> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        return None;
    }
    std::fs::read(path).ok()
}

fn font_file(patterns: &[&str], fallbacks: &[&str]) -> Option<fontdue::Font> {
    let bytes = patterns
        .iter()
        .find_map(|p| fc_match(p))
        .or_else(|| fallbacks.iter().find_map(|f| std::fs::read(f).ok()))?;
    fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()
}

impl Fonts {
    pub fn load() -> Option<Fonts> {
        let mut faces = Vec::new();
        let sans = [
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
        ];
        let mono = [
            "/usr/share/fonts/truetype/hack/Hack-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
        ];
        faces.push((Face::Ui, false, font_file(&["sans-serif:style=Regular", "sans-serif"], &sans)?));
        if let Some(f) = font_file(&["sans-serif:weight=600", "sans-serif:bold"], &[]) {
            faces.push((Face::Ui, true, f));
        }
        if let Some(f) = font_file(&["monospace:style=Regular", "monospace"], &mono) {
            faces.push((Face::Mono, false, f));
        }
        if let Some(f) = font_file(&["monospace:bold"], &[]) {
            faces.push((Face::Mono, true, f));
        }
        Some(Fonts { faces, cache: RefCell::new(HashMap::new()) })
    }

    fn font(&self, face: Face, bold: bool) -> &fontdue::Font {
        self.faces
            .iter()
            .find(|(f, b, _)| *f == face && *b == bold)
            .or_else(|| self.faces.iter().find(|(f, _, _)| *f == face))
            .or_else(|| self.faces.first())
            .map(|(_, _, f)| f)
            .expect("a font")
    }

    fn glyph(&self, face: Face, bold: bool, c: char, px: f32) -> Option<std::rc::Rc<Glyph>> {
        let key = (face, bold, c, px.to_bits());
        if let Some(g) = self.cache.borrow().get(&key) {
            return g.clone();
        }
        let mut font = self.font(face, bold);
        if font.lookup_glyph_index(c) == 0 {
            // a character this font lacks: the first other font that has it
            if let Some((_, _, f)) = self.faces.iter().find(|(_, _, f)| f.lookup_glyph_index(c) != 0) {
                font = f;
            }
        }
        let g = (font.lookup_glyph_index(c) != 0 || c == ' ').then(|| {
            let (m, cov) = font.rasterize(c, px);
            std::rc::Rc::new(Glyph { m, cov })
        });
        let mut cache = self.cache.borrow_mut();
        if cache.len() > 4000 {
            cache.clear();
        }
        cache.insert(key, g.clone());
        g
    }

    fn advance(&self, face: Face, bold: bool, c: char, px: f32) -> f32 {
        self.glyph(face, bold, c, px).map_or(0.0, |g| g.m.advance_width)
    }

    fn line_metrics(&self, face: Face, bold: bool, px: f32) -> (f32, f32) {
        let m = self.font(face, bold).horizontal_line_metrics(px);
        m.map_or((px * 0.95, px * 0.25), |m| (m.ascent, -m.descent))
    }
}

struct Text<'a> {
    face: Face,
    size: f32,
    bold: bool,
    color: Color,
    max_w: f32,
    wrap_h: Option<f32>,
    line_h: Option<f32>,
    right: bool,
    marks: &'a [(usize, usize)],
    mark_color: Color,
}

impl<'a> Text<'a> {
    fn new(face: Face, size: f32, color: Color, max_w: f32) -> Text<'a> {
        Text {
            face,
            size,
            bold: false,
            color,
            max_w,
            wrap_h: None,
            line_h: None,
            right: false,
            marks: &[],
            mark_color: color,
        }
    }
}

/// One laid-out line: the characters (with their place in the text) and its width.
struct Line {
    chars: Vec<(usize, char)>,
    w: f32,
}

pub struct Painter<'a> {
    pm: &'a mut Pixmap,
    s: f32,
    fonts: &'a Fonts,
}

fn rrect_path(x: f32, y: f32, w: f32, h: f32, r: [f32; 4]) -> Option<tiny_skia::Path> {
    // r: top left, top right, bottom right, bottom left
    let k = 0.552_284_8;
    let max = (w.min(h) / 2.0).max(0.0);
    let [tl, tr, br, bl] = r.map(|v| v.clamp(0.0, max));
    let mut p = PathBuilder::new();
    p.move_to(x + tl, y);
    p.line_to(x + w - tr, y);
    p.cubic_to(x + w - tr + tr * k, y, x + w, y + tr - tr * k, x + w, y + tr);
    p.line_to(x + w, y + h - br);
    p.cubic_to(x + w, y + h - br + br * k, x + w - br + br * k, y + h, x + w - br, y + h);
    p.line_to(x + bl, y + h);
    p.cubic_to(x + bl - bl * k, y + h, x, y + h - bl + bl * k, x, y + h - bl);
    p.line_to(x, y + tl);
    p.cubic_to(x, y + tl - tl * k, x + tl - tl * k, y, x + tl, y);
    p.close();
    p.finish()
}

impl<'a> Painter<'a> {
    fn paint(c: Color) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color(c);
        p.anti_alias = true;
        p
    }

    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color) {
        self.rrect4(x, y, w, h, [r; 4], c);
    }

    fn rrect4(&mut self, x: f32, y: f32, w: f32, h: f32, r: [f32; 4], c: Color) {
        let s = self.s;
        if let Some(path) = rrect_path(x * s, y * s, w * s, h * s, r.map(|v| v * s)) {
            self.pm.fill_path(&path, &Self::paint(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color, width: f32) {
        let s = self.s;
        if let Some(path) = rrect_path(x * s, y * s, w * s, h * s, [r * s; 4]) {
            let st = Stroke { width: width * s, ..Stroke::default() };
            self.pm.stroke_path(&path, &Self::paint(c), &st, Transform::identity(), None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn grad(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, top: Color, bottom: Color) {
        let s = self.s;
        let Some(shader) = LinearGradient::new(
            Point::from_xy(x * s, y * s),
            Point::from_xy(x * s, (y + h) * s),
            vec![GradientStop::new(0.0, top), GradientStop::new(1.0, bottom)],
            SpreadMode::Pad,
            Transform::identity(),
        ) else {
            return;
        };
        let paint = Paint { shader, anti_alias: true, ..Paint::default() };
        if let Some(path) = rrect_path(x * s, y * s, w * s, h * s, [r * s; 4]) {
            self.pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, c: Color, width: f32) {
        let s = self.s;
        let mut p = PathBuilder::new();
        p.move_to(x0 * s, y0 * s);
        p.line_to(x1 * s, y1 * s);
        if let Some(path) = p.finish() {
            let st = Stroke { width: width * s, ..Stroke::default() };
            self.pm.stroke_path(&path, &Self::paint(c), &st, Transform::identity(), None);
        }
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, c: Color, width: f32) {
        let s = self.s;
        if let Some(path) = PathBuilder::from_circle(cx * s, cy * s, r * s) {
            let st = Stroke { width: width * s, ..Stroke::default() };
            self.pm.stroke_path(&path, &Self::paint(c), &st, Transform::identity(), None);
        }
    }

    /// A soft shadow under a panel (layers spread like a bell, as on Windows).
    fn shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, strength: f32) {
        const N: usize = 24;
        const REACH: f32 = 30.0;
        let total: f32 = (0..N)
            .map(|i| 1.0 - (2.0 * i as f32 / (N - 1) as f32 - 1.0).abs() + 0.05)
            .sum();
        for i in 0..N {
            let t = i as f32 / (N - 1) as f32;
            let spread = REACH * (1.0 - 2.0 * t);
            let a = strength * (1.0 - (2.0 * t - 1.0).abs() + 0.05) / total;
            self.rrect(
                x - spread,
                y - spread + 14.0,
                w + 2.0 * spread,
                h + 2.0 * spread,
                (r + spread).max(2.0),
                col(0x000000, a),
            );
        }
    }

    fn lay(&self, s: &str, t: &Text) -> Vec<Line> {
        let px = t.size * self.s;
        let max = t.max_w * self.s;
        let adv = |c: char| self.fonts.advance(t.face, t.bold, c, px);
        let chars: Vec<(usize, char)> = s.chars().enumerate().collect();
        if t.wrap_h.is_none() {
            // one line, cut with an ellipsis
            let flat: Vec<(usize, char)> = chars
                .into_iter()
                .map(|(i, c)| (i, if c == '\n' || c == '\t' { ' ' } else { c }))
                .filter(|(_, c)| *c != '\r')
                .collect();
            let w: f32 = flat.iter().map(|(_, c)| adv(*c)).sum();
            if w <= max {
                return vec![Line { chars: flat, w }];
            }
            let ell = adv('\u{2026}');
            let mut out = Vec::new();
            let mut used = 0.0;
            for (i, c) in flat {
                let a = adv(c);
                if used + a + ell > max {
                    break;
                }
                used += a;
                out.push((i, c));
            }
            out.push((usize::MAX, '\u{2026}'));
            return vec![Line { chars: out, w: used + ell }];
        }
        let mut lines = Vec::new();
        let mut para: Vec<(usize, char)> = Vec::new();
        let flush = |para: &mut Vec<(usize, char)>, lines: &mut Vec<Line>| {
            // greedy wrap at spaces; a word longer than the line breaks anywhere
            let mut line: Vec<(usize, char)> = Vec::new();
            let mut w = 0.0;
            let mut i = 0;
            while i < para.len() {
                let mut j = i;
                while j < para.len() && para[j].1 != ' ' {
                    j += 1;
                }
                let word = &para[i..j];
                let ww: f32 = word.iter().map(|(_, c)| adv(*c)).sum();
                if w + ww > max && !line.is_empty() {
                    lines.push(Line { chars: std::mem::take(&mut line), w });
                    w = 0.0;
                }
                if ww > max {
                    for &(k, c) in word {
                        let a = adv(c);
                        if w + a > max && !line.is_empty() {
                            lines.push(Line { chars: std::mem::take(&mut line), w });
                            w = 0.0;
                        }
                        line.push((k, c));
                        w += a;
                    }
                } else {
                    line.extend_from_slice(word);
                    w += ww;
                }
                // the spaces after the word stay on its line
                while j < para.len() && para[j].1 == ' ' {
                    line.push(para[j]);
                    w += adv(' ');
                    j += 1;
                }
                i = j;
            }
            lines.push(Line { chars: line, w });
            para.clear();
        };
        for (i, c) in chars {
            match c {
                '\r' => {}
                '\n' => flush(&mut para, &mut lines),
                '\t' => para.push((i, ' ')),
                c => para.push((i, c)),
            }
        }
        flush(&mut para, &mut lines);
        lines
    }

    fn marked(t: &Text, i: usize) -> bool {
        t.marks.iter().any(|&(start, len)| i >= start && i < start + len)
    }

    fn blit(&mut self, g: &Glyph, x: i32, y: i32, c: Color) {
        let (w, h) = (self.pm.width() as i32, self.pm.height() as i32);
        let c = c.premultiply().to_color_u8();
        let data = self.pm.data_mut();
        for gy in 0..g.m.height as i32 {
            let py = y + gy;
            if py < 0 || py >= h {
                continue;
            }
            for gx in 0..g.m.width as i32 {
                let px = x + gx;
                if px < 0 || px >= w {
                    continue;
                }
                let cov = g.cov[(gy * g.m.width as i32 + gx) as usize] as u32;
                if cov == 0 {
                    continue;
                }
                let o = ((py * w + px) * 4) as usize;
                let sa = c.alpha() as u32 * cov / 255;
                let src = [
                    c.red() as u32 * cov / 255,
                    c.green() as u32 * cov / 255,
                    c.blue() as u32 * cov / 255,
                    sa,
                ];
                for k in 0..4 {
                    let d = data[o + k] as u32;
                    data[o + k] = (src[k] + d * (255 - sa) / 255).min(255) as u8;
                }
            }
        }
    }

    /// Draws text; `row_h` > 0 centres it vertically in that height. Returns its size, in
    /// logical pixels (the height of all of it, drawn or not).
    fn text(&mut self, s: &str, x: f32, y: f32, row_h: f32, t: &Text) -> (f32, f32) {
        if s.is_empty() || t.max_w <= 0.0 {
            return (0.0, 0.0);
        }
        let k = self.s;
        let px = t.size * k;
        let lines = self.lay(s, t);
        let (asc, desc) = self.fonts.line_metrics(t.face, t.bold, px);
        let lh = t.line_h.map_or(asc + desc, |l| l * k);
        let total_h = lh * lines.len() as f32;
        let widest = lines.iter().map(|l| l.w).fold(0.0, f32::max);
        let top = if row_h > 0.0 { y * k + (row_h * k - lh) / 2.0 } else { y * k };
        let limit = t.wrap_h.map_or(f32::MAX, |h| y * k + h * k);
        for (n, line) in lines.iter().enumerate() {
            let ly = top + n as f32 * lh;
            if ly + lh > limit + 0.5 {
                break;
            }
            let base = (ly + (lh - (asc + desc)) / 2.0 + asc).round();
            let mut pen = if t.right { (x + t.max_w) * k - line.w } else { x * k };
            for &(i, c) in &line.chars {
                let on = i != usize::MAX && Self::marked(t, i);
                let bold = t.bold || on && !t.marks.is_empty();
                let Some(g) = self.fonts.glyph(t.face, bold, c, px) else { continue };
                let color = if on { t.mark_color } else { t.color };
                let gx = (pen + g.m.xmin as f32).round() as i32;
                let gy = (base - g.m.ymin as f32 - g.m.height as f32) as i32;
                self.blit(&g, gx, gy, color);
                pen += g.m.advance_width;
            }
        }
        (widest / k, total_h / k)
    }

    fn measure(&self, s: &str, t: &Text) -> (f32, f32) {
        let k = self.s;
        let px = t.size * k;
        let w: f32 = s.chars().map(|c| self.fonts.advance(t.face, t.bold, c, px)).sum();
        let (asc, desc) = self.fonts.line_metrics(t.face, t.bold, px);
        (w / k, (asc + desc) / k)
    }

    fn keycap(&mut self, label: &str, x: f32, y: f32, fill: Color, ink: Color) -> f32 {
        let w = 12.0 + label.chars().count() as f32 * 6.4;
        self.rrect(x, y, w, 19.0, 5.0, fill);
        let mut t = Text::new(Face::Ui, 11.0, ink, w);
        t.bold = true;
        let (tw, _) = self.measure(label, &t);
        self.text(label, x + (w - tw) / 2.0, y, 19.0, &t);
        x + w
    }

    /// How tall `text` is, wrapped at `w`, at this size.
    fn wrapped_h(&self, text: &str, size: f32, w: f32) -> f32 {
        let mut t = Text::new(Face::Ui, size, col(TEXT, 1.0), w);
        t.wrap_h = Some(f32::MAX);
        let lines = self.lay(text, &t);
        lines.len() as f32 * size * 1.5
    }
}

/// The picture's size for a view, in pixels.
pub fn size(view: &View, scale: f32) -> (u32, u32) {
    let h = if view.compact { view.panel_h } else { PANEL_H };
    // whole logical pixels first: a Wayland buffer must be a multiple of its scale
    (
        ((PANEL_W + 2.0 * MARGIN).ceil() * scale).ceil() as u32,
        ((h + 2.0 * MARGIN).ceil() * scale).ceil() as u32,
    )
}

/// The completion list's panel height: room for the rows and for the tallest of the texts
/// at the first size, wrapped, at most `cap`.
pub fn compact_height(fonts: &Fonts, engine: &Engine, hits: &[Hit], split: f32, cap: f32) -> f32 {
    let mut pm = Pixmap::new(1, 1).expect("pixmap");
    let p = Painter { pm: &mut pm, s: 1.0, fonts };
    let mut h = compact_rows_h(hits.len());
    for hit in hits.iter().take(40) {
        let text = &engine.cfg.snippets[hit.snippet].text;
        let th = p.wrapped_h(text, BODY_SIZES[0], body_w(split));
        h = h.max(BODY_TOP + th + BODY_BOTTOM);
    }
    h.max(150.0).min(cap)
}

/// Paint one frame. `backdrop` fills the whole picture first (for `--shot`); the live list
/// leaves it clear so the desktop shows through around the panel.
pub fn paint(fonts: &Fonts, scale: f32, view: &View, backdrop: bool) -> Option<(Pixmap, Layout)> {
    let (w, h) = size(view, scale);
    let mut pm = Pixmap::new(w, h)?;
    let mut p = Painter { pm: &mut pm, s: scale, fonts };
    if backdrop {
        let (lw, lh) = (w as f32 / scale, h as f32 / scale);
        p.grad(0.0, 0.0, lw, lh, 0.0, col(0x343B4A, 1.0), col(0x1B1F29, 1.0));
    }
    let layout = if view.compact { compact(&mut p, view) } else { list(&mut p, view) };
    Some((pm, layout))
}

fn panel(p: &mut Painter, x: f32, y: f32, w: f32, h: f32, left: f32) {
    p.shadow(x, y, w, h, 16.0, 0.5);
    p.grad(x, y, w, h, 16.0, col(0x1F2228, 1.0), col(0x17191E, 1.0));
    // the list side sits a little deeper
    p.rrect4(x, y, left, h, [16.0, 0.0, 0.0, 16.0], col(0x000000, 0.2));
    p.stroke(x + 0.5, y + 0.5, w - 1.0, h - 1.0, 15.5, col(0xFFFFFF, 0.085), 1.0);
}

fn list(p: &mut Painter, v: &View) -> Layout {
    let top = v.top.min(v.hits.len().saturating_sub(1));
    let range = top..(top + MAX_ROWS).min(v.hits.len());
    let (x, y, w, h) = (MARGIN, MARGIN, PANEL_W, PANEL_H);
    let left = v.split.clamp(SPLIT_MIN, SPLIT_MAX);
    let (text, dim, faint, accent) = (col(TEXT, 1.0), col(DIM, 1.0), col(FAINT, 1.0), col(ACCENT, 1.0));
    panel(p, x, y, w, h, left);
    p.line(x + left, y + 1.0, x + left, y + h - 1.0, col(0xFFFFFF, 0.06), 1.0);

    // search field, with its magnifying glass
    p.ring(x + 27.0, y + 29.5, 5.4, dim, 1.5);
    p.line(x + 31.0, y + 33.5, x + 35.0, y + 37.5, dim, 1.5);
    let field_x = x + 46.0;
    let field_w = left - 46.0 - 16.0;
    let mut q = Text::new(Face::Ui, 14.5, text, field_w);
    let caret_x = if v.query.is_empty() {
        q.color = faint;
        p.text("Search", field_x, y + 8.0, 44.0, &q);
        field_x - 2.0
    } else {
        let (tw, _) = p.text(v.query, field_x, y + 8.0, 44.0, &q);
        field_x + tw.min(field_w) + 1.0
    };
    if v.caret_on {
        p.rrect(caret_x, y + 21.0, 1.5, 18.0, 0.75, accent);
    }
    p.line(x + 20.0, y + 54.0, x + left - 20.0, y + 54.0, col(0xFFFFFF, 0.08), 1.0);

    let mut out = Layout { panel: [x, y, w, h], rows: Vec::new() };
    let mut ry = y + 64.0;
    if range.is_empty() {
        let e = Text::new(Face::Ui, 13.0, dim, left - 44.0);
        p.text("Nothing matches", x + 22.0, ry, 38.0, &e);
    }
    for i in range.clone() {
        let hit = &v.hits[i];
        let sn = &v.engine.cfg.snippets[hit.snippet];
        let on = i == v.sel;
        if on {
            p.rrect(x + 10.0, ry, left - 20.0, 38.0, 9.0, col(0xFFFFFF, 0.075));
        }
        let used = v.uses.get(&sn.id).map(|u| u.0).unwrap_or(0);
        let count_w = if used > 0 { 40.0 } else { 0.0 };
        let mut trig = Text::new(Face::Mono, 13.5, if on { accent } else { col(TEXT, 0.8) }, left - 44.0 - count_w);
        trig.bold = on;
        p.text(&sn.triggers[0], x + 22.0, ry, 38.0, &trig);
        if used > 0 {
            let mut u = Text::new(Face::Ui, 11.0, faint, 36.0);
            u.right = true;
            p.text(&format!("{used}"), x + left - 58.0, ry, 38.0, &u);
        }
        out.rows.push((i, [x + 10.0, ry, left - 20.0, 38.0]));
        ry += 38.0;
    }
    if v.hits.len() > range.len() && !range.is_empty() {
        let shown = range.len();
        let track = shown as f32 * 38.0 - 10.0;
        let part = (shown as f32 / v.hits.len() as f32).max(0.12);
        let pos = top as f32 / (v.hits.len() - shown).max(1) as f32;
        p.rrect(x + left - 7.0, y + 69.0 + (track - track * part) * pos, 2.5, track * part, 1.25, col(0xFFFFFF, 0.16));
    }

    // the selected snippet, in full
    let rx = x + left + 34.0;
    let cb = w - left - 68.0;
    if let Some(hit) = v.hits.get(v.sel) {
        let sn = &v.engine.cfg.snippets[hit.snippet];
        let mut label = Text::new(Face::Ui, 11.5, dim, cb);
        label.bold = true;
        p.text(v.note.unwrap_or("It writes"), rx, y + 30.0, 0.0, &label);
        let mut body = Text::new(Face::Ui, 20.0, text, cb);
        body.wrap_h = Some(248.0);
        body.line_h = Some(30.0);
        body.marks = &hit.ranges;
        body.mark_color = accent;
        p.text(&sn.text, rx, y + 56.0, 0.0, &body);

        let by = y + h - 92.0;
        p.line(rx, by, rx + cb, by, col(0xFFFFFF, 0.07), 1.0);
        let used = match v.uses.get(&sn.id) {
            Some((n, last)) if *n > 0 => {
                let day = last.split('T').next().unwrap_or("");
                format!("used {n} time{}, last {day}", if *n == 1 { "" } else { "s" })
            }
            _ => "not used yet".to_string(),
        };
        let mut u = Text::new(Face::Ui, 11.5, faint, 180.0);
        u.right = true;
        let (uw, _) = p.measure(&used, &u);
        let chips_end = rx + cb - uw.min(180.0) - 14.0;
        let mut cx = rx;
        for t in &sn.triggers {
            let mut chip = Text::new(Face::Mono, 12.0, accent, 140.0);
            chip.bold = true;
            let (cw, _) = p.measure(t, &chip);
            let cw = cw.min(140.0);
            if cx + cw + 16.0 > chips_end {
                break;
            }
            p.rrect(cx, by + 14.0, cw + 16.0, 24.0, 7.0, col(ACCENT, 0.13));
            p.text(t, cx + 8.0, by + 14.0, 24.0, &chip);
            cx += cw + 24.0;
        }
        if cb > 190.0 {
            p.text(&used, rx + cb - 180.0, by + 14.0, 24.0, &u);
        }
    } else {
        let mut e = Text::new(Face::Ui, 18.0, faint, cb);
        e.wrap_h = Some(120.0);
        e.line_h = Some(27.0);
        p.text("Type a word from the text you want", rx, y + 56.0, 0.0, &e);
    }
    let fy = y + h - 40.0;
    let key_fill = col(0xFFFFFF, 0.07);
    let hint = Text::new(Face::Ui, 11.5, faint, 120.0);
    let mut hx = rx;
    for (keys, what) in [
        (&["Enter"][..], "write it"),
        (&["\u{2191}", "\u{2193}"][..], "move"),
        (&["Esc"][..], "close"),
    ] {
        let need: f32 = keys.iter().map(|k| 16.0 + k.chars().count() as f32 * 6.4).sum::<f32>()
            + p.measure(what, &hint).0
            + 3.0;
        if hx + need > rx + cb {
            break;
        }
        for k in keys {
            hx = p.keycap(k, hx, fy + 4.0, key_fill, dim) + 4.0;
        }
        let (tw, _) = p.text(what, hx + 3.0, fy, 27.0, &hint);
        hx += tw + 22.0;
    }
    out
}

fn compact(p: &mut Painter, v: &View) -> Layout {
    let (x, y, w, h) = (MARGIN, MARGIN, PANEL_W, v.panel_h);
    let left = v.split.clamp(SPLIT_MIN, SPLIT_MAX);
    let rows = compact_rows(h).min(v.hits.len());
    let top = v.top.min(v.hits.len().saturating_sub(rows));
    let (text, dim, faint, accent) = (col(TEXT, 1.0), col(DIM, 1.0), col(FAINT, 1.0), col(ACCENT, 1.0));
    panel(p, x, y, w, h, left);
    p.line(x + left, y + 1.0, x + left, y + h - 1.0, col(0xFFFFFF, 0.06), 1.0);

    let mut out = Layout { panel: [x, y, w, h], rows: Vec::new() };
    let mut ry = y + 10.0;
    for i in top..top + rows {
        let sn = &v.engine.cfg.snippets[v.hits[i].snippet];
        let on = i == v.sel;
        if on {
            p.rrect(x + 10.0, ry, left - 20.0, COMPACT_ROW, 9.0, col(0xFFFFFF, 0.075));
        }
        let first = sn.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        let in_trig = word_at(&sn.triggers[0], v.mark).map(|m| vec![m]).unwrap_or_default();
        let in_first = word_at(first, v.mark).map(|m| vec![m]).unwrap_or_default();
        let mut trig = Text::new(Face::Mono, 13.5, if on { accent } else { col(TEXT, 0.8) }, left - 44.0);
        trig.bold = on;
        trig.marks = &in_trig;
        trig.mark_color = accent;
        p.text(&sn.triggers[0], x + 22.0, ry + 5.0, 20.0, &trig);
        let mut line = Text::new(Face::Ui, 12.0, if on { dim } else { faint }, left - 44.0);
        line.marks = &in_first;
        line.mark_color = accent;
        p.text(first, x + 22.0, ry + 24.0, 17.0, &line);
        out.rows.push((i, [x + 10.0, ry, left - 20.0, COMPACT_ROW]));
        ry += COMPACT_ROW;
    }
    if v.hits.len() > rows && rows > 0 {
        let track = rows as f32 * COMPACT_ROW - 10.0;
        let part = (rows as f32 / v.hits.len() as f32).max(0.12);
        let pos = top as f32 / (v.hits.len() - rows).max(1) as f32;
        p.rrect(x + left - 7.0, y + 15.0 + (track - track * part) * pos, 2.5, track * part, 1.25, col(0xFFFFFF, 0.16));
    }

    let rx = x + left + 34.0;
    let cb = body_w(v.split);
    let mut label = Text::new(Face::Ui, 11.5, if v.note.is_some() { accent } else { dim }, cb);
    label.bold = true;
    p.text(v.note.unwrap_or("It writes"), rx, y + 30.0, 0.0, &label);
    if let Some(hit) = v.hits.get(v.sel) {
        let sn = &v.engine.cfg.snippets[hit.snippet];
        let room = h - BODY_TOP - BODY_BOTTOM;
        let marks = word_at(&sn.text, v.mark).map(|m| vec![m]).unwrap_or_default();
        let size = BODY_SIZES
            .iter()
            .copied()
            .find(|&sz| p.wrapped_h(&sn.text, sz, cb) <= room + 0.5)
            .unwrap_or(BODY_SIZES[BODY_SIZES.len() - 1]);
        let mut body = Text::new(Face::Ui, size, text, cb);
        body.wrap_h = Some(room);
        body.line_h = Some(size * 1.5);
        body.marks = &marks;
        body.mark_color = accent;
        let (_, th) = p.text(&sn.text, rx, y + BODY_TOP, 0.0, &body);
        if th > room + 1.0 {
            let fy = y + h - BODY_BOTTOM - FADE;
            p.grad(rx - 4.0, fy, cb + 8.0, FADE + 2.0, 0.0, col(0x17191E, 0.0), col(0x17191E, 1.0));
        }
    }
    out
}

/// Where `typed` sits in `s` (case and spacing aside), at the start of a word.
pub fn word_at(s: &str, typed: &str) -> Option<(usize, usize)> {
    let low = |c: char| c.to_lowercase().next().unwrap_or(c);
    let want: Vec<char> = typed.split_whitespace().collect::<Vec<_>>().join(" ").chars().map(low).collect();
    if want.is_empty() {
        return None;
    }
    let have: Vec<char> = s.chars().map(low).collect();
    for start in 0..have.len() {
        if start > 0 && have[start - 1].is_alphanumeric() {
            continue;
        }
        let (mut i, mut j) = (start, 0);
        while i < have.len() && j < want.len() {
            if want[j] == ' ' && have[i].is_whitespace() {
                while i < have.len() && have[i].is_whitespace() {
                    i += 1;
                }
                j += 1;
            } else if have[i] == want[j] {
                i += 1;
                j += 1;
            } else {
                break;
            }
        }
        if j == want.len() {
            return Some((start, i - start));
        }
    }
    None
}

/// The tray icon as RGBA pixels: a dot that becomes a line (the Windows icon).
pub fn icon(size: u32, paused: bool) -> Option<Pixmap> {
    let mut pm = Pixmap::new(size, size)?;
    let fonts_free = Fonts { faces: Vec::new(), cache: RefCell::new(HashMap::new()) };
    let mut p = Painter { pm: &mut pm, s: size as f32 / 32.0, fonts: &fonts_free };
    p.grad(1.0, 1.0, 30.0, 30.0, 8.0, col(0x262A33, 1.0), col(0x14161B, 1.0));
    let ink = if paused { col(0x7C8594, 1.0) } else { col(ACCENT, 1.0) };
    p.rrect(6.5, 13.5, 5.0, 5.0, 2.5, ink);
    p.rrect(14.0, 14.0, 12.0, 4.0, 2.0, if paused { col(0x7C8594, 0.55) } else { col(TEXT, 1.0) });
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lights_what_was_typed() {
        assert_eq!(word_at("Confirm your text", "confirm  your"), Some((0, 12)));
        assert_eq!(word_at("oversee", "see"), None);
    }

    #[test]
    fn icon_draws() {
        let pm = icon(32, false).unwrap();
        // the dot is lit
        let px = pm.pixel(9, 16).unwrap();
        assert!(px.alpha() == 255 && px.blue() > 200);
    }
}
