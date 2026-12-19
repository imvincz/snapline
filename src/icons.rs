//! Toolbar icons (thin rounded strokes on a 24-unit grid, rasterized at the
//! window's DPI so they stay sharp at any scale) and the shape helpers the
//! editor and settings windows draw with. Colors are RGB; targets are BGRA.

use crate::surface::Rect;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, PixmapMut, Stroke, Transform};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Select,
    Pen,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Blur,
    Fill,
    Undo,
    Copy,
    Save,
    Check,
    Cross,
}

/// Quarter-circle control-point distance for a unit radius.
const K: f32 = 0.552_284_8;

fn path(icon: Icon) -> Option<tiny_skia::Path> {
    let mut p = PathBuilder::new();
    match icon {
        Icon::Pen => {
            p.move_to(16.5, 3.5);
            p.line_to(20.5, 7.5);
            p.line_to(8.0, 20.0);
            p.line_to(3.5, 20.5);
            p.line_to(4.0, 16.0);
            p.close();
            p.move_to(14.0, 6.0);
            p.line_to(18.0, 10.0);
        }
        Icon::Arrow => {
            p.move_to(5.0, 19.0);
            p.line_to(19.0, 5.0);
            p.move_to(9.0, 5.0);
            p.line_to(19.0, 5.0);
            p.line_to(19.0, 15.0);
        }
        Icon::Select => {
            p.move_to(6.5, 3.5);
            p.line_to(6.5, 18.5);
            p.line_to(10.5, 14.8);
            p.line_to(13.2, 20.5);
            p.line_to(15.4, 19.5);
            p.line_to(12.8, 13.8);
            p.line_to(18.0, 13.5);
            p.close();
        }
        Icon::Rect => rounded(&mut p, 4.0, 6.0, 20.0, 18.0, 2.0),
        Icon::Ellipse => p.push_circle(12.0, 12.0, 8.0),
        Icon::Blur => {
            p.move_to(12.0, 3.5);
            p.quad_to(6.0, 10.5, 6.0, 14.5);
            p.quad_to(6.0, 20.5, 12.0, 20.5);
            p.quad_to(18.0, 20.5, 18.0, 14.5);
            p.quad_to(18.0, 10.5, 12.0, 3.5);
            p.close();
            p.move_to(9.2, 15.0);
            p.quad_to(9.4, 17.4, 11.5, 17.8);
        }
        Icon::Fill => {
            rounded(&mut p, 4.5, 4.5, 19.5, 19.5, 3.0);
            p.move_to(4.8, 12.5);
            p.line_to(12.5, 4.8);
            p.move_to(5.5, 18.5);
            p.line_to(18.5, 5.5);
            p.move_to(11.5, 19.2);
            p.line_to(19.2, 11.5);
        }
        Icon::Text => {
            p.move_to(6.0, 7.0);
            p.line_to(6.0, 5.0);
            p.line_to(18.0, 5.0);
            p.line_to(18.0, 7.0);
            p.move_to(12.0, 5.0);
            p.line_to(12.0, 19.0);
            p.move_to(9.5, 19.0);
            p.line_to(14.5, 19.0);
        }
        Icon::Undo => {
            let r = 5.5;
            p.move_to(9.0, 14.0);
            p.line_to(4.0, 9.0);
            p.line_to(9.0, 4.0);
            p.move_to(4.0, 9.0);
            p.line_to(14.5, 9.0);
            p.cubic_to(14.5 + r * K, 9.0, 20.0, 14.5 - r * K, 20.0, 14.5);
            p.cubic_to(20.0, 14.5 + r * K, 14.5 + r * K, 20.0, 14.5, 20.0);
            p.line_to(11.0, 20.0);
        }
        Icon::Copy => {
            rounded(&mut p, 9.0, 9.0, 20.0, 20.0, 2.0);
            p.move_to(5.0, 15.0);
            p.line_to(5.0, 6.0);
            p.quad_to(5.0, 4.0, 7.0, 4.0);
            p.line_to(15.0, 4.0);
        }
        Icon::Save => {
            p.move_to(12.0, 4.0);
            p.line_to(12.0, 15.0);
            p.move_to(7.0, 10.0);
            p.line_to(12.0, 15.0);
            p.line_to(17.0, 10.0);
            p.move_to(4.0, 16.0);
            p.line_to(4.0, 18.5);
            p.quad_to(4.0, 20.0, 5.5, 20.0);
            p.line_to(18.5, 20.0);
            p.quad_to(20.0, 20.0, 20.0, 18.5);
            p.line_to(20.0, 16.0);
        }
        Icon::Check => {
            p.move_to(5.0, 12.5);
            p.line_to(10.0, 17.5);
            p.line_to(19.0, 7.0);
        }
        Icon::Cross => {
            p.move_to(6.0, 6.0);
            p.line_to(18.0, 18.0);
            p.move_to(18.0, 6.0);
            p.line_to(6.0, 18.0);
        }
    }
    p.finish()
}

fn rounded(p: &mut PathBuilder, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
    p.move_to(x0 + r, y0);
    p.line_to(x1 - r, y0);
    p.quad_to(x1, y0, x1, y0 + r);
    p.line_to(x1, y1 - r);
    p.quad_to(x1, y1, x1 - r, y1);
    p.line_to(x0 + r, y1);
    p.quad_to(x0, y1, x0, y1 - r);
    p.line_to(x0, y0 + r);
    p.quad_to(x0, y0, x0 + r, y0);
    p.close();
}

/// Draw `icon` centered at (cx, cy), `size` pixels square.
pub fn draw(pm: &mut PixmapMut, icon: Icon, cx: f32, cy: f32, size: f32, rgb: [u8; 3]) {
    let Some(path) = path(icon) else { return };
    let s = size / 24.0;
    let t = Transform::from_row(s, 0.0, 0.0, s, cx - size / 2.0, cy - size / 2.0);
    let stroke = Stroke { width: 1.8, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    pm.stroke_path(&path, &paint_of(rgb), &stroke, t, None);
}

fn paint_of(rgb: [u8; 3]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(rgb[2], rgb[1], rgb[0], 255); // BGRA target
    p.anti_alias = true;
    p
}

pub fn fill_circle(pm: &mut PixmapMut, x: f32, y: f32, r: f32, c: [u8; 3]) {
    if let Some(p) = PathBuilder::from_circle(x, y, r) {
        pm.fill_path(&p, &paint_of(c), FillRule::Winding, Transform::identity(), None);
    }
}

pub fn stroke_circle(pm: &mut PixmapMut, x: f32, y: f32, r: f32, width: f32, c: [u8; 3]) {
    if let Some(p) = PathBuilder::from_circle(x, y, r) {
        let s = Stroke { width, ..Stroke::default() };
        pm.stroke_path(&p, &paint_of(c), &s, Transform::identity(), None);
    }
}

fn round_path(r: Rect, rad: f32, inset: f32) -> Option<tiny_skia::Path> {
    let (x0, y0) = (r.x as f32 + inset, r.y as f32 + inset);
    let (x1, y1) = (r.right() as f32 - inset, r.bottom() as f32 - inset);
    let rad = rad.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    let mut pb = PathBuilder::new();
    rounded(&mut pb, x0, y0, x1, y1, rad);
    pb.finish()
}

pub fn fill_round(pm: &mut PixmapMut, r: Rect, rad: f32, c: [u8; 3]) {
    if let Some(p) = round_path(r, rad, 0.0) {
        pm.fill_path(&p, &paint_of(c), FillRule::Winding, Transform::identity(), None);
    }
}

/// A rounded outline drawn just inside `r`.
pub fn stroke_round(pm: &mut PixmapMut, r: Rect, rad: f32, width: f32, c: [u8; 3]) {
    if let Some(p) = round_path(r, rad, width / 2.0) {
        let s = Stroke { width, ..Stroke::default() };
        pm.stroke_path(&p, &paint_of(c), &s, Transform::identity(), None);
    }
}
