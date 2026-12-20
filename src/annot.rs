//! Annotations (pen strokes, arrows, rectangles, ellipses, text, blurred
//! regions), stored in image pixels and rasterized straight into BGRA
//! buffers. Shapes are drawn with tiny-skia (colors given B/R-swapped); text
//! is rendered by GDI into a grayscale coverage mask that is then blended
//! in, so it is crisp at both the preview scale and full resolution.

use crate::{surface::Surface, util::wide_len};
use std::ptr::null_mut;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, PixmapMut, Stroke, StrokeDash, Transform};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*};

pub type Pt = (f32, f32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    /// Select, move and delete what is already drawn.
    Select,
    Pen,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Blur,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Pen(Vec<Pt>),
    Arrow(Pt, Pt),
    /// Two opposite corners.
    Rect(Pt, Pt),
    /// The ellipse inside the box with these opposite corners.
    Ellipse(Pt, Pt),
    /// A region whose content is pixelated and blurred beyond recognition.
    Blur(Pt, Pt),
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
    /// Rectangles and ellipses: filled instead of outlined.
    pub fill: bool,
}

impl Shape {
    /// Shapes too small to be intended (a misclick) are dropped.
    pub fn is_meaningful(&self) -> bool {
        match &self.kind {
            Kind::Pen(p) => !p.is_empty(),
            Kind::Arrow(a, b) => (b.0 - a.0).hypot(b.1 - a.1) >= self.width.max(4.0),
            Kind::Rect(a, b) | Kind::Ellipse(a, b) | Kind::Blur(a, b) => {
                (b.0 - a.0).abs() >= self.width.max(3.0) && (b.1 - a.1).abs() >= self.width.max(3.0)
            }
            Kind::Text { text, .. } => !text.trim().is_empty(),
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        let mv = |p: &mut Pt| {
            p.0 += dx;
            p.1 += dy;
        };
        match &mut self.kind {
            Kind::Pen(pts) => pts.iter_mut().for_each(mv),
            Kind::Arrow(a, b) | Kind::Rect(a, b) | Kind::Ellipse(a, b) | Kind::Blur(a, b) => {
                mv(a);
                mv(b);
            }
            Kind::Text { at, .. } => mv(at),
        }
    }

    /// The bounding box (x0, y0, x1, y1) in image pixels, stroke included.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let half = self.width / 2.0;
        let span = |pts: &mut dyn Iterator<Item = Pt>| {
            pts.fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |(x0, y0, x1, y1), p| (x0.min(p.0), y0.min(p.1), x1.max(p.0), y1.max(p.1)))
        };
        let (x0, y0, x1, y1) = match &self.kind {
            Kind::Pen(pts) => span(&mut pts.iter().copied()),
            Kind::Arrow(a, b) | Kind::Rect(a, b) | Kind::Ellipse(a, b) => span(&mut [*a, *b].into_iter()),
            Kind::Blur(a, b) => return span(&mut [*a, *b].into_iter()),
            Kind::Text { at, text, size } => {
                let (w, h) = TextMeasure::new(text, *size).map_or((0, 0), |m| (m.w, m.h));
                return (at.0, at.1, at.0 + w as f32, at.1 + h as f32);
            }
        };
        let head = if matches!(self.kind, Kind::Arrow(..)) { self.width * 2.0 + 4.0 } else { 0.0 };
        (x0 - half - head, y0 - half - head, x1 + half + head, y1 + half + head)
    }

    /// Whether image point `p` is on the shape, within `tol` image pixels.
    /// Outlines are picked on the line, so what is inside stays clickable;
    /// filled shapes, blur and text anywhere inside.
    pub fn hit(&self, p: Pt, tol: f32) -> bool {
        let reach = self.width / 2.0 + tol;
        let inside = |a: &Pt, b: &Pt| p.0 >= a.0.min(b.0) - tol && p.0 <= a.0.max(b.0) + tol && p.1 >= a.1.min(b.1) - tol && p.1 <= a.1.max(b.1) + tol;
        match &self.kind {
            Kind::Pen(pts) if pts.len() == 1 => dist(p, pts[0]) <= reach,
            Kind::Pen(pts) => pts.windows(2).any(|w| seg_dist(p, w[0], w[1]) <= reach),
            Kind::Arrow(a, b) => seg_dist(p, *a, *b) <= reach.max(self.width * 1.6),
            Kind::Rect(a, b) if self.fill => inside(a, b),
            Kind::Rect(a, b) => {
                let (x0, y0, x1, y1) = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
                [((x0, y0), (x1, y0)), ((x1, y0), (x1, y1)), ((x1, y1), (x0, y1)), ((x0, y1), (x0, y0))]
                    .iter()
                    .any(|&(u, v)| seg_dist(p, u, v) <= reach)
            }
            Kind::Ellipse(a, b) => {
                let (cx, cy) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
                let (rx, ry) = (((b.0 - a.0) / 2.0).abs().max(0.5), ((b.1 - a.1) / 2.0).abs().max(0.5));
                let d = ((p.0 - cx) / rx).hypot((p.1 - cy) / ry);
                if self.fill { d <= 1.0 + tol / rx.min(ry) } else { (d - 1.0).abs() * rx.min(ry) <= reach }
            }
            Kind::Blur(a, b) => inside(a, b),
            Kind::Text { .. } => {
                let (x0, y0, x1, y1) = self.bounds();
                p.0 >= x0 - tol && p.0 <= x1 + tol && p.1 >= y0 - tol && p.1 <= y1 + tol
            }
        }
    }
}

fn dist(a: Pt, b: Pt) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Distance from `p` to the segment a-b.
fn seg_dist(p: Pt, a: Pt, b: Pt) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-6 {
        return dist(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    dist(p, (a.0 + t * dx, a.1 + t * dy))
}

/// A dashed selection outline around image box `b`, drawn at `scale`.
pub fn draw_selection(bgra: &mut [u8], w: u32, h: u32, b: (f32, f32, f32, f32), scale: f32, gap: f32) {
    let Some(mut pm) = PixmapMut::from_bytes(bgra, w, h) else { return };
    let r = tiny_skia::Rect::from_ltrb(b.0 * scale - gap, b.1 * scale - gap, b.2 * scale + gap, b.3 * scale + gap);
    let Some(path) = r.map(PathBuilder::from_rect) else { return };
    let paint = |c: [u8; 3]| {
        let mut p = Paint::default();
        p.set_color_rgba8(c[2], c[1], c[0], 255);
        p.anti_alias = true;
        p
    };
    let width = (gap / 3.0).max(1.0);
    // A white line under blue dashes shows on any background.
    pm.stroke_path(&path, &paint([255, 255, 255]), &Stroke { width, ..Stroke::default() }, Transform::identity(), None);
    let dash = StrokeDash::new(vec![width * 4.0, width * 3.0], 0.0);
    pm.stroke_path(&path, &paint([10, 132, 255]), &Stroke { width, dash, ..Stroke::default() }, Transform::identity(), None);
}

/// Draw `shapes` (image coordinates) onto a w x h BGRA buffer at `scale`.
pub fn render<'a>(bgra: &mut [u8], w: u32, h: u32, shapes: impl IntoIterator<Item = &'a Shape>, scale: f32) {
    for s in shapes {
        if let Kind::Blur(a, b) = &s.kind {
            blur(bgra, w as usize, h as usize, *a, *b, scale);
            continue;
        }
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
        Kind::Rect(a, b) | Kind::Ellipse(a, b) => {
            let r = tiny_skia::Rect::from_ltrb(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
            let path = r.and_then(|r| if matches!(s.kind, Kind::Rect(..)) { Some(PathBuilder::from_rect(r)) } else { PathBuilder::from_oval(r) });
            if let Some(path) = path {
                if s.fill {
                    pm.fill_path(&path, &paint, FillRule::Winding, t, None);
                } else {
                    pm.stroke_path(&path, &paint, &stroke, t, None);
                }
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
        Kind::Text { .. } | Kind::Blur(..) => {}
    }
}

/// Blur cell size in image pixels: well above the height of screen text,
/// so blurred text is unreadable and can't be reconstructed.
const BLUR_CELL: f32 = 14.0;

/// Reduce the region to one average color per cell, which destroys the
/// detail, then scale that grid back up with bilinear interpolation so it
/// reads as a smooth blur rather than a mosaic. Working on the small grid
/// keeps this fast: a full 4K region takes a few tens of milliseconds.
fn blur(bgra: &mut [u8], w: usize, h: usize, a: Pt, b: Pt, scale: f32) {
    let clampx = |v: f32| (v.round().max(0.0) as usize).min(w);
    let clampy = |v: f32| (v.round().max(0.0) as usize).min(h);
    let (x0, x1) = (clampx(a.0.min(b.0) * scale), clampx(a.0.max(b.0) * scale));
    let (y0, y1) = (clampy(a.1.min(b.1) * scale), clampy(a.1.max(b.1) * scale));
    let (rw, rh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if rw < 2 || rh < 2 {
        return;
    }
    let cell = ((BLUR_CELL * scale).round() as usize).max(2);
    let (gw, gh) = (rw.div_ceil(cell), rh.div_ceil(cell));

    // Average each cell.
    let mut sum = vec![[0u32; 4]; gw * gh];
    for y in 0..rh {
        let row = &bgra[((y0 + y) * w + x0) * 4..((y0 + y) * w + x1) * 4];
        let g = &mut sum[(y / cell) * gw..(y / cell + 1) * gw];
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            let c = &mut g[x / cell];
            c[0] += p[0] as u32;
            c[1] += p[1] as u32;
            c[2] += p[2] as u32;
            c[3] += 1;
        }
    }
    let avg: Vec<[u32; 3]> = sum.iter().map(|c| [c[0] / c[3], c[1] / c[3], c[2] / c[3]]).collect();
    // Soften the grid a little (3x3 box) so the result has no visible cells.
    let mut grid = vec![[0u32; 3]; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let (mut acc, mut n) = ([0u32; 3], 0);
            for yy in gy.saturating_sub(1)..(gy + 2).min(gh) {
                for xx in gx.saturating_sub(1)..(gx + 2).min(gw) {
                    let v = avg[yy * gw + xx];
                    (0..3).for_each(|c| acc[c] += v[c]);
                    n += 1;
                }
            }
            grid[gy * gw + gx] = acc.map(|v| v / n);
        }
    }

    // Bilinear upsample, 8-bit fixed-point weights; columns precomputed.
    let lerp_at = |i: usize, n: usize| {
        let f = ((i as f32 + 0.5) / cell as f32 - 0.5).clamp(0.0, (n - 1) as f32);
        let i0 = f.floor() as usize;
        (i0, (i0 + 1).min(n - 1), ((f - i0 as f32) * 256.0) as u32)
    };
    let cols: Vec<(usize, usize, u32)> = (0..rw).map(|x| lerp_at(x, gw)).collect();
    for y in 0..rh {
        let (r0, r1, fy) = lerp_at(y, gh);
        let (top, bottom) = (&grid[r0 * gw..(r0 + 1) * gw], &grid[r1 * gw..(r1 + 1) * gw]);
        let row = &mut bgra[((y0 + y) * w + x0) * 4..((y0 + y) * w + x1) * 4];
        for (p, &(c0, c1, fx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            for c in 0..3 {
                let t = top[c0][c] * (256 - fx) + top[c1][c] * fx;
                let b = bottom[c0][c] * (256 - fx) + bottom[c1][c] * fx;
                p[c] = ((t * (256 - fy) + b * fy) >> 16) as u8;
            }
        }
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
            let (l, n) = wide_len(last);
            GetTextExtentPoint32W(dc, l.as_ptr(), n, &mut size);
            let (all, n) = wide_len(text);
            let mut rc = RECT::default();
            DrawTextW(dc, all.as_ptr(), n, &mut rc, FORMAT | DT_CALCRECT);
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
        let (s, n) = wide_len(text);
        let mut rc = RECT { left: pad, top: pad, right: w, bottom: h };
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            DrawTextW(dc, s.as_ptr(), n, &mut rc, FORMAT);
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
        let s = Shape { kind: Kind::Rect((60.0, 50.0), (20.0, 10.0)), rgb: RED, width: 4.0, fill: false };
        render(&mut buf, w as u32, h as u32, [&s], 1.0);
        let red = red_pixels(&buf, w);
        assert!(red.contains(&(20, 30)) && red.contains(&(60, 30)) && red.contains(&(40, 10)) && red.contains(&(40, 50)));
        assert!(!red.contains(&(40, 30)), "the inside stays clear");
    }

    #[test]
    fn text_renders_at_its_position_and_scale() {
        let (w, h) = (400usize, 200usize);
        let s = Shape { kind: Kind::Text { at: (50.0, 40.0), text: "Hello\nworld".into(), size: 40.0 }, rgb: RED, width: 4.0, fill: false };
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
        let text = |t: &str| Shape { kind: Kind::Text { at: (10.0, 10.0), text: t.into(), size: 30.0 }, rgb: RED, width: 4.0, fill: false };
        let (x0, y0, h) = caret(&text(""), 1.0).unwrap();
        assert_eq!((x0, y0), (10, 10));
        let (x1, y1, _) = caret(&text("abc"), 1.0).unwrap();
        assert!(x1 > x0 && y1 == y0);
        let (x2, y2, _) = caret(&text("abc\n"), 1.0).unwrap();
        assert!(x2 == x0 && y2 == y0 + h);
    }

    fn shape(kind: Kind, fill: bool) -> Shape {
        Shape { kind, rgb: RED, width: 4.0, fill }
    }

    #[test]
    fn blur_destroys_detail_inside_only() {
        let (w, h) = (120usize, 80usize);
        // One-pixel black/white stripes, like small text.
        let mut buf: Vec<u8> = (0..w * h).flat_map(|i| if (i % w) % 2 == 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
        let before = buf.clone();
        render(&mut buf, w as u32, h as u32, [&shape(Kind::Blur((20.0, 10.0), (100.0, 70.0)), false)], 1.0);
        let px = |b: &[u8], x: usize, y: usize| b[(y * w + x) * 4] as i32;
        for y in 12..68 {
            for x in 22..98 {
                assert!((px(&buf, x, y) - 128).abs() < 40, "detail left at {x},{y}: {}", px(&buf, x, y));
            }
        }
        for (x, y) in [(5, 5), (110, 40), (60, 75), (19, 40)] {
            assert_eq!(px(&buf, x, y), px(&before, x, y), "outside changed at {x},{y}");
        }
    }

    #[test]
    fn filled_ellipse_covers_its_middle_not_its_corners() {
        let (w, h) = (100usize, 100usize);
        let mut buf = vec![0u8; w * h * 4];
        render(&mut buf, w as u32, h as u32, [&shape(Kind::Ellipse((10.0, 20.0), (90.0, 80.0)), true)], 1.0);
        let red = red_pixels(&buf, w);
        assert!(red.contains(&(50, 50)) && red.contains(&(15, 50)));
        assert!(!red.contains(&(12, 22)) && !red.contains(&(88, 78)));
    }

    #[test]
    fn hit_testing() {
        let outline = shape(Kind::Rect((10.0, 10.0), (90.0, 60.0)), false);
        assert!(outline.hit((10.0, 30.0), 3.0) && outline.hit((50.0, 61.0), 3.0));
        assert!(!outline.hit((50.0, 35.0), 3.0), "the inside of an outline stays clickable through");
        let filled = shape(Kind::Rect((10.0, 10.0), (90.0, 60.0)), true);
        assert!(filled.hit((50.0, 35.0), 3.0));
        let ring = shape(Kind::Ellipse((0.0, 0.0), (100.0, 50.0)), false);
        assert!(ring.hit((50.0, 1.0), 3.0) && !ring.hit((50.0, 25.0), 3.0));
        let pen = shape(Kind::Pen(vec![(0.0, 0.0), (50.0, 0.0), (50.0, 50.0)]), false);
        assert!(pen.hit((25.0, 2.0), 2.0) && pen.hit((52.0, 30.0), 2.0) && !pen.hit((25.0, 25.0), 2.0));
        let text = shape(Kind::Text { at: (10.0, 10.0), text: "Hi there".into(), size: 30.0 }, false);
        assert!(text.hit((30.0, 25.0), 2.0) && !text.hit((300.0, 25.0), 2.0));
    }

    #[test]
    fn translate_moves_every_kind() {
        for kind in [
            Kind::Pen(vec![(1.0, 2.0), (3.0, 4.0)]),
            Kind::Arrow((1.0, 2.0), (3.0, 4.0)),
            Kind::Rect((1.0, 2.0), (30.0, 40.0)),
            Kind::Ellipse((1.0, 2.0), (30.0, 40.0)),
            Kind::Blur((1.0, 2.0), (30.0, 40.0)),
            Kind::Text { at: (1.0, 2.0), text: "x".into(), size: 20.0 },
        ] {
            let mut s = shape(kind, false);
            let b = s.bounds();
            s.translate(10.0, -5.0);
            let m = s.bounds();
            assert!((m.0 - b.0 - 10.0).abs() < 0.01 && (m.1 - b.1 + 5.0).abs() < 0.01, "{:?}", s.kind);
        }
    }


    #[test]
    fn empty_text_and_lines_measure_safely() {
        for text in ["", "\n", "line\n", "\n\nend"] {
            let m = TextMeasure::new(text, 24.0).expect("measured");
            assert_eq!(m.lines, text.split('\n').count() as i32);
            assert!(m.h >= m.line_h * m.lines);
        }
    }
}
