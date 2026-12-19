//! Pen strokes and arrows, stored in image pixels and rasterized with
//! tiny-skia straight into BGRA buffers (colors are given B/R-swapped).

use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, PixmapMut, Stroke, Transform};

pub type Pt = (f32, f32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Pen,
    Arrow,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Pen(Vec<Pt>),
    Arrow(Pt, Pt),
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub kind: Kind,
    pub rgb: [u8; 3],
    /// Stroke width in image pixels.
    pub width: f32,
}

impl Shape {
    /// An arrow shorter than this many image pixels is treated as a misclick.
    pub fn is_meaningful(&self) -> bool {
        match &self.kind {
            Kind::Pen(p) => !p.is_empty(),
            Kind::Arrow(a, b) => (b.0 - a.0).hypot(b.1 - a.1) >= self.width.max(4.0),
        }
    }
}

/// Draw `shapes` (image coordinates) onto a w x h BGRA buffer at `scale`.
pub fn render<'a>(bgra: &mut [u8], w: u32, h: u32, shapes: impl IntoIterator<Item = &'a Shape>, scale: f32) {
    let Some(mut pm) = PixmapMut::from_bytes(bgra, w, h) else { return };
    let t = Transform::from_scale(scale, scale);
    for s in shapes {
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
            Kind::Arrow(a, b) => {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = dx.hypot(dy);
                if len < 0.5 {
                    continue;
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
        }
    }
}
