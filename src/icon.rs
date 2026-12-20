//! The app icon, drawn at runtime at exactly the size Windows asks for.

use std::ptr::null_mut;
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub fn make(size: i32) -> HICON {
    let n = size.max(16) as u32;
    // Icons want straight BGRA.
    let mut bgra = crate::icon_art::rgba(n);
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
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
