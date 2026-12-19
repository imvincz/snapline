//! Annotations (pen strokes, arrows, rectangles, text), stored in image
//! pixels and rasterized straight into BGRA buffers. Shapes are drawn with
//! tiny-skia (colors given B/R-swapped); text is rendered by GDI into a
//! grayscale coverage mask that is then blended in, so it is crisp at both
//! the preview scale and full resolution.

use crate::surface::Surface;
use std::ptr::null_mut;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, PixmapMut, Stroke, Transform};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*};

pub type Pt = (f32, f32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Pen,
    Arrow,
    Rect,
    Text,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Pen(Vec<Pt>),
    Arrow(Pt, Pt),
    /// Two opposite corners.
    Rect(Pt, Pt),
    /// `at` is the top-left of the first line; `size` the font height, both
    /// in image pixels.
    Text { at: Pt, text: String, size: f32 },
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub kind: Kind,
    pub rgb: [u8; 3],
    /// Stroke width in image pixels.
    pub width: f32,
}

impl Shape {
    /// Shapes too small to be intended (a misclick) are dropped.
    pub fn is_meaningful(&self) -> bool {
        match &self.kind {
            Kind::Pen(p) => !p.is_empty(),
            Kind::Arrow(a, b) => (b.0 - a.0).hypot(b.1 - a.1) >= self.width.max(4.0),
            Kind::Rect(a, b) => (b.0 - a.0).abs() >= self.width.max(3.0) && (b.1 - a.1).abs() >= self.width.max(3.0),
            Kind::Text { text, .. } => !text.trim().is_empty(),
        }
    }
}

/// Draw `shapes` (image coordinates) onto a w x h BGRA buffer at `scale`.
pub fn render<'a>(bgra: &mut [u8], w: u32, h: u32, shapes: impl IntoIterator<Item = &'a Shape>, scale: f32) {
    for s in shapes {
        if let Kind::Text { at, text, size } = &s.kind {
            if let Some(mask) = TextMask::new(text, size * scale) {
                mask.blend(bgra, w as i32, h as i32, (at.0 * scale).round() as i32, (at.1 * scale).round() as i32, s.rgb);
            }
            continue;
        }
        let Some(mut pm) = PixmapMut::from_bytes(bgra, w, h) else { return };
        draw_shape(&mut pm, s, Transform::from_scale(scale, scale));
    }
}

fn draw_shape(pm: &mut PixmapMut, s: &Shape, t: Transform) {
    let mut paint = Paint::default();
    paint.set_color_rgba8(s.rgb[2], s.rgb[1], s.rgb[0], 255);
    paint.anti_alias = true;
    let stroke = Stroke { width: s.width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    match &s.kind {
        Kind::Pen(pts) if pts.len() == 1 => {
            if let Some(dot) = PathBuilder::from_circle(pts[0].0, pts[0].1, s.width / 2.0) {
                pm.fill_path(&dot, &paint, FillRule::Winding, t, None);
            }
        }
        Kind::Pen(pts) => {
            // Quadratic smoothing through midpoints removes mouse jaggies.
            let mut pb = PathBuilder::new();
            pb.move_to(pts[0].0, pts[0].1);
            for win in pts.windows(2).skip(1) {
                let (c, n) = (win[0], win[1]);
                pb.quad_to(c.0, c.1, (c.0 + n.0) / 2.0, (c.1 + n.1) / 2.0);
            }
            let last = pts[pts.len() - 1];
            pb.line_to(last.0, last.1);
            if let Some(path) = pb.finish() {
                pm.stroke_path(&path, &paint, &stroke, t, None);
            }
        }
        Kind::Rect(a, b) => {
            let r = tiny_skia::Rect::from_ltrb(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
            if let Some(path) = r.map(PathBuilder::from_rect) {
                pm.stroke_path(&path, &paint, &stroke, t, None);
            }
        }
        Kind::Arrow(a, b) => {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = dx.hypot(dy);
            if len < 0.5 {
                return;
            }
            let (ux, uy) = (dx / len, dy / len);
            let head = (s.width * 3.2 + 6.0).min(len);
            let half = head * 0.62;
            let base = (b.0 - ux * head, b.1 - uy * head);
            // Shaft stops inside the head so the round cap never pokes out.
            let shaft_end = (base.0 + ux * head * 0.3, base.1 + uy * head * 0.3);
            let mut pb = PathBuilder::new();
            pb.move_to(a.0, a.1);
            pb.line_to(shaft_end.0, shaft_end.1);
            if let Some(path) = pb.finish() {
                pm.stroke_path(&path, &paint, &stroke, t, None);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(b.0, b.1);
            pb.line_to(base.0 - uy * half, base.1 + ux * half);
            pb.line_to(base.0 + uy * half, base.1 - ux * half);
            pb.close();
            if let Some(path) = pb.finish() {
                pm.fill_path(&path, &paint, FillRule::Winding, t, None);
                let soft = Stroke { width: s.width * 0.5, line_join: LineJoin::Round, ..Stroke::default() };
                pm.stroke_path(&path, &paint, &soft, t, None);
            }
        }
        Kind::Text { .. } => {}
    }
}

/// Where the text caret goes after the last character, in buffer pixels at
/// `scale`: (x, y, height).
pub fn caret(s: &Shape, scale: f32) -> Option<(i32, i32, i32)> {
    let Kind::Text { at, text, size } = &s.kind else { return None };
    let m = TextMeasure::new(text, size * scale)?;
    let (x, y) = ((at.0 * scale).round() as i32, (at.1 * scale).round() as i32);
    Some((x + m.last_w, y + m.line_h * (m.lines - 1), m.line_h))
}

const FORMAT: DRAW_TEXT_FORMAT = DT_LEFT | DT_TOP | DT_NOPREFIX | DT_EXPANDTABS;

/// A memory DC with the annotation font selected.
struct FontDc {
    dc: HDC,
    font: HFONT,
    old: HGDIOBJ,
}

impl FontDc {
    fn new(dc: HDC, px: f32) -> Option<FontDc> {
        let px = px.round() as i32;
        if !(1..=4000).contains(&px) {
            return None;
        }
        let face = crate::util::wide("Segoe UI");
        unsafe {
            let font = CreateFontW(
                -px, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
            );
            if font.is_null() {
                return None;
            }
            let old = SelectObject(dc, font as _);
            Some(FontDc { dc, font, old })
        }
    }
}

impl Drop for FontDc {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.font as _);
        }
    }
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

struct TextMeasure {
    w: i32,
    h: i32,
    line_h: i32,
    lines: i32,
    last_w: i32,
}

impl TextMeasure {
    fn new(text: &str, px: f32) -> Option<TextMeasure> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let m = Self::with_dc(dc, text, px);
            DeleteDC(dc);
            m
        }
    }

    fn with_dc(dc: HDC, text: &str, px: f32) -> Option<TextMeasure> {
        let _font = FontDc::new(dc, px)?;
        unsafe {
            let mut tm = TEXTMETRICW::default();
            GetTextMetricsW(dc, &mut tm);
            let line_h = tm.tmHeight.max(1);
            let last = text.rsplit('\n').next().unwrap_or("");
            let mut size = SIZE::default();
            let l = utf16(last);
            GetTextExtentPoint32W(dc, l.as_ptr(), l.len() as i32, &mut size);
            let all = utf16(text);
            let mut rc = RECT::default();
            if !all.is_empty() {
                DrawTextW(dc, all.as_ptr(), all.len() as i32, &mut rc, FORMAT | DT_CALCRECT);
            }
            let lines = text.split('\n').count() as i32;
            Some(TextMeasure { w: rc.right.max(1), h: rc.bottom.max(line_h * lines), line_h, lines, last_w: size.cx })
        }
    }
}

/// Text coverage, one byte per pixel, plus a soft halo around it that keeps
/// text readable on busy screenshots. The text starts `pad` pixels in from
/// the top-left, leaving room for the halo and for glyphs that overhang
/// their advance (j, f).
struct TextMask {
    w: i32,
    h: i32,
    pad: i32,
    cov: Vec<u8>,
    halo: Vec<u8>,
}

impl TextMask {
    fn new(text: &str, px: f32) -> Option<TextMask> {
        if text.is_empty() {
            return None;
        }
        let m = TextMeasure::new(text, px)?;
        let pad = (px / 4.0).ceil() as i32 + 1;
        let (w, h) = (m.w + 2 * pad, m.h + 2 * pad);
        let mut surface = Surface::new(w, h).ok()?;
        surface.px_mut().fill(0);
        let dc = surface.dc();
        let _font = FontDc::new(dc, px)?;
        let s = utf16(text);
        let mut rc = RECT { left: pad, top: pad, right: w, bottom: h };
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            DrawTextW(dc, s.as_ptr(), s.len() as i32, &mut rc, FORMAT);
        }
        // White on black: any channel is the coverage.
        let cov: Vec<u8> = surface.px().iter().map(|p| (p >> 8) as u8).collect();
        let halo = dilate(&cov, w as usize, h as usize, ((px / 14.0).round() as usize).clamp(1, pad as usize));
        Some(TextMask { w, h, pad, cov, halo })
    }

    /// Blend `rgb` through the mask onto a BGRA buffer, the text's top-left
    /// at (x, y).
    fn blend(&self, bgra: &mut [u8], bw: i32, bh: i32, x: i32, y: i32, rgb: [u8; 3]) {
        // Dark halo, or a light one for (near-)black text.
        let luma = (rgb[0] as u32 * 299 + rgb[1] as u32 * 587 + rgb[2] as u32 * 114) / 1000;
        let halo = if luma < 60 { [255, 255, 255] } else { [0, 0, 0] };
        self.blend_mask(&self.halo, 140, bgra, bw, bh, x, y, halo);
        self.blend_mask(&self.cov, 255, bgra, bw, bh, x, y, rgb);
    }

    /// Blend `rgb` through `mask` (scaled by `opacity`/255).
    #[allow(clippy::too_many_arguments)]
    fn blend_mask(&self, mask: &[u8], opacity: u32, bgra: &mut [u8], bw: i32, bh: i32, x: i32, y: i32, rgb: [u8; 3]) {
        let (ox, oy) = (x - self.pad, y - self.pad);
        for my in 0..self.h {
            let ty = oy + my;
            if ty < 0 || ty >= bh {
                continue;
            }
            for mx in 0..self.w {
                let tx = ox + mx;
                if tx < 0 || tx >= bw {
                    continue;
                }
                let a = mask[(my * self.w + mx) as usize] as u32 * opacity / 255;
                if a == 0 {
                    continue;
                }
                let i = ((ty * bw + tx) * 4) as usize;
                for (c, v) in [rgb[2], rgb[1], rgb[0]].into_iter().enumerate() {
                    let d = bgra[i + c] as u32;
                    bgra[i + c] = ((v as u32 * a + d * (255 - a) + 127) / 255) as u8;
                }
            }
        }
    }
}

/// Grow coverage by `r` pixels (a separable max filter).
fn dilate(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let mut tmp = vec![0u8; src.len()];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        for x in 0..w {
            tmp[y * w + x] = row[x.saturating_sub(r)..(x + r + 1).min(w)].iter().copied().max().unwrap_or(0);
        }
    }
    let mut out = vec![0u8; src.len()];
    for x in 0..w {
        for y in 0..h {
            out[y * w + x] = (y.saturating_sub(r)..(y + r + 1).min(h)).map(|yy| tmp[yy * w + x]).max().unwrap_or(0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 3] = [255, 0, 0];

    /// Pixels in a BGRA buffer that are (close to) pure red.
    fn red_pixels(buf: &[u8], w: usize) -> Vec<(usize, usize)> {
        buf.chunks(4)
            .enumerate()
            .filter(|(_, p)| p[2] > 200 && p[1] < 60 && p[0] < 60)
            .map(|(i, _)| (i % w, i / w))
            .collect()
    }

    #[test]
    fn rect_is_an_outline() {
        let (w, h) = (100usize, 80usize);
        let mut buf = vec![0u8; w * h * 4];
        let s = Shape { kind: Kind::Rect((60.0, 50.0), (20.0, 10.0)), rgb: RED, width: 4.0 };
        render(&mut buf, w as u32, h as u32, [&s], 1.0);
        let red = red_pixels(&buf, w);
        assert!(red.contains(&(20, 30)) && red.contains(&(60, 30)) && red.contains(&(40, 10)) && red.contains(&(40, 50)));
        assert!(!red.contains(&(40, 30)), "the inside stays clear");
    }

    #[test]
    fn text_renders_at_its_position_and_scale() {
        let (w, h) = (400usize, 200usize);
        let s = Shape { kind: Kind::Text { at: (50.0, 40.0), text: "Hello\nworld".into(), size: 40.0 }, rgb: RED, width: 4.0 };
        for scale in [1.0f32, 0.5] {
            let mut buf = vec![0u8; w * h * 4];
            render(&mut buf, w as u32, h as u32, [&s], scale);
            let red = red_pixels(&buf, w);
            assert!(red.len() > 200, "text drawn at scale {scale}");
            let (x0, y0) = (red.iter().map(|p| p.0).min().unwrap(), red.iter().map(|p| p.1).min().unwrap());
            let y1 = red.iter().map(|p| p.1).max().unwrap();
            let (ax, ay) = ((50.0 * scale) as usize, (40.0 * scale) as usize);
            assert!(x0 >= ax.saturating_sub(2) && x0 < ax + (10.0 * scale) as usize, "left edge {x0} near {ax}");
            assert!(y0 >= ay && y0 < ay + (20.0 * scale) as usize, "top {y0} near {ay}");
            assert!(y1 > ay + (60.0 * scale) as usize, "two lines tall");
        }
    }

    #[test]
    fn caret_follows_the_last_line() {
        let text = |t: &str| Shape { kind: Kind::Text { at: (10.0, 10.0), text: t.into(), size: 30.0 }, rgb: RED, width: 4.0 };
        let (x0, y0, h) = caret(&text(""), 1.0).unwrap();
        assert_eq!((x0, y0), (10, 10));
        let (x1, y1, _) = caret(&text("abc"), 1.0).unwrap();
        assert!(x1 > x0 && y1 == y0);
        let (x2, y2, _) = caret(&text("abc\n"), 1.0).unwrap();
        assert!(x2 == x0 && y2 == y0 + h);
    }
}
