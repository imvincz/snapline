//! Renders the toolbar icons to a PNG for a visual check.
use snapline::icons::{self, Icon};
fn main() {
    let (w, h) = (13 * 60u32, 60u32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for p in px.chunks_mut(4) { p.copy_from_slice(&[34, 32, 32, 255]); }
    {
        let mut pm = tiny_skia::PixmapMut::from_bytes(&mut px, w, h).unwrap();
        for (i, ic) in [Icon::Select, Icon::Pen, Icon::Arrow, Icon::Rect, Icon::Ellipse, Icon::Text, Icon::Blur, Icon::Fill, Icon::Undo, Icon::Copy, Icon::Save, Icon::Check, Icon::Cross].into_iter().enumerate() {
            icons::draw(&mut pm, ic, 30.0 + 60.0 * i as f32, 30.0, 30.0, [232, 232, 236]);
        }
    }
    let rgb: Vec<u8> = px.chunks(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let f = std::fs::File::create(std::env::args().nth(1).unwrap()).unwrap();
    let mut e = png::Encoder::new(f, w, h);
    e.set_color(png::ColorType::Rgb);
    e.write_header().unwrap().write_image_data(&rgb).unwrap();
}
