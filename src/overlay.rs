//! The frozen-screen selection overlay: one topmost popup over the whole
//! virtual desktop showing the captured pixels 1:1, dimmed outside the
//! selection. Painting only touches what changed between mouse moves.

use crate::{
    capture::Renderer,
    hook,
    surface::{Rect, Surface},
    util::{rgb, ui_font, wide, x_of, y_of},
};
use std::{io, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub const CLASS: &str = "SnaplineOverlay";
const BORDER: i32 = 2;

pub enum Reply {
    Default,
    Result(LRESULT),
    Finish(Rect),
    Cancel,
}

pub struct Overlay {
    /// The window in use for the current snip (one of the two below).
    pub hwnd: HWND,
    /// GDI-painted window, for the CPU fallback path.
    gdi_hwnd: HWND,
    /// Swap-chain window (no redirection bitmap), drawn by the capture thread.
    gpu_hwnd: HWND,
    /// The current snip is drawn by the GPU renderer.
    pub gpu: bool,
    pub renderer: Option<Renderer>,
    /// Virtual desktop rect the surfaces and the window cover.
    pub desk: Rect,
    pub orig: Option<Surface>,
    pub dim: Option<Surface>,
    pub active: bool,
    anchor: Option<(i32, i32)>,
    cur: (i32, i32),
    font: HFONT,
    font_dpi: u32,
    label: (i32, i32),
    white: HBRUSH,
    label_bg: HBRUSH,
}

impl Default for Overlay {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlay {
    pub fn new() -> Self {
        unsafe {
            Self {
                hwnd: null_mut(),
                gdi_hwnd: null_mut(),
                gpu_hwnd: null_mut(),
                gpu: false,
                renderer: None,
                desk: Rect::default(),
                orig: None,
                dim: None,
                active: false,
                anchor: None,
                cur: (0, 0),
                font: null_mut(),
                font_dpi: 0,
                label: (0, 0),
                white: CreateSolidBrush(rgb(255, 255, 255)),
                label_bg: CreateSolidBrush(rgb(24, 24, 27)),
            }
        }
    }

    pub fn create(&mut self, instance: HINSTANCE) {
        let class = wide(CLASS);
        let make = |ex| unsafe {
            let h = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | ex,
                class.as_ptr(),
                wide("Snapline").as_ptr(),
                WS_POPUP,
                0, 0, 1, 1,
                null_mut(), null_mut(), instance, null_mut(),
            );
            let on: i32 = 1;
            DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED as u32, &on as *const _ as _, 4);
            h
        };
        self.gdi_hwnd = make(0);
        self.gpu_hwnd = make(WS_EX_NOREDIRECTIONBITMAP);
        self.hwnd = self.gdi_hwnd;
    }

    pub fn owns(&self, h: HWND) -> bool {
        !h.is_null() && (h == self.gdi_hwnd || h == self.gpu_hwnd)
    }

    /// Size the label for this DPI (fixed width, fits the widest text).
    fn measure(&mut self, hwnd: HWND) {
        unsafe {
            let dpi = GetDpiForWindow(hwnd).max(96);
            if dpi == self.font_dpi {
                return;
            }
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            self.font = ui_font((13 * dpi / 96) as i32, true);
            self.font_dpi = dpi;
            let dc = CreateCompatibleDC(null_mut());
            let old = SelectObject(dc, self.font);
            let sample = wide("00000 × 00000");
            let mut sz = SIZE::default();
            GetTextExtentPoint32W(dc, sample.as_ptr(), sample.len() as i32 - 1, &mut sz);
            SelectObject(dc, old);
            DeleteDC(dc);
            let pad = (8 * dpi / 96) as i32;
            self.label = (sz.cx + 2 * pad, sz.cy + pad);
        }
    }

    fn gap(&self) -> i32 {
        (6 * self.font_dpi / 96) as i32
    }

    /// GPU path: put the swap-chain window over `desk` (it has no content
    /// yet, so it is see-through), let `present` draw the first frame into
    /// it, then take focus. On error the window is hidden again.
    pub fn show_gpu(
        &mut self,
        desk: Rect,
        present: impl FnOnce(HWND, (i32, i32), i32, f32) -> Result<(), String>,
    ) -> Result<(), String> {
        let h = self.gpu_hwnd;
        self.desk = desk;
        self.anchor = None;
        self.measure(h);
        unsafe {
            SetWindowPos(h, HWND_TOPMOST, desk.x, desk.y, desk.w, desk.h, SWP_NOACTIVATE | SWP_NOREDRAW);
            ShowWindow(h, SW_SHOWNA);
        }
        // GDI's -height and DirectWrite's size are both the em size in pixels.
        let font_px = (13 * self.font_dpi / 96) as f32;
        if let Err(e) = present(h, self.label, self.gap(), font_px) {
            unsafe { ShowWindow(h, SW_HIDE) };
            return Err(e);
        }
        self.hwnd = h;
        self.gpu = true;
        self.active = true;
        hook::set_overlay_active(true);
        force_foreground(h);
        Ok(())
    }

    /// Make sure both buffers match `desk`. Reuses them across snips, so only
    /// the first snip (or one after a resolution change) pays for allocation.
    pub fn prepare(&mut self, desk: Rect) -> io::Result<()> {
        if self.orig.as_ref().map(|s| (s.w, s.h)) != Some((desk.w, desk.h)) {
            self.orig = None;
            self.dim = None;
            self.orig = Some(Surface::new(desk.w, desk.h)?);
            self.dim = Some(Surface::new(desk.w, desk.h)?);
        }
        self.desk = desk;
        Ok(())
    }

    /// A hung capture thread may still write into these; never free them.
    pub fn abandon_surfaces(&mut self) {
        std::mem::forget(self.orig.take());
        std::mem::forget(self.dim.take());
    }

    /// CPU path: paint the captured surfaces into the GDI window and show it.
    pub fn show(&mut self) {
        let d = self.desk;
        self.anchor = None;
        self.hwnd = self.gdi_hwnd;
        self.gpu = false;
        self.measure(self.hwnd);
        unsafe {
            let t = std::time::Instant::now();
            SetWindowPos(self.hwnd, HWND_TOPMOST, d.x, d.y, d.w, d.h, SWP_NOACTIVATE | SWP_NOREDRAW);
            let t1 = t.elapsed();
            // Paint while cloaked, then uncloak: the first composed frame is
            // already the frozen screen, never a flash of stale content.
            let on: i32 = 1;
            let off: i32 = 0;
            DwmSetWindowAttribute(self.hwnd, DWMWA_CLOAK as u32, &on as *const _ as _, 4);
            // Show without activating: activation makes Windows wait for the
            // previous foreground app to respond. Take focus once visible.
            ShowWindow(self.hwnd, SW_SHOWNA);
            let t2 = t.elapsed();
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
            UpdateWindow(self.hwnd);
            let t3 = t.elapsed();
            DwmSetWindowAttribute(self.hwnd, DWMWA_CLOAK as u32, &off as *const _ as _, 4);
            let t4 = t.elapsed();
            self.active = true;
            hook::set_overlay_active(true);
            force_foreground(self.hwnd);
            crate::util::trace(format!("show: pos {t1:.1?} show {:.1?} paint {:.1?} uncloak {:.1?} fg {:.1?}", t2 - t1, t3 - t2, t4 - t3, t.elapsed() - t4));
        }
    }

    /// Stop reacting to deactivation/Esc (the editor is about to take focus).
    pub fn disarm(&mut self) {
        self.active = false;
        self.anchor = None;
        hook::set_overlay_active(false);
    }

    pub fn hide(&mut self) {
        self.active = false;
        self.anchor = None;
        hook::set_overlay_active(false);
        unsafe {
            ReleaseCapture();
            ShowWindow(self.hwnd, SW_HIDE);
        }
        if self.gpu
            && let Some(r) = &self.renderer
        {
            r.release();
        }
    }

    fn selection(&self) -> Option<Rect> {
        self.anchor.map(|a| Rect::spanning(a, self.cur)).filter(|r| !r.is_empty())
    }

    fn clamp(&self, l: LPARAM) -> (i32, i32) {
        (x_of(l).clamp(0, self.desk.w), y_of(l).clamp(0, self.desk.h))
    }

    fn label_rect(&self, s: Rect) -> Rect {
        label_rect(s, self.desk.w, self.label, self.gap())
    }

    fn invalidate_change(&self, old: Option<Rect>, new: Option<Rect>) {
        if self.gpu {
            if let Some(r) = &self.renderer {
                r.render(self.selection());
            }
            return;
        }
        unsafe {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            let add = |r: Rect, mode| {
                let t = CreateRectRgn(r.x, r.y, r.right(), r.bottom());
                CombineRgn(rgn, rgn, t, mode);
                DeleteObject(t);
            };
            match (old, new) {
                (Some(a), Some(b)) => {
                    add(a, RGN_OR);
                    add(b, RGN_XOR);
                }
                (Some(a), None) | (None, Some(a)) => add(a, RGN_OR),
                (None, None) => {}
            }
            for r in [old, new].into_iter().flatten() {
                for side in ring(r) {
                    add(side, RGN_OR);
                }
                add(self.label_rect(r), RGN_OR);
            }
            InvalidateRgn(self.hwnd, rgn, 0);
            DeleteObject(rgn);
        }
    }

    fn paint(&self, hdc: HDC, rc: RECT) {
        let (Some(orig), Some(dim)) = (&self.orig, &self.dim) else { return };
        let sel = self.selection();
        let rc = Rect::from_win(rc);
        unsafe {
            let saved = SaveDC(hdc);
            if let Some(s) = sel {
                let l = self.label_rect(s);
                ExcludeClipRect(hdc, s.x, s.y, s.right(), s.bottom());
                ExcludeClipRect(hdc, l.x, l.y, l.right(), l.bottom());
            }
            BitBlt(hdc, rc.x, rc.y, rc.w, rc.h, dim.dc(), rc.x, rc.y, SRCCOPY);
            RestoreDC(hdc, saved);
            let Some(s) = sel else { return };
            if let Some(i) = s.intersect(rc) {
                BitBlt(hdc, i.x, i.y, i.w, i.h, orig.dc(), i.x, i.y, SRCCOPY);
            }
            for side in ring(s) {
                FillRect(hdc, &side.win(), self.white);
            }
            let l = self.label_rect(s);
            FillRect(hdc, &l.win(), self.label_bg);
            let old = SelectObject(hdc, self.font);
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, rgb(255, 255, 255));
            let text = wide(&format!("{} × {}", s.w, s.h));
            let mut r = l.win();
            DrawTextW(hdc, text.as_ptr(), -1, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(hdc, old);
        }
    }

    pub fn handle(&mut self, msg: u32, w: WPARAM, l: LPARAM) -> Reply {
        match msg {
            WM_PAINT => unsafe {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(self.hwnd, &mut ps);
                if !self.gpu {
                    self.paint(hdc, ps.rcPaint);
                }
                EndPaint(self.hwnd, &ps);
                Reply::Result(0)
            },
            WM_ERASEBKGND => Reply::Result(1),
            WM_SETCURSOR => unsafe {
                SetCursor(LoadCursorW(null_mut(), IDC_CROSS));
                Reply::Result(1)
            },
            WM_LBUTTONDOWN => {
                let p = self.clamp(l);
                let old = self.selection();
                self.anchor = Some(p);
                self.cur = p;
                unsafe { SetCapture(self.hwnd) };
                self.invalidate_change(old, None);
                Reply::Result(0)
            }
            WM_MOUSEMOVE if self.anchor.is_some() => {
                let old = self.selection();
                self.cur = self.clamp(l);
                self.invalidate_change(old, self.selection());
                Reply::Result(0)
            }
            WM_LBUTTONUP if self.anchor.is_some() => {
                self.cur = self.clamp(l);
                let sel = self.selection();
                if let Some(s) = sel.filter(|s| s.w >= 2 && s.h >= 2) {
                    return Reply::Finish(s);
                }
                // A click without a drag: keep waiting for a real selection.
                self.anchor = None;
                unsafe { ReleaseCapture() };
                self.invalidate_change(sel, None);
                Reply::Result(0)
            }
            WM_CAPTURECHANGED if self.anchor.is_some() => {
                let old = self.selection();
                self.anchor = None;
                self.invalidate_change(old, None);
                Reply::Result(0)
            }
            WM_RBUTTONUP => Reply::Cancel,
            WM_KEYDOWN if w == VK_ESCAPE as usize => Reply::Cancel,
            WM_KEYDOWN if w == VK_RETURN as usize => {
                // Enter: the whole monitor under the cursor.
                let mut p = POINT::default();
                unsafe { GetCursorPos(&mut p) };
                let m = crate::util::monitor_at(p.x, p.y).rect.offset(-self.desk.x, -self.desk.y);
                Rect::new(0, 0, self.desk.w, self.desk.h).intersect(m).map_or(Reply::Result(0), Reply::Finish)
            }
            WM_ACTIVATE if (w & 0xFFFF) as u32 == WA_INACTIVE && self.active => Reply::Cancel,
            WM_DISPLAYCHANGE if self.active => Reply::Cancel,
            // Spans monitors; never let a DPI change resize the frozen frame.
            WM_DPICHANGED => Reply::Result(0),
            _ => Reply::Default,
        }
    }
}

/// Where the size label goes: above the selection, or inside it at the top
/// edge of the screen. `desk_w` is the overlay width.
pub fn label_rect(s: Rect, desk_w: i32, (w, h): (i32, i32), gap: i32) -> Rect {
    let (mut x, mut y) = (s.x, s.y - h - gap);
    if y < 0 {
        (x, y) = (s.x + gap, s.y + gap);
    }
    Rect::new(x.clamp(0, (desk_w - w).max(0)), y, w, h)
}

/// The selection border, drawn just inside the selection.
pub fn ring(r: Rect) -> [Rect; 4] {
    let b = BORDER.min(r.w).min(r.h);
    [
        Rect::new(r.x, r.y, r.w, b),
        Rect::new(r.x, r.bottom() - b, r.w, b),
        Rect::new(r.x, r.y, b, r.h),
        Rect::new(r.right() - b, r.y, b, r.h),
    ]
}

/// Background processes may not take the foreground; synthesizing an input
/// event first is the documented-in-practice way (PowerToys does the same).
pub fn force_foreground(hwnd: HWND) {
    unsafe {
        if SetForegroundWindow(hwnd) != 0 && GetForegroundWindow() == hwnd {
            return;
        }
        let input = INPUT { r#type: INPUT_MOUSE, Anonymous: std::mem::zeroed() };
        SendInput(1, &input, size_of::<INPUT>() as i32);
        SetForegroundWindow(hwnd);
    }
}
