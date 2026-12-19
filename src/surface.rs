use std::{io, mem::size_of, ptr::null_mut, slice};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    /// The virtual desktop in physical pixels (the process is per-monitor DPI aware).
    pub fn desktop() -> Self {
        unsafe {
            Self::new(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        }
    }
    /// The rectangle spanned by two drag points (end-exclusive).
    pub fn spanning(a: (i32, i32), b: (i32, i32)) -> Self {
        Self::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
    }
    pub fn from_win(r: RECT) -> Self {
        Self::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
    }
    pub fn win(self) -> RECT {
        RECT { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
    pub fn right(self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(self) -> i32 {
        self.y + self.h
    }
    pub fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn offset(self, dx: i32, dy: i32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    pub fn inflate(self, n: i32) -> Self {
        Self::new(self.x - n, self.y - n, self.w + 2 * n, self.h + 2 * n)
    }
    pub fn contains(self, x: i32, y: i32) -> bool {
        (self.x..self.right()).contains(&x) && (self.y..self.bottom()).contains(&y)
    }
    pub fn intersect(self, o: Rect) -> Option<Rect> {
        let (l, t) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = (self.right().min(o.right()), self.bottom().min(o.bottom()));
        (r > l && b > t).then(|| Rect::new(l, t, r - l, b - t))
    }
    pub fn area(self) -> i64 {
        if self.is_empty() { 0 } else { i64::from(self.w) * i64::from(self.h) }
    }
    fn bytes(self) -> io::Result<usize> {
        // 32 bpp; GDI caps a DIB section well below 4 GiB.
        if self.is_empty() || self.area() > i64::from(i32::MAX) / 4 {
            return Err(io::Error::other(format!("invalid bitmap size {}x{}", self.w, self.h)));
        }
        Ok(self.area() as usize * 4)
    }
}

/// Top-down 32 bpp BITMAPINFO for a w x h image.
pub fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// An owned BGRA pixel buffer (alpha always 255), row stride = w.
#[derive(Clone)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Image {
    pub fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.px)
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(&mut self.px)
    }
}

/// A top-down BGRA DIB section selected into its own memory DC, so the same
/// pixels can be written by the CPU and blitted by GDI without copies.
pub struct Surface {
    pub w: i32,
    pub h: i32,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    len: usize,
}

impl Surface {
    pub fn new(w: i32, h: i32) -> io::Result<Self> {
        let bytes = Rect::new(0, 0, w, h).bytes()?;
        let info = bitmap_info(w, h);
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let old = if bitmap.is_null() { null_mut() } else { SelectObject(dc, bitmap) };
            if old.is_null() || bits.is_null() {
                let err = io::Error::other(format!("CreateDIBSection {w}x{h} failed: {}", io::Error::last_os_error()));
                DeleteDC(dc);
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                return Err(err);
            }
            Ok(Self { w, h, dc, bitmap, old, bits: bits.cast(), len: bytes / 4 })
        }
    }

    pub fn dc(&self) -> HDC {
        self.dc
    }
    pub fn stride(&self) -> usize {
        self.w as usize * 4
    }
    pub fn bits_addr(&self) -> usize {
        self.bits as usize
    }
    /// Pixels as u32 BGRA. Flushes pending GDI drawing first.
    pub fn px(&self) -> &[u32] {
        unsafe {
            GdiFlush();
            slice::from_raw_parts(self.bits, self.len)
        }
    }
    pub fn px_mut(&mut self) -> &mut [u32] {
        unsafe {
            GdiFlush();
            slice::from_raw_parts_mut(self.bits, self.len)
        }
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(self.px_mut())
    }

    /// GDI screen copy of the screen rect `src` (virtual coords) to (dx, dy).
    pub fn blit_from_screen(&mut self, dx: i32, dy: i32, src: Rect) -> io::Result<()> {
        unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return Err(io::Error::last_os_error());
            }
            let ok = BitBlt(self.dc, dx, dy, src.w, src.h, screen, src.x, src.y, SRCCOPY | CAPTUREBLT);
            let result = if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
            GdiFlush();
            ReleaseDC(null_mut(), screen);
            result
        }
    }

    /// Copy `r` (surface coords) into a new image with alpha forced opaque.
    pub fn crop(&self, r: Rect) -> Image {
        let px = self.px();
        let mut out = Vec::with_capacity(r.area() as usize);
        for y in r.y..r.bottom() {
            let row = y as usize * self.w as usize;
            out.extend(px[row + r.x as usize..row + r.right() as usize].iter().map(|p| p | 0xFF00_0000));
        }
        Image { w: r.w, h: r.h, px: out }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
