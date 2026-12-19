use crate::surface::Image;
use std::{io, mem::size_of, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER},
    System::{DataExchange::*, Memory::*},
};

const CF_DIB: u32 = 8;

/// Put `img` on the clipboard as a bottom-up 32 bpp CF_DIB, the format every
/// Windows app reads; Windows synthesizes CF_BITMAP and CF_DIBV5 from it.
/// Returns the clipboard sequence number after the write.
pub fn set_image(owner: HWND, img: &Image) -> io::Result<u32> {
    let (w, h) = (img.w as usize, img.h as usize);
    let header = size_of::<BITMAPINFOHEADER>();
    let size = header + w * h * 4;
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, size);
        if mem.is_null() {
            return Err(io::Error::other(format!("GlobalAlloc({size}) failed")));
        }
        let base = GlobalLock(mem) as *mut u8;
        if base.is_null() {
            GlobalFree(mem);
            return Err(io::Error::last_os_error());
        }
        let bih = BITMAPINFOHEADER {
            biSize: header as u32,
            biWidth: img.w,
            biHeight: img.h, // positive: bottom-up, the most compatible layout
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: (w * h * 4) as u32,
            ..Default::default()
        };
        std::ptr::write_unaligned(base as *mut BITMAPINFOHEADER, bih);
        let pixels = std::slice::from_raw_parts_mut(base.add(header) as *mut u32, w * h);
        for (y, dst) in pixels.chunks_exact_mut(w).enumerate() {
            let src = &img.px[(h - 1 - y) * w..(h - y) * w];
            for (d, s) in dst.iter_mut().zip(src) {
                *d = s | 0xFF00_0000;
            }
        }
        GlobalUnlock(mem);

        let t = std::time::Instant::now();
        // Another process (a clipboard manager) may hold the clipboard briefly.
        let mut opened = false;
        for _ in 0..40 {
            if OpenClipboard(owner) != 0 {
                opened = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        if !opened {
            GlobalFree(mem);
            return Err(io::Error::other("clipboard is held by another program"));
        }
        let t_open = t.elapsed();
        EmptyClipboard();
        let t_empty = t.elapsed();
        let ok = !SetClipboardData(CF_DIB, mem).is_null();
        let err = io::Error::last_os_error();
        let t_set = t.elapsed();
        CloseClipboard();
        crate::util::trace(format!("clipboard: open {t_open:.1?} empty {:.1?} set {:.1?} close {:.1?}", t_empty - t_open, t_set - t_empty, t.elapsed() - t_set));
        if !ok {
            GlobalFree(mem);
            return Err(err);
        }
        Ok(GetClipboardSequenceNumber())
    }
}

pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

