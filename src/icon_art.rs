//! The app icon's artwork, at any size. Only tiny-skia: build.rs includes
//! this file too, to embed the same icon in the exe.

use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// Straight (not premultiplied) RGBA, `n` by `n`.
pub fn rgba(n: u32) -> Vec<u8> {
    let n = n.max(16);
    let Some(mut pm) = Pixmap::new(n, n) else { return vec![0; (n * n * 4) as usize] };
    let f = n as f32 / 32.0;
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color_rgba8(37, 99, 235, 255);
    let mut pb = PathBuilder::new();
    let (r, e) = (7.0 * f, 32.0 * f);
    pb.move_to(r, 0.0);
    pb.line_to(e - r, 0.0);
    pb.quad_to(e, 0.0, e, r);
    pb.line_to(e, e - r);
    pb.quad_to(e, e, e - r, e);
    pb.line_to(r, e);
    pb.quad_to(0.0, e, 0.0, e - r);
    pb.line_to(0.0, r);
    pb.quad_to(0.0, 0.0, r, 0.0);
    pb.close();
    if let Some(p) = pb.finish() {
        pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
    // Four selection corners.
    paint.set_color_rgba8(255, 255, 255, 255);
    let stroke = Stroke { width: 3.2 * f, line_cap: LineCap::Round, ..Stroke::default() };
    let (a, b, l) = (8.0 * f, 24.0 * f, 6.0 * f);
    for (x, y, dx, dy) in [(a, a, 1.0, 1.0), (b, a, -1.0, 1.0), (a, b, 1.0, -1.0), (b, b, -1.0, -1.0)] {
        let mut pb = PathBuilder::new();
        pb.move_to(x + dx * l, y);
        pb.line_to(x, y);
        pb.line_to(x, y + dy * l);
        if let Some(p) = pb.finish() {
            pm.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
        }
    }
    pm.pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}
