//! The app icon, drawn at runtime at exactly the size Windows asks for.

use std::ptr::null_mut;
use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub fn make(size: i32) -> HICON {
    let n = size.max(16) as u32;
    let Some(mut pm) = Pixmap::new(n, n) else { return null_mut() };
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
    // Icons want straight (not premultiplied) BGRA.
    let bgra: Vec<u8> = pm
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.blue(), c.green(), c.red(), c.alpha()]
        })
        .collect();
    unsafe {
        let info = crate::surface::bitmap_info(n as i32, n as i32);
        let mut bits = null_mut();
        let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if color.is_null() || bits.is_null() {
            return null_mut();
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        let zeros = vec![0u8; (n as usize).div_ceil(16) * 2 * n as usize];
        let mask = CreateBitmap(n as i32, n as i32, 1, 1, zeros.as_ptr().cast());
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}
