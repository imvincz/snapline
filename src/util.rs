use crate::surface::Rect;
use std::{fs, io::Write, path::PathBuf, ptr::null_mut, sync::OnceLock};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::*,
    System::SystemInformation::GetLocalTime,
    UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
};

/// NUL-terminated UTF-16 for Win32.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Text for Win32 calls that take a pointer and a length: the length
/// excludes the terminating 0, which keeps the pointer valid even for "".
/// (An empty Vec's pointer is dangling, and DrawTextW reads it anyway.)
pub fn wide_len(s: &str) -> (Vec<u16>, i32) {
    let w = wide(s);
    let n = w.len() as i32 - 1;
    (w, n)
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Snapline")
}

/// Local time as (yyyy-mm-dd, hhmmss, hh:mm:ss.mmm).
pub fn now_stamp() -> (String, String, String) {
    let mut t = Default::default();
    unsafe { GetLocalTime(&mut t) };
    let t: windows_sys::Win32::Foundation::SYSTEMTIME = t;
    (
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
        format!("{:02}{:02}{:02}", t.wHour, t.wMinute, t.wSecond),
        format!("{:02}:{:02}:{:02}.{:03}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds),
    )
}

/// Append a line to %LOCALAPPDATA%\Snapline\snapline.log (rotated at 512 KiB).
pub fn log(msg: impl AsRef<str>) {
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("snapline.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = fs::rename(&path, dir.join("snapline.old.log"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let (d, _, t) = now_stamp();
        let _ = writeln!(f, "{d} {t} [{}] {}", std::process::id(), msg.as_ref());
    }
}

/// Timing lines are logged only when SNAPLINE_TRACE is set.
pub fn trace(msg: impl AsRef<str>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("SNAPLINE_TRACE").is_some()) {
        log(msg);
    }
}

pub fn x_of(l: isize) -> i32 {
    (l & 0xFFFF) as u16 as i16 as i32
}
pub fn y_of(l: isize) -> i32 {
    ((l >> 16) & 0xFFFF) as u16 as i16 as i32
}

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

pub struct MonitorAt {
    pub rect: Rect,
    pub work: Rect,
    pub dpi: u32,
}

pub fn monitor_at(x: i32, y: i32) -> MonitorAt {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(hmon, &mut mi);
        let (mut dx, mut dy) = (96, 96);
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) != 0 {
            dx = 96;
        }
        MonitorAt { rect: Rect::from_win(mi.rcMonitor), work: Rect::from_win(mi.rcWork), dpi: dx }
    }
}

/// Every attached monitor as (HMONITOR, rect in physical virtual-desktop pixels).
pub fn monitors() -> Vec<(isize, Rect)> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, r: *mut RECT, data: isize) -> windows_sys::core::BOOL {
        let out = unsafe { &mut *(data as *mut Vec<(isize, Rect)>) };
        out.push((h as isize, Rect::from_win(unsafe { *r })));
        1
    }
    let mut out: Vec<(isize, Rect)> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), std::ptr::null(), Some(each), &mut out as *mut _ as isize) };
    out
}

pub fn ui_font(px: i32, bold: bool) -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -px, 0, 0, 0, if bold { 600 } else { 400 }, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
        )
    }
}
