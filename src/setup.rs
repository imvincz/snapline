//! The setup window: what a downloaded snapline.exe shows when it's opened.
//! One button installs (or updates) Snapline for this user; see install.rs.

use crate::{
    icon,
    icons::fill_round,
    install,
    overlay::force_foreground,
    settings_ui::{ACCENT, ACCENT_HOT, BAD, BG, BUTTON, BUTTON_HOT, DIM, FAINT, INK, OK, scale, text},
    surface::{Rect, Surface},
    util::{log, monitor_at, ui_font, wide, x_of, y_of},
};
use std::{io, path::PathBuf, process::Command, ptr::null_mut};
use tiny_skia::PixmapMut;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
        LibraryLoader::GetModuleHandleW,
    },
    UI::{
        Controls::WM_MOUSELEAVE,
        HiDpi::{AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};

const CLASS: &str = "SnaplineSetup";
const STYLE: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
/// The install thread's result: lparam is a Box<io::Result<PathBuf>>.
const WM_APP_INSTALLED: u32 = WM_APP + 1;
/// Client size and padding at 96 dpi.
const WIDTH: i32 = 460;
const HEIGHT: i32 = 318;
const PAD: i32 = 28;
const ICON: i32 = 56;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Primary,
    Secondary,
}

enum State {
    Ready,
    Working,
    Done,
    Failed(String),
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        Fonts { title: ui_font(scale(26, dpi), true), body: ui_font(scale(14, dpi), false), small: ui_font(scale(13, dpi), false) }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.title as _);
            DeleteObject(self.body as _);
            DeleteObject(self.small as _);
        }
    }
}

struct Setup {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    icon: HICON,
    canvas: Option<Surface>,
    state: State,
    /// What's installed now: None, or its version ("" if too old to say).
    installed: Option<String>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    tracking: bool,
}

/// Show the setup window until it's closed. Returns the exit code.
pub fn run() -> i32 {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let instance = GetModuleHandleW(null_mut());
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hIcon: icon::make(GetSystemMetrics(SM_CXICON)),
            hIconSm: icon::make(GetSystemMetrics(SM_CXSMICON)),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let mut p = POINT::default();
        GetCursorPos(&mut p);
        let mon = monitor_at(p.x, p.y);
        let (cw, ch) = (scale(WIDTH, mon.dpi), scale(HEIGHT, mon.dpi));
        let mut r = RECT { left: 0, top: 0, right: cw, bottom: ch };
        AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, mon.dpi);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let x = mon.work.x + (mon.work.w - ww).max(0) / 2;
        let y = mon.work.y + (mon.work.h - wh).max(0) / 2;
        let title = wide("Snapline setup");
        let hwnd = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), STYLE, x, y, ww, wh, null_mut(), null_mut(), instance, null_mut());
        if hwnd.is_null() {
            log(format!("setup window: {}", io::Error::last_os_error()));
            return 1;
        }
        let ui = Box::new(Setup {
            hwnd,
            dpi: mon.dpi,
            fonts: Fonts::new(mon.dpi),
            icon: icon::make(scale(ICON, mon.dpi)),
            canvas: None,
            state: State::Ready,
            installed: install::installed_version(),
            hover: None,
            pressed: None,
            tracking: false,
        });
        let on: i32 = 1;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &on as *const _ as _, 4);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ui) as isize);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        force_foreground(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    0
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Setup;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    if msg == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            return DefWindowProcW(hwnd, msg, w, l);
        }
    }
    match unsafe { (*ptr).handle(msg, w, l) } {
        Some(r) => r,
        None => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

impl Setup {
    fn k(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn client(&self) -> (i32, i32) {
        (self.k(WIDTH), self.k(HEIGHT))
    }

    /// (label, enabled) of the secondary and primary buttons.
    fn buttons(&self) -> [(&'static str, bool); 2] {
        let mine = env!("CARGO_PKG_VERSION");
        match &self.state {
            State::Ready => {
                let install = match self.installed.as_deref() {
                    None => "Install",
                    Some(v) if v == mine => "Reinstall",
                    Some(_) => "Update",
                };
                [("Cancel", true), (install, true)]
            }
            State::Working => [("Cancel", false), ("Installing…", false)],
            State::Done => [("Settings", true), ("Done", true)],
            State::Failed(_) => [("Close", true), ("Try again", true)],
        }
    }

    fn button_rects(&self) -> [Rect; 2] {
        let (cw, ch) = self.client();
        let (h, pw, sw, gap) = (self.k(38), self.k(132), self.k(112), self.k(10));
        let y = ch - self.k(PAD) - h;
        let primary = Rect::new(cw - self.k(PAD) - pw, y, pw, h);
        [Rect::new(primary.x - gap - sw, y, sw, h), primary]
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let [s, p] = self.button_rects();
        let [(_, s_on), (_, p_on)] = self.buttons();
        if p_on && p.contains(x, y) {
            Some(Hit::Primary)
        } else if s_on && s.contains(x, y) {
            Some(Hit::Secondary)
        } else {
            None
        }
    }

    fn act(&mut self, hit: Hit) {
        match (&self.state, hit) {
            (State::Working, _) => {}
            (State::Ready | State::Failed(_), Hit::Primary) => self.start_install(),
            (State::Done, Hit::Secondary) => {
                if let Err(e) = Command::new(install::installed_exe()).arg("--settings").spawn() {
                    log(format!("opening settings: {e}"));
                }
                self.close();
            }
            _ => self.close(),
        }
    }

    fn close(&self) {
        unsafe { PostMessageW(self.hwnd, WM_CLOSE, 0, 0) };
    }

    fn start_install(&mut self) {
        self.state = State::Working;
        self.invalidate();
        let hwnd = self.hwnd as isize;
        std::thread::spawn(move || {
            let result = Box::new(install::install());
            if let Err(e) = &*result {
                log(format!("install failed: {e}"));
            }
            unsafe { PostMessageW(hwnd as HWND, WM_APP_INSTALLED, 0, Box::into_raw(result) as isize) };
        });
    }

    fn invalidate(&self) {
        unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
    }

    fn paint(&mut self) {
        let (cw, ch) = self.client();
        if self.canvas.as_ref().map(|c| (c.w, c.h)) != Some((cw, ch)) {
            self.canvas = Surface::new(cw, ch).inspect_err(|e| log(format!("setup canvas: {e}"))).ok();
        }
        let k = |v: i32| scale(v, self.dpi);
        let buttons = self.buttons();
        let rects = self.button_rects();
        let hits = [Hit::Secondary, Hit::Primary];
        let mine = env!("CARGO_PKG_VERSION");
        let version = match self.installed.as_deref() {
            _ if matches!(self.state, State::Done) => format!("Version {mine}"),
            None => format!("Version {mine}"),
            Some(v) if v == mine => format!("Version {mine}  ·  already installed"),
            // Versions before 0.5 didn't record theirs.
            Some("") => format!("Version {mine}  ·  an older version is installed"),
            Some(v) => format!("Version {mine}  ·  {v} is installed"),
        };
        let (status, status_color, detail): (String, _, &str) = match &self.state {
            State::Ready => (
                "Installs for you only. No admin rights needed.".into(),
                DIM,
                "Adds Snapline to the Start menu and starts it with Windows.",
            ),
            State::Working => ("Installing…".into(), DIM, ""),
            State::Done => (
                "Installed. Snapline is running in the tray.".into(),
                OK,
                "Snip with Win+Shift+S or Print Screen. It's in the Start menu too.",
            ),
            State::Failed(e) => (format!("Couldn't install: {e}"), BAD, "Details are in %LOCALAPPDATA%\\Snapline\\snapline.log"),
        };
        let (hover, pressed) = (self.hover, self.pressed);
        let Some(canvas) = self.canvas.as_mut() else { return };

        if let Some(mut pm) = PixmapMut::from_bytes(canvas.bytes_mut(), cw as u32, ch as u32) {
            pm.fill(tiny_skia::Color::from_rgba8(BG[2], BG[1], BG[0], 255));
            for ((r, (_, enabled)), hit) in rects.iter().zip(buttons).zip(hits) {
                let primary = hit == Hit::Primary;
                let hot = enabled && hover == Some(hit);
                let c = match (primary, hot) {
                    (true, true) => ACCENT_HOT,
                    (true, false) => ACCENT,
                    (false, true) => BUTTON_HOT,
                    (false, false) => BUTTON,
                };
                let r = if hot && pressed == Some(hit) { r.inflate(-1) } else { *r };
                fill_round(&mut pm, r, k(7) as f32, c);
            }
        }

        let dc = canvas.dc();
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            DrawIconEx(dc, k(PAD), k(PAD), self.icon, k(ICON), k(ICON), 0, null_mut(), DI_NORMAL);
        }
        let tx = k(PAD + ICON + 16);
        let tw = cw - tx - k(PAD);
        let fonts = &self.fonts;
        let left = DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS;
        text(dc, "Snapline", Rect::new(tx, k(PAD) - k(2), tw, k(34)), fonts.title, INK, left);
        text(dc, &version, Rect::new(tx, k(PAD + 32), tw, k(22)), fonts.small, DIM, left);

        let (x0, w) = (k(PAD), cw - 2 * k(PAD));
        let mut y = k(PAD + ICON + 22);
        for (line, font, color) in [
            ("Fast, reliable screenshots for Windows.", fonts.body, INK),
            ("Press Win+Shift+S or Print Screen and drag: it's on your clipboard.", fonts.small, DIM),
            ("Then draw, blur, copy or save it in a tiny editor.", fonts.small, DIM),
        ] {
            text(dc, line, Rect::new(x0, y, w, k(22)), font, color, left);
            y += k(22);
        }
        y += k(14);
        text(dc, &status, Rect::new(x0, y, w, k(22)), fonts.small, status_color, left);
        text(dc, detail, Rect::new(x0, y + k(20), w, k(22)), fonts.small, FAINT, left);

        for ((r, (label, enabled)), hit) in rects.iter().zip(buttons).zip(hits) {
            let color = if hit == Hit::Primary { [255, 255, 255] } else if enabled { INK } else { FAINT };
            text(dc, label, *r, fonts.body, color, DT_CENTER | DT_VCENTER);
        }

        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            BitBlt(hdc, 0, 0, cw, ch, dc, 0, 0, SRCCOPY);
            EndPaint(self.hwnd, &ps);
        }
    }

    fn handle(&mut self, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(1),
            WM_SETCURSOR if (l & 0xFFFF) as u32 == HTCLIENT => unsafe {
                let mut p = POINT::default();
                GetCursorPos(&mut p);
                ScreenToClient(self.hwnd, &mut p);
                let cursor = if self.hit(p.x, p.y).is_some() { IDC_HAND } else { IDC_ARROW };
                SetCursor(LoadCursorW(null_mut(), cursor));
                return Some(1);
            },
            WM_MOUSEMOVE => {
                let h = self.hit(x_of(l), y_of(l));
                if h != self.hover {
                    self.hover = h;
                    self.invalidate();
                }
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    self.tracking = unsafe { TrackMouseEvent(&mut tme) } != 0;
                }
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                if self.hover.take().is_some() {
                    self.invalidate();
                }
            }
            WM_LBUTTONDOWN => {
                self.pressed = self.hit(x_of(l), y_of(l));
                if self.pressed.is_some() {
                    unsafe { SetCapture(self.hwnd) };
                    self.invalidate();
                }
            }
            WM_LBUTTONUP => {
                if let Some(p) = self.pressed.take() {
                    unsafe { ReleaseCapture() };
                    if self.hit(x_of(l), y_of(l)) == Some(p) {
                        self.act(p);
                    }
                    self.invalidate();
                }
            }
            WM_KEYDOWN if w as u16 == VK_RETURN => self.act(Hit::Primary),
            WM_KEYDOWN if w as u16 == VK_ESCAPE && !matches!(self.state, State::Working) => self.close(),
            // Installing stops and replaces the running copy: let it finish.
            WM_CLOSE if matches!(self.state, State::Working) => {}
            WM_APP_INSTALLED => {
                let result = unsafe { Box::from_raw(l as *mut io::Result<PathBuf>) };
                self.state = match *result {
                    Ok(_) => {
                        self.installed = Some(env!("CARGO_PKG_VERSION").into());
                        State::Done
                    }
                    Err(e) => State::Failed(e.to_string()),
                };
                self.hover = None;
                self.invalidate();
                force_foreground(self.hwnd);
            }
            WM_DPICHANGED => unsafe {
                let s = &*(l as *const RECT);
                self.dpi = (w >> 16) as u32 & 0xFFFF;
                self.fonts = Fonts::new(self.dpi);
                DestroyIcon(self.icon);
                self.icon = icon::make(self.k(ICON));
                SetWindowPos(self.hwnd, null_mut(), s.left, s.top, s.right - s.left, s.bottom - s.top, SWP_NOZORDER | SWP_NOACTIVATE);
                self.invalidate();
            },
            WM_DESTROY => unsafe {
                DestroyIcon(self.icon);
                return None;
            },
            _ => return None,
        }
        Some(0)
    }
}
