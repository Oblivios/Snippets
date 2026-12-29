//! The list, drawn with Direct2D into a bitmap with real transparency: the snippets on
//! the left, the whole text of the one you are on at the right. The same code paints the
//! live popup and the `--shot` picture the settings page shows.

use crate::engine::{Engine, Hit};
use std::collections::HashMap;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;

/// Room around the panel for its shadow, in logical pixels.
pub const MARGIN: f32 = 44.0;
pub const PANEL_W: f32 = 840.0;
pub const PANEL_H: f32 = 432.0;
pub const MAX_ROWS: usize = 9;
/// How wide the list side may be dragged, and where it starts.
pub const SPLIT_MIN: f32 = 170.0;
pub const SPLIT_MAX: f32 = 540.0;
pub const SPLIT_DEFAULT: f32 = 286.0;
/// The completion shortcut's list: the big list's panel without the search field and
/// the key hints. Its rows are taller: trigger, then the text's first line.
const COMPACT_ROW: f32 = 46.0;
/// Where the whole text starts on the right, and the room under it.
const BODY_TOP: f32 = 54.0;
const BODY_BOTTOM: f32 = 24.0;
/// The whole text's sizes: the first that fits the panel is used; at the last one, a text
/// still too long is cut with a fade. Lines are one and a half times the size apart.
const BODY_SIZES: [f32; 3] = [14.0, 13.0, 12.0];
/// The fade where a text too long for the panel is cut.
const FADE: f32 = 54.0;

/// The rows' part of the completion list's height.
fn compact_rows_h(rows: usize) -> f32 {
    20.0 + rows.clamp(1, MAX_ROWS) as f32 * COMPACT_ROW
}

/// How many rows fit in a completion list this tall.
pub fn compact_rows(panel_h: f32) -> usize {
    (((panel_h - 20.0) / COMPACT_ROW).floor() as usize).clamp(1, MAX_ROWS)
}

/// The whole text's width on the right of the completion list.
fn body_w(split: f32) -> f32 {
    PANEL_W - split.clamp(SPLIT_MIN, SPLIT_MAX) - 68.0
}

const TEXT: u32 = 0xECEEF2;
const DIM: u32 = 0x8C93A0;
const FAINT: u32 = 0x636A77;
const ACCENT: u32 = 0x8DBBFF;

/// Everything a frame needs to know.
pub struct View<'a> {
    pub query: &'a str,
    pub caret_on: bool,
    pub hits: &'a [Hit],
    pub sel: usize,
    pub top: usize,
    pub engine: &'a Engine,
    pub uses: &'a HashMap<String, (u64, String)>,
    /// Said above the text, e.g. "2 possible for .cbi".
    pub note: Option<&'a str>,
    /// Width of the list side.
    pub split: f32,
    /// The pointer is on the divider, or dragging it.
    pub split_hot: bool,
    /// The completion shortcut's small list instead of the whole one.
    pub compact: bool,
    /// In the small list: what was typed, lit where a row's text or trigger has it.
    pub mark: &'a str,
    /// The small list's panel height (see `Gfx::compact_height`).
    pub panel_h: f32,
}

/// Where things ended up, in logical pixels inside the window, for the mouse.
#[derive(Default, Clone)]
pub struct Layout {
    pub panel: [f32; 4],
    pub rows: Vec<(usize, [f32; 4])>,
    /// x of the line between the list and the text.
    pub split_x: f32,
}

/// A 32-bit bitmap with alpha that both GDI and Direct2D can reach.
pub struct Surface {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub bits: *mut u8,
    pub w: i32,
    pub h: i32,
}

impl Surface {
    pub unsafe fn new(w: i32, h: i32) -> Result<Surface> {
        let dc = CreateCompatibleDC(None);
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(dc, bmp);
        Ok(Surface {
            dc,
            bmp,
            old,
            bits: bits as *mut u8,
            w,
            h,
        })
    }

    pub fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp);
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct Gfx {
    dw: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    ui: HSTRING,
    display: HSTRING,
    mono: HSTRING,
}

unsafe fn has_family(dw: &IDWriteFactory, name: &str) -> bool {
    let mut coll: Option<IDWriteFontCollection> = None;
    if dw.GetSystemFontCollection(&mut coll, false).is_err() {
        return false;
    }
    let Some(coll) = coll else { return false };
    let (mut index, mut exists) = (0u32, BOOL(0));
    coll.FindFamilyName(&HSTRING::from(name), &mut index, &mut exists)
        .is_ok()
        && exists.as_bool()
}

impl Gfx {
    pub unsafe fn new() -> Result<Gfx> {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = d2d.CreateDCRenderTarget(&props)?;
        let pick = |names: &[&str]| -> HSTRING {
            for n in names {
                if has_family(&dw, n) {
                    return HSTRING::from(*n);
                }
            }
            HSTRING::from("Segoe UI")
        };
        let ui = pick(&["Segoe UI Variable Text", "Segoe UI"]);
        let display = pick(&["Segoe UI Variable Display", "Segoe UI"]);
        let mono = pick(&["Cascadia Mono", "Cascadia Code", "Consolas"]);
        Ok(Gfx {
            dw,
            rt,
            ui,
            display,
            mono,
        })
    }

    /// Paint one frame. `backdrop` fills the whole picture first (for `--shot`); the live
    /// popup leaves it clear so the desktop shows through around the panel.
    pub unsafe fn paint(
        &self,
        surf: &Surface,
        scale: f32,
        view: &View,
        backdrop: bool,
    ) -> Result<Layout> {
        let rc = RECT {
            left: 0,
            top: 0,
            right: surf.w,
            bottom: surf.h,
        };
        self.rt.BindDC(surf.dc, &rc)?;
        self.rt.BeginDraw();
        self.rt
            .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        self.rt.Clear(Some(&col(0, 0.0)));
        let p = Painter {
            rt: &self.rt,
            dw: &self.dw,
            s: scale,
            ui: &self.ui,
            display: &self.display,
            mono: &self.mono,
        };
        if backdrop {
            let (w, h) = (surf.w as f32 / scale, surf.h as f32 / scale);
            p.grad(0.0, 0.0, w, h, 0.0, col(0x343B4A, 1.0), col(0x1B1F29, 1.0));
        }
        let layout = if view.compact {
            compact(&p, view)
        } else {
            list(&p, view)
        };
        self.rt.EndDraw(None, None)?;
        Ok(layout)
    }

    /// The completion list's panel height: room for the rows and for the tallest of the
    /// texts at the first size, wrapped, at most `cap`. It keeps that height while the
    /// choice moves; a text taller than the room is drawn smaller, then cut with a fade.
    pub unsafe fn compact_height(&self, engine: &Engine, hits: &[Hit], split: f32, cap: f32) -> f32 {
        let mut h = compact_rows_h(hits.len());
        for hit in hits.iter().take(40) {
            let text = &engine.cfg.snippets[hit.snippet].text;
            let th = wrapped_h(&self.dw, &self.display, text, BODY_SIZES[0], body_w(split));
            h = h.max(BODY_TOP + th + BODY_BOTTOM);
        }
        h.max(150.0).min(cap)
    }

    /// The tray icon: a dot that becomes a line, short text turning into long text.
    pub unsafe fn paint_icon(&self, surf: &Surface, paused: bool) -> Result<()> {
        let rc = RECT {
            left: 0,
            top: 0,
            right: surf.w,
            bottom: surf.h,
        };
        self.rt.BindDC(surf.dc, &rc)?;
        self.rt.BeginDraw();
        self.rt.Clear(Some(&col(0, 0.0)));
        let s = surf.w as f32 / 32.0;
        let p = Painter {
            rt: &self.rt,
            dw: &self.dw,
            s,
            ui: &self.ui,
            display: &self.display,
            mono: &self.mono,
        };
        p.grad(
            1.0,
            1.0,
            30.0,
            30.0,
            8.0,
            col(0x262A33, 1.0),
            col(0x14161B, 1.0),
        );
        let ink = if paused {
            col(0x7C8594, 1.0)
        } else {
            col(ACCENT, 1.0)
        };
        p.rrect(6.5, 13.5, 5.0, 5.0, 2.5, ink);
        p.rrect(
            14.0,
            14.0,
            12.0,
            4.0,
            2.0,
            if paused {
                col(0x7C8594, 0.55)
            } else {
                col(TEXT, 1.0)
            },
        );
        self.rt.EndDraw(None, None)?;
        Ok(())
    }
}

pub fn col(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 255) as f32 / 255.0,
        g: ((hex >> 8) & 255) as f32 / 255.0,
        b: (hex & 255) as f32 / 255.0,
        a,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Face {
    Ui,
    Display,
    Mono,
}

struct Text<'a> {
    face: Face,
    size: f32,
    weight: i32,
    color: D2D1_COLOR_F,
    max_w: f32,
    /// Wrap inside this height instead of one line with an ellipsis.
    wrap_h: Option<f32>,
    line_h: Option<f32>,
    right: bool,
    marks: &'a [(usize, usize)],
    mark_color: D2D1_COLOR_F,
}

impl<'a> Text<'a> {
    fn new(face: Face, size: f32, color: D2D1_COLOR_F, max_w: f32) -> Text<'a> {
        Text {
            face,
            size,
            weight: 400,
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

struct Painter<'a> {
    rt: &'a ID2D1DCRenderTarget,
    dw: &'a IDWriteFactory,
    s: f32,
    ui: &'a HSTRING,
    display: &'a HSTRING,
    mono: &'a HSTRING,
}

impl<'a> Painter<'a> {
    unsafe fn brush(&self, c: D2D1_COLOR_F) -> ID2D1SolidColorBrush {
        self.rt.CreateSolidColorBrush(&c, None).expect("brush")
    }

    fn rr(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> D2D1_ROUNDED_RECT {
        let s = self.s;
        D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x * s,
                top: y * s,
                right: (x + w) * s,
                bottom: (y + h) * s,
            },
            radiusX: r * s,
            radiusY: r * s,
        }
    }

    unsafe fn rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: D2D1_COLOR_F) {
        self.rt
            .FillRoundedRectangle(&self.rr(x, y, w, h, r), &self.brush(c));
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn stroke(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: D2D1_COLOR_F, width: f32) {
        self.rt.DrawRoundedRectangle(
            &self.rr(x, y, w, h, r),
            &self.brush(c),
            width * self.s,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn grad(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        top: D2D1_COLOR_F,
        bottom: D2D1_COLOR_F,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: top,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: bottom,
            },
        ];
        let Ok(coll) =
            self.rt
                .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
        else {
            return;
        };
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: D2D_POINT_2F {
                x: x * self.s,
                y: y * self.s,
            },
            endPoint: D2D_POINT_2F {
                x: x * self.s,
                y: (y + h) * self.s,
            },
        };
        if let Ok(b) = self.rt.CreateLinearGradientBrush(&props, None, &coll) {
            self.rt.FillRoundedRectangle(&self.rr(x, y, w, h, r), &b);
        }
    }

    unsafe fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, c: D2D1_COLOR_F, width: f32) {
        let s = self.s;
        self.rt.DrawLine(
            D2D_POINT_2F {
                x: x0 * s,
                y: y0 * s,
            },
            D2D_POINT_2F {
                x: x1 * s,
                y: y1 * s,
            },
            &self.brush(c),
            width * s,
            None,
        );
    }

    /// A soft shadow under a panel. Layers spread evenly from inside the edge to outside
    /// it, weighted like a bell: stacked, they fall off in a smooth S, with no visible step.
    unsafe fn shadow(&self, x: f32, y: f32, w: f32, h: f32, r: f32, strength: f32) {
        const N: usize = 40;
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

    unsafe fn format(&self, t: &Text) -> Option<IDWriteTextFormat> {
        let family = match t.face {
            Face::Ui => self.ui,
            Face::Display => self.display,
            Face::Mono => self.mono,
        };
        self.dw
            .CreateTextFormat(
                family,
                None,
                DWRITE_FONT_WEIGHT(t.weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                t.size * self.s,
                w!("en-us"),
            )
            .ok()
    }

    /// Draws text; `row_h` > 0 centres it vertically in that height. Returns its size.
    unsafe fn text(&self, s: &str, x: f32, y: f32, row_h: f32, t: &Text) -> (f32, f32) {
        if s.is_empty() || t.max_w <= 0.0 {
            return (0.0, 0.0);
        }
        let k = self.s;
        let Some(fmt) = self.format(t) else {
            return (0.0, 0.0);
        };
        let wide: Vec<u16> = s.encode_utf16().collect();
        let max_h = t.wrap_h.unwrap_or(t.size * 2.0);
        if t.wrap_h.is_none() {
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        let Ok(layout) = self
            .dw
            .CreateTextLayout(&wide, &fmt, t.max_w * k, max_h * k)
        else {
            return (0.0, 0.0);
        };
        if t.wrap_h.is_none() {
            if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = layout.SetTrimming(&trim, &sign);
            }
        }
        if let Some(lh) = t.line_h {
            let _ =
                layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh * k, lh * k * 0.78);
        }
        if !t.marks.is_empty() {
            let mark = self.brush(t.mark_color);
            // character positions to UTF-16 positions
            let mut at: Vec<u32> = Vec::with_capacity(s.len() + 1);
            let mut n = 0u32;
            for c in s.chars() {
                at.push(n);
                n += c.len_utf16() as u32;
            }
            at.push(n);
            for &(start, len) in t.marks {
                if start + len >= at.len() {
                    continue;
                }
                let range = DWRITE_TEXT_RANGE {
                    startPosition: at[start],
                    length: at[start + len] - at[start],
                };
                let _ = layout.SetDrawingEffect(&mark, range);
                let _ = layout.SetFontWeight(DWRITE_FONT_WEIGHT(600), range);
            }
        }
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        let px = if t.right {
            (x + t.max_w) * k - m.width
        } else {
            x * k
        };
        let py = if row_h > 0.0 {
            y * k + (row_h * k - m.height) / 2.0
        } else {
            y * k
        };
        self.rt.DrawTextLayout(
            D2D_POINT_2F {
                x: px.round(),
                y: py.round(),
            },
            &layout,
            &self.brush(t.color),
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
        (m.widthIncludingTrailingWhitespace / k, m.height / k)
    }

    unsafe fn measure(&self, s: &str, t: &Text) -> (f32, f32) {
        let k = self.s;
        let Some(fmt) = self.format(t) else {
            return (0.0, 0.0);
        };
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let wide: Vec<u16> = s.encode_utf16().collect();
        let Ok(layout) = self.dw.CreateTextLayout(&wide, &fmt, 4000.0, 200.0) else {
            return (0.0, 0.0);
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        (m.widthIncludingTrailingWhitespace / k, m.height / k)
    }

    /// A small key shape with its name, for the hints. Returns the x after it.
    unsafe fn keycap(
        &self,
        label: &str,
        x: f32,
        y: f32,
        fill: D2D1_COLOR_F,
        ink: D2D1_COLOR_F,
    ) -> f32 {
        let w = 12.0 + label.chars().count() as f32 * 6.4;
        self.rrect(x, y, w, 19.0, 5.0, fill);
        let mut t = Text::new(Face::Ui, 11.0, ink, w);
        t.weight = 500;
        let (tw, _) = self.measure(label, &t);
        self.text(label, x + (w - tw) / 2.0, y, 19.0, &t);
        x + w
    }
}

unsafe fn list(p: &Painter, v: &View) -> Layout {
    let top = v.top.min(v.hits.len().saturating_sub(1));
    let range = top..(top + MAX_ROWS).min(v.hits.len());
    let (x, y, w, h) = (MARGIN, MARGIN, PANEL_W, PANEL_H);
    let left = v.split.clamp(SPLIT_MIN, SPLIT_MAX);
    let text = col(TEXT, 1.0);
    let dim = col(DIM, 1.0);
    let faint = col(FAINT, 1.0);
    let accent = col(ACCENT, 1.0);

    p.shadow(x, y, w, h, 16.0, 0.5);
    p.grad(x, y, w, h, 16.0, col(0x1F2228, 1.0), col(0x17191E, 1.0));
    // the list side sits a little deeper
    p.rt.PushAxisAlignedClip(
        &D2D_RECT_F {
            left: x * p.s,
            top: y * p.s,
            right: (x + left) * p.s,
            bottom: (y + h) * p.s,
        },
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    );
    p.rrect(x, y, w, h, 16.0, col(0x000000, 0.2));
    p.rt.PopAxisAlignedClip();
    p.stroke(
        x + 0.5,
        y + 0.5,
        w - 1.0,
        h - 1.0,
        15.5,
        col(0xFFFFFF, 0.085),
        1.0,
    );

    // the line you can drag: it lights up under the pointer
    if v.split_hot {
        p.line(
            x + left,
            y + 12.0,
            x + left,
            y + h - 12.0,
            col(ACCENT, 0.85),
            2.0,
        );
    } else {
        p.line(
            x + left,
            y + 1.0,
            x + left,
            y + h - 1.0,
            col(0xFFFFFF, 0.06),
            1.0,
        );
    }

    // search field, with its magnifying glass
    let ring = D2D1_ELLIPSE {
        point: D2D_POINT_2F {
            x: (x + 27.0) * p.s,
            y: (y + 29.5) * p.s,
        },
        radiusX: 5.4 * p.s,
        radiusY: 5.4 * p.s,
    };
    p.rt.DrawEllipse(&ring, &p.brush(dim), 1.5 * p.s, None);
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
    p.line(
        x + 20.0,
        y + 54.0,
        x + left - 20.0,
        y + 54.0,
        col(0xFFFFFF, 0.08),
        1.0,
    );

    let mut out = Layout {
        panel: [x, y, w, h],
        rows: Vec::new(),
        split_x: x + left,
    };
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
        let mut trig = Text::new(
            Face::Mono,
            13.5,
            if on { accent } else { col(TEXT, 0.8) },
            left - 44.0 - count_w,
        );
        trig.weight = if on { 600 } else { 400 };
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
        // where we are in a longer list
        let shown = range.len();
        let track = shown as f32 * 38.0 - 10.0;
        let part = (shown as f32 / v.hits.len() as f32).max(0.12);
        let pos = top as f32 / (v.hits.len() - shown).max(1) as f32;
        p.rrect(
            x + left - 7.0,
            y + 69.0 + (track - track * part) * pos,
            2.5,
            track * part,
            1.25,
            col(0xFFFFFF, 0.16),
        );
    }

    // the selected snippet, in full
    let rx = x + left + 34.0;
    let cb = w - left - 68.0;
    if let Some(hit) = v.hits.get(v.sel) {
        let sn = &v.engine.cfg.snippets[hit.snippet];
        let mut label = Text::new(Face::Ui, 11.5, dim, cb);
        label.weight = 500;
        p.text(v.note.unwrap_or("It writes"), rx, y + 30.0, 0.0, &label);
        let mut body = Text::new(Face::Display, 20.0, text, cb);
        body.wrap_h = Some(248.0);
        body.line_h = Some(30.0);
        body.marks = &hit.ranges;
        body.mark_color = accent;
        p.text(&sn.text, rx, y + 56.0, 0.0, &body);

        // what else calls it, and how often
        let by = y + h - 92.0;
        p.line(rx, by, rx + cb, by, col(0xFFFFFF, 0.07), 1.0);
        let used = match v.uses.get(&sn.id) {
            Some((n, last)) if *n > 0 => {
                let day = last.split('T').next().unwrap_or("");
                format!(
                    "used {n} time{}, last {day}",
                    if *n == 1 { "" } else { "s" }
                )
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
            chip.weight = 500;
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
        let mut e = Text::new(Face::Display, 18.0, faint, cb);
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
        let need: f32 = keys
            .iter()
            .map(|k| 16.0 + k.chars().count() as f32 * 6.4)
            .sum::<f32>()
            + p.measure(what, &hint).0
            + 3.0;
        if hx + need > rx + cb {
            break; // the text side was dragged narrow: say less rather than spill
        }
        for k in keys {
            hx = p.keycap(k, hx, fy + 4.0, key_fill, dim) + 4.0;
        }
        let (tw, _) = p.text(what, hx + 3.0, fy, 27.0, &hint);
        hx += tw + 22.0;
    }
    out
}

/// How tall `text` is, wrapped at `w`, at this size.
unsafe fn wrapped_h(dw: &IDWriteFactory, family: &HSTRING, text: &str, size: f32, w: f32) -> f32 {
    let Ok(fmt) = dw.CreateTextFormat(
        family,
        None,
        DWRITE_FONT_WEIGHT(400),
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!("en-us"),
    ) else {
        return 0.0;
    };
    let wide: Vec<u16> = text.encode_utf16().collect();
    let Ok(layout) = dw.CreateTextLayout(&wide, &fmt, w, 100_000.0) else {
        return 0.0;
    };
    let lh = size * 1.5;
    let _ = layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh, lh * 0.78);
    let mut m = DWRITE_TEXT_METRICS::default();
    let _ = layout.GetMetrics(&mut m);
    m.height
}

/// The completion shortcut's list: the big list's panel, without the search field and the
/// key hints. The snippets on the left (trigger, then the first line of the text), the
/// whole text of the lit one on the right, wrapped; what was typed is lit in both, as
/// search hits are. A text taller than the panel shows its start and fades out at the cut.
unsafe fn compact(p: &Painter, v: &View) -> Layout {
    let (x, y, w, h) = (MARGIN, MARGIN, PANEL_W, v.panel_h);
    let left = v.split.clamp(SPLIT_MIN, SPLIT_MAX);
    let rows = compact_rows(h).min(v.hits.len());
    let top = v.top.min(v.hits.len().saturating_sub(rows));
    let text = col(TEXT, 1.0);
    let dim = col(DIM, 1.0);
    let faint = col(FAINT, 1.0);
    let accent = col(ACCENT, 1.0);

    p.shadow(x, y, w, h, 16.0, 0.5);
    p.grad(x, y, w, h, 16.0, col(0x1F2228, 1.0), col(0x17191E, 1.0));
    // the list side sits a little deeper
    p.rt.PushAxisAlignedClip(
        &D2D_RECT_F {
            left: x * p.s,
            top: y * p.s,
            right: (x + left) * p.s,
            bottom: (y + h) * p.s,
        },
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    );
    p.rrect(x, y, w, h, 16.0, col(0x000000, 0.2));
    p.rt.PopAxisAlignedClip();
    p.stroke(
        x + 0.5,
        y + 0.5,
        w - 1.0,
        h - 1.0,
        15.5,
        col(0xFFFFFF, 0.085),
        1.0,
    );
    p.line(
        x + left,
        y + 1.0,
        x + left,
        y + h - 1.0,
        col(0xFFFFFF, 0.06),
        1.0,
    );

    let mut out = Layout {
        panel: [x, y, w, h],
        rows: Vec::new(),
        split_x: f32::MIN,
    };
    let mut ry = y + 10.0;
    for i in top..top + rows {
        let sn = &v.engine.cfg.snippets[v.hits[i].snippet];
        let on = i == v.sel;
        if on {
            p.rrect(x + 10.0, ry, left - 20.0, COMPACT_ROW, 9.0, col(0xFFFFFF, 0.075));
        }
        let first = sn
            .text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let in_trig = word_at(&sn.triggers[0], v.mark).map(|m| vec![m]).unwrap_or_default();
        let in_first = word_at(first, v.mark).map(|m| vec![m]).unwrap_or_default();
        let mut trig = Text::new(
            Face::Mono,
            13.5,
            if on { accent } else { col(TEXT, 0.8) },
            left - 44.0,
        );
        trig.weight = if on { 600 } else { 400 };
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
        // where we are in a longer list
        let track = rows as f32 * COMPACT_ROW - 10.0;
        let part = (rows as f32 / v.hits.len() as f32).max(0.12);
        let pos = top as f32 / (v.hits.len() - rows).max(1) as f32;
        p.rrect(
            x + left - 7.0,
            y + 15.0 + (track - track * part) * pos,
            2.5,
            track * part,
            1.25,
            col(0xFFFFFF, 0.16),
        );
    }

    // the lit snippet, in full
    let rx = x + left + 34.0;
    let cb = body_w(v.split);
    let mut label = Text::new(Face::Ui, 11.5, if v.note.is_some() { accent } else { dim }, cb);
    label.weight = 500;
    p.text(v.note.unwrap_or("It writes"), rx, y + 30.0, 0.0, &label);
    if let Some(hit) = v.hits.get(v.sel) {
        let sn = &v.engine.cfg.snippets[hit.snippet];
        let room = h - BODY_TOP - BODY_BOTTOM;
        let marks = word_at(&sn.text, v.mark).map(|m| vec![m]).unwrap_or_default();
        // the first size at which it all fits; the smallest otherwise
        let size = BODY_SIZES
            .iter()
            .copied()
            .find(|&sz| wrapped_h(p.dw, p.display, &sn.text, sz, cb) <= room + 0.5)
            .unwrap_or(BODY_SIZES[BODY_SIZES.len() - 1]);
        let mut body = Text::new(Face::Display, size, text, cb);
        body.wrap_h = Some(room);
        body.line_h = Some(size * 1.5);
        body.marks = &marks;
        body.mark_color = accent;
        let (_, th) = p.text(&sn.text, rx, y + BODY_TOP, 0.0, &body);
        if th > room + 1.0 {
            // cut: the start stays, the rest fades into the panel
            let fy = y + h - BODY_BOTTOM - FADE;
            p.grad(rx - 4.0, fy, cb + 8.0, FADE + 2.0, 0.0, col(0x17191E, 0.0), col(0x17191E, 1.0));
        }
    }
    out
}

/// Where `typed` sits in `s` (case and spacing aside), at the start of a word, the
/// earliest place first: (first character, how many), in characters.
fn word_at(s: &str, typed: &str) -> Option<(usize, usize)> {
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

#[cfg(test)]
mod tests {
    use super::word_at;

    #[test]
    fn lights_what_was_typed() {
        assert_eq!(word_at("Confirm your text", "confirm  your"), Some((0, 12)));
        assert_eq!(word_at(".cbip", ".cb"), Some((0, 3)));
        assert_eq!(word_at("is this consultation done", "cons"), Some((8, 4)));
        // only at the start of a word
        assert_eq!(word_at("oversee", "see"), None);
        assert_eq!(word_at("anything", ""), None);
    }
}
