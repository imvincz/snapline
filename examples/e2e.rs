//! End-to-end driver: synthesizes the hotkey, a drag, edits, and checks the
//! clipboard. Requires a running `snapline --worker`. It takes over the mouse
//! and keyboard for a few seconds; don't touch them while it runs.
//!
//!     SHOTS=<dir> cargo run --release --example e2e
use snapline::surface::{Rect, Surface};
use std::{env, ptr::null_mut, thread::sleep, time::{Duration, Instant}};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{BITMAPINFOHEADER, ClientToScreen},
    System::{DataExchange::*, Memory::*},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

fn key(vk: u16, up: bool) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } } }
}
fn mouse(flags: u32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}
fn send(i: &[INPUT]) {
    unsafe { SendInput(i.len() as u32, i.as_ptr(), size_of::<INPUT>() as i32) };
}
fn chord() {
    send(&[key(VK_LWIN, false), key(VK_SHIFT, false), key(b'S' as u16, false)]);
    sleep(Duration::from_millis(30));
    send(&[key(b'S' as u16, true), key(VK_SHIFT, true), key(VK_LWIN, true)]);
}
fn drag(a: (i32, i32), b: (i32, i32)) {
    unsafe { SetCursorPos(a.0, a.1) };
    sleep(Duration::from_millis(40));
    send(&[mouse(MOUSEEVENTF_LEFTDOWN)]);
    for i in 1..=20 {
        unsafe { SetCursorPos(a.0 + (b.0 - a.0) * i / 20, a.1 + (b.1 - a.1) * i / 20) };
        send(&[mouse(MOUSEEVENTF_MOVE)]);
        sleep(Duration::from_millis(8));
    }
    send(&[mouse(MOUSEEVENTF_LEFTUP)]);
}
fn find(class: &str) -> HWND {
    let c: Vec<u16> = class.encode_utf16().chain(Some(0)).collect();
    unsafe { FindWindowW(c.as_ptr(), std::ptr::null()) }
}
fn visible(class: &str) -> bool {
    let h = find(class);
    !h.is_null() && unsafe { IsWindowVisible(h) } != 0
}
/// (w, h, count of strongly red pixels) of the clipboard CF_DIB.
fn clip() -> Option<(i32, i32, usize)> {
    unsafe {
        if OpenClipboard(null_mut()) == 0 { return None; }
        let h = GetClipboardData(8);
        let r = if h.is_null() { None } else {
            let p = GlobalLock(h) as *const u8;
            let bih = std::ptr::read_unaligned(p as *const BITMAPINFOHEADER);
            let n = (bih.biWidth * bih.biHeight.abs()) as usize;
            let px = std::slice::from_raw_parts(p.add(bih.biSize as usize) as *const u32, n);
            let red = px.iter().filter(|&&c| (c >> 16) & 255 > 200 && (c >> 8) & 255 < 90 && c & 255 < 80).count();
            GlobalUnlock(h);
            Some((bih.biWidth, bih.biHeight, red))
        };
        CloseClipboard();
        r
    }
}
fn shot(name: &str, r: Rect) {
    let dir = env::var("SHOTS").unwrap_or_else(|_| ".".into());
    let mut s = Surface::new(r.w, r.h).unwrap();
    s.blit_from_screen(0, 0, r).unwrap();
    // Save at half size to keep files small.
    let (w, h) = (r.w / 2, r.h / 2);
    let px = s.px();
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h { for x in 0..w { let p = px[(y * 2 * r.w + x * 2) as usize]; rgb.extend([(p >> 16) as u8, (p >> 8) as u8, p as u8]); } }
    let f = std::fs::File::create(format!("{dir}/{name}.png")).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.write_header().unwrap().write_image_data(&rgb).unwrap();
}
fn wait_for(what: &str, f: impl Fn() -> bool) -> Duration {
    let t = Instant::now();
    while !f() { if t.elapsed() > Duration::from_secs(3) { panic!("timeout waiting for {what}"); } sleep(Duration::from_millis(1)); }
    t.elapsed()
}

fn main() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let desk = Rect::desktop();
    // 1. Esc cancels the overlay.
    chord();
    println!("overlay visible after {:.0?}", wait_for("overlay", || visible("SnaplineOverlay")));
    sleep(Duration::from_millis(150));
    send(&[key(VK_ESCAPE, false), key(VK_ESCAPE, true)]);
    println!("overlay hidden by Esc after {:.0?}", wait_for("esc", || !visible("SnaplineOverlay")));
    sleep(Duration::from_millis(300));

    // 2. Snip a region spanning both monitors.
    let seq0 = unsafe { GetClipboardSequenceNumber() };
    chord();
    wait_for("overlay", || visible("SnaplineOverlay"));
    sleep(Duration::from_millis(150));
    // A region around the middle of the virtual desktop (spans monitors
    // when there are several side by side).
    let a = (desk.x + desk.w * 2 / 5, desk.y + desk.h * 3 / 10);
    let b = (desk.x + desk.w * 16 / 25, desk.y + desk.h * 7 / 10);
    unsafe { SetCursorPos(a.0, a.1) };
    send(&[mouse(MOUSEEVENTF_LEFTDOWN)]);
    for i in 1..=10 { unsafe { SetCursorPos(a.0 + (b.0 - a.0) * i / 20, a.1 + (b.1 - a.1) * i / 20) }; send(&[mouse(MOUSEEVENTF_MOVE)]); sleep(Duration::from_millis(10)); }
    sleep(Duration::from_millis(100));
    shot("1-overlay-dragging", desk);
    for i in 11..=20 { unsafe { SetCursorPos(a.0 + (b.0 - a.0) * i / 20, a.1 + (b.1 - a.1) * i / 20) }; send(&[mouse(MOUSEEVENTF_MOVE)]); sleep(Duration::from_millis(10)); }
    let t = Instant::now();
    send(&[mouse(MOUSEEVENTF_LEFTUP)]);
    let dt = wait_for("clipboard", || unsafe { GetClipboardSequenceNumber() } != seq0);
    println!("clipboard updated {dt:.0?} after release: {:?}", clip());
    wait_for("editor", || visible("SnaplineEditor"));
    println!("editor visible {:.0?} after release", t.elapsed());
    sleep(Duration::from_millis(300));

    if env::var("QUICK").is_ok() { sleep(Duration::from_millis(300)); send(&[key(VK_ESCAPE, false), key(VK_ESCAPE, true)]); return; }
    // 3. Draw an arrow and a pen stroke; the clipboard should follow.
    let ed = find("SnaplineEditor");
    let mut rc = RECT::default();
    let mut origin = POINT::default();
    unsafe { GetClientRect(ed, &mut rc); ClientToScreen(ed, &mut origin) };
    println!("editor client {}x{} at {:?}", rc.right, rc.bottom, (origin.x, origin.y));
    let (cx, cy) = (origin.x + rc.right / 2, origin.y + rc.bottom / 2);
    send(&[key(b'A' as u16, false), key(b'A' as u16, true)]);
    drag((cx - 300, cy + 150), (cx, cy));
    sleep(Duration::from_millis(50));
    send(&[key(b'P' as u16, false), key(b'P' as u16, true)]);
    drag((cx + 50, cy - 100), (cx + 350, cy - 20));
    sleep(Duration::from_millis(500));
    println!("after edits clipboard: {:?}", clip());
    let mut wr = RECT::default();
    unsafe { GetWindowRect(ed, &mut wr) };
    shot("2-editor", Rect::from_win(wr));
    // Undo once: clipboard should lose some red.
    send(&[key(VK_CONTROL, false), key(b'Z' as u16, false), key(b'Z' as u16, true), key(VK_CONTROL, true)]);
    sleep(Duration::from_millis(500));
    println!("after undo clipboard: {:?}", clip());
    send(&[key(VK_ESCAPE, false), key(VK_ESCAPE, true)]);
    wait_for("editor close", || !visible("SnaplineEditor"));
    println!("editor closed");
}
