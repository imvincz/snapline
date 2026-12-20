//! The settings window (tray > Settings, or `snapline --settings`).
//!
//! Custom-drawn like the editor: tiny-skia shapes and GDI text go into one
//! off-screen bitmap that is blitted in one go, so it never flickers. The
//! layout is a display list rebuilt whenever what it shows changes.

use crate::{
    app::{WM_APP_HOTKEYS_CHANGED, WM_APP_RECORDED, WM_APP_UPDATE_NOW},
    hook,
    icons::{self, Icon, fill_circle, fill_round, stroke_round},
    install,
    overlay::force_foreground,
    settings::{self, Hotkey},
    surface::{Rect, Surface},
    update::{self, Status},
    util::{log, monitor_at, rgb, ui_font, wide, wide_len, x_of, y_of},
};
use std::{
    path::{Path, PathBuf},
    ptr::null_mut,
};
use tiny_skia::PixmapMut;
use windows::{
    Win32::{
        Foundation::HWND as WinHwnd,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
        UI::Shell::{
            FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
            SIGDN_FILESYSPATH,
        },
    },
    core::PCWSTR,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    UI::{
        Controls::WM_MOUSELEAVE,
        HiDpi::AdjustWindowRectExForDpi,
        Input::KeyboardAndMouse::*,
        Shell::ShellExecuteW,
        WindowsAndMessaging::*,
    },
};

pub const CLASS: &str = "SnaplineSettings";
/// Rebuild: something shown here changed elsewhere (e.g. update status).
const WM_APP_REFRESH: u32 = WM_APP + 30;
const STYLE: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
/// Client width and side padding at 96 dpi.
const WIDTH: i32 = 460;
const PAD: i32 = 24;

pub(crate) const BG: [u8; 3] = [24, 24, 26];
const CARD: [u8; 3] = [36, 36, 40];
const CARD_HOT: [u8; 3] = [44, 44, 49];
pub(crate) const BUTTON: [u8; 3] = [48, 48, 54];
pub(crate) const BUTTON_HOT: [u8; 3] = [60, 60, 67];
const CAP: [u8; 3] = [58, 58, 65];
const CAP_EDGE: [u8; 3] = [78, 78, 86];
pub(crate) const INK: [u8; 3] = [236, 236, 240];
pub(crate) const DIM: [u8; 3] = [150, 150, 158];
pub(crate) const FAINT: [u8; 3] = [112, 112, 120];
pub(crate) const ACCENT: [u8; 3] = [10, 132, 255];
pub(crate) const ACCENT_HOT: [u8; 3] = [52, 156, 255];
pub(crate) const OK: [u8; 3] = [110, 220, 140];
pub(crate) const BAD: [u8; 3] = [255, 120, 110];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Opt {
    AutoSave,
    Autostart,
    AutoUpdate,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Remove(usize),
    Add,
    Reset,
    ChangeDir,
    OpenDir,
    Toggle(Opt),
    Update,
}

#[derive(Clone, Copy)]
enum Font {
    Body,
    Small,
}

enum Draw {
    Header(&'static str),
    /// A shortcut row: keycaps and a remove button.
    Shortcut(Hotkey),
    Remove,
    Recording,
    Button { label: &'static str, primary: bool, enabled: bool },
    Link(&'static str),
    Text { text: String, color: [u8; 3], font: Font },
    Folder(String),
    Toggle(bool),
}

struct Item {
    rect: Rect,
    draw: Draw,
    hit: Option<Hit>,
}

struct Fonts {
    body: HFONT,
    small: HFONT,
    strong: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        Fonts { body: ui_font(scale(14, dpi), false), small: ui_font(scale(12, dpi), false), strong: ui_font(scale(12, dpi), true) }
    }
    fn get(&self, f: Font) -> HFONT {
        match f {
            Font::Body => self.body,
            Font::Small => self.small,
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.body as _);
            DeleteObject(self.small as _);
            DeleteObject(self.strong as _);
        }
    }
}

pub struct SettingsUi {
    hwnd: HWND,
    app: HWND,
    dpi: u32,
    fonts: Fonts,
    cw: i32,
    ch: i32,
    items: Vec<Item>,
    canvas: Option<Surface>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    tracking: bool,
    recording: bool,
    error: Option<String>,
}

pub(crate) fn scale(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

pub fn register(instance: HINSTANCE, icon: HICON) {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(proc),
        hInstance: instance,
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
}

fn find() -> HWND {
    let class = wide(CLASS);
    unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) }
}

pub fn is_open() -> bool {
    !find().is_null()
}

/// Ask an open settings window to redraw what it shows. Any thread.
pub fn refresh() {
    let h = find();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_APP_REFRESH, 0, 0) };
    }
}

/// Open the settings window, or bring the open one to the front.
pub fn open(app: HWND, instance: HINSTANCE, icons: (HICON, HICON)) {
    let existing = find();
    if !existing.is_null() {
        unsafe { ShowWindow(existing, SW_RESTORE) };
        force_foreground(existing);
        return;
    }
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) };
    let mon = monitor_at(p.x, p.y);
    let mut ui = Box::new(SettingsUi {
        hwnd: null_mut(),
        app,
        dpi: mon.dpi,
        fonts: Fonts::new(mon.dpi),
        cw: scale(WIDTH, mon.dpi),
        ch: 0,
        items: Vec::new(),
        canvas: None,
        hover: None,
        pressed: None,
        tracking: false,
        recording: false,
        error: None,
    });
    let (items, ch) = ui.build();
    ui.items = items;
    ui.ch = ch;
    let mut r = RECT { left: 0, top: 0, right: ui.cw, bottom: ui.ch };
    unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, mon.dpi) };
    let (ww, wh) = (r.right - r.left, r.bottom - r.top);
    let work = mon.work;
    let x = work.x + (work.w - ww).max(0) / 2;
    let y = work.y + (work.h - wh).max(0) / 2;
    let (class, title) = (wide(CLASS), wide("Snapline settings"));
    let hwnd = unsafe {
        CreateWindowExW(0, class.as_ptr(), title.as_ptr(), STYLE, x, y, ww, wh, null_mut(), null_mut(), instance, null_mut())
    };
    if hwnd.is_null() {
        log(format!("settings window: {}", std::io::Error::last_os_error()));
        return;
    }
    ui.hwnd = hwnd;
    unsafe {
        let on: i32 = 1;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &on as *const _ as _, 4);
        DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED as u32, &on as *const _ as _, 4);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icons.0 as isize);
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icons.1 as isize);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ui) as isize);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
    }
    force_foreground(hwnd);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut SettingsUi;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    if msg == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            return DefWindowProcW(hwnd, msg, w, l);
        }
    }
    match unsafe { (*ptr).handle(msg, w, l) } {
        Some(r) => r,
        None => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

impl SettingsUi {
    /// Lay everything out top to bottom; returns the items and the height.
    fn build(&self) -> (Vec<Item>, i32) {
        let k = |v: i32| scale(v, self.dpi);
        let cfg = settings::get();
        let (x0, w) = (k(PAD), self.cw - 2 * k(PAD));
        let mut out = Vec::new();
        let mut y = k(20);

        out.push(item(Rect::new(x0, y, w, k(18)), Draw::Header("SHORTCUTS"), None));
        y += k(28);
        for (i, hk) in cfg.hotkeys.iter().enumerate() {
            out.push(item(Rect::new(x0, y, w, k(44)), Draw::Shortcut(*hk), None));
            out.push(item(Rect::new(x0 + w - k(40), y + k(8), k(28), k(28)), Draw::Remove, Some(Hit::Remove(i))));
            y += k(50);
        }
        if cfg.hotkeys.is_empty() {
            let text = "No shortcuts: click the tray icon to snip".to_owned();
            out.push(item(Rect::new(x0, y, w, k(30)), Draw::Text { text, color: DIM, font: Font::Body }, None));
            y += k(36);
        }
        if self.recording {
            out.push(item(Rect::new(x0, y, w, k(44)), Draw::Recording, None));
            y += k(50);
        } else {
            out.push(item(Rect::new(x0, y, k(150), k(34)), Draw::Button { label: "+  Add shortcut", primary: false, enabled: true }, Some(Hit::Add)));
            if cfg.hotkeys != settings::default_hotkeys() {
                out.push(item(Rect::new(x0 + w - k(140), y, k(140), k(34)), Draw::Link("Reset to defaults"), Some(Hit::Reset)));
            }
            y += k(40);
        }
        if let Some(e) = &self.error {
            out.push(item(Rect::new(x0, y, w, k(20)), Draw::Text { text: e.clone(), color: BAD, font: Font::Small }, None));
            y += k(24);
        }

        y += k(18);
        out.push(item(Rect::new(x0, y, w, k(18)), Draw::Header("SAVE SCREENSHOTS TO"), None));
        y += k(28);
        let dir = settings::save_dir();
        out.push(item(Rect::new(x0, y, w, k(40)), Draw::Folder(dir.display().to_string()), Some(Hit::ChangeDir)));
        y += k(48);
        out.push(item(Rect::new(x0, y, k(140), k(32)), Draw::Button { label: "Change folder…", primary: false, enabled: true }, Some(Hit::ChangeDir)));
        out.push(item(Rect::new(x0 + k(148), y, k(120), k(32)), Draw::Button { label: "Open folder", primary: false, enabled: true }, Some(Hit::OpenDir)));
        y += k(42);
        // A whole row toggles, not just the switch.
        let toggle = |y: i32, label: &str, opt: Opt, on: bool| {
            let text = Draw::Text { text: label.to_owned(), color: INK, font: Font::Body };
            [
                Item { rect: Rect::new(x0, y, w, k(38)), draw: text, hit: Some(Hit::Toggle(opt)) },
                Item { rect: Rect::new(x0 + w - k(40), y + k(9), k(40), k(20)), draw: Draw::Toggle(on), hit: Some(Hit::Toggle(opt)) },
            ]
        };
        out.extend(toggle(y, "Auto-save every snip", Opt::AutoSave, cfg.auto_save));
        y += k(38);

        y += k(18);
        out.push(item(Rect::new(x0, y, w, k(18)), Draw::Header("GENERAL"), None));
        y += k(24);
        out.extend(toggle(y, "Start with Windows", Opt::Autostart, install::autostart_enabled()));
        y += k(38);
        out.extend(toggle(y, "Update automatically", Opt::AutoUpdate, cfg.auto_update));
        y += k(38);
        y += k(8);

        let installed = update::is_installed_copy();
        let (status, color, label, primary, enabled) = match update::status() {
            _ if !installed => ("Only the installed copy updates itself", FAINT, "Check for updates", false, false),
            Status::Checking => ("Checking for updates…", DIM, "Checking…", false, false),
            Status::Latest => ("You're on the latest version", OK, "Check for updates", false, true),
            Status::Failed => ("Couldn't reach GitHub. Try again later", BAD, "Check for updates", false, true),
            Status::Ready => ("A new version is ready", OK, "Restart to update", true, true),
            Status::Waiting => ("Restarts when you close the editor", OK, "Restart to update", true, false),
            Status::Idle if cfg.auto_update => ("Checks for updates every 6 hours", FAINT, "Check for updates", false, true),
            Status::Idle => ("Automatic updates are off", FAINT, "Check for updates", false, true),
        };
        let version = concat!("Snapline ", env!("CARGO_PKG_VERSION")).to_owned();
        out.push(item(Rect::new(x0, y, w - k(170), k(22)), Draw::Text { text: version, color: INK, font: Font::Body }, None));
        out.push(item(Rect::new(x0, y + k(22), w - k(170), k(18)), Draw::Text { text: status.to_owned(), color, font: Font::Small }, None));
        out.push(item(Rect::new(x0 + w - k(160), y + k(4), k(160), k(34)), Draw::Button { label, primary, enabled }, enabled.then_some(Hit::Update)));
        y += k(44);

        (out, y + k(22))
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        self.items.iter().rev().find(|i| i.hit.is_some() && i.rect.contains(x, y)).and_then(|i| i.hit)
    }

    /// Rebuild the layout; grow or shrink the window to fit.
    fn relayout(&mut self) {
        let (items, ch) = self.build();
        self.items = items;
        if ch != self.ch {
            self.ch = ch;
            let mut r = RECT { left: 0, top: 0, right: self.cw, bottom: ch };
            unsafe {
                AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, self.dpi);
                SetWindowPos(self.hwnd, null_mut(), 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        self.hover = self.cursor_hit();
        unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
    }

    fn cursor_hit(&self) -> Option<Hit> {
        let mut p = POINT::default();
        unsafe {
            GetCursorPos(&mut p);
            ScreenToClient(self.hwnd, &mut p);
        }
        self.hit(p.x, p.y)
    }

    fn start_recording(&mut self) {
        self.recording = true;
        self.error = None;
        hook::set_recorder(Some(self.hwnd));
        self.relayout();
    }

    fn stop_recording(&mut self) {
        if self.recording {
            self.recording = false;
            hook::set_recorder(None);
            self.relayout();
        }
    }

    fn set_hotkeys(&mut self, keys: Vec<Hotkey>) {
        log(format!("shortcuts: {}", keys.iter().map(Hotkey::to_string).collect::<Vec<_>>().join(", ")));
        settings::update(|s| s.hotkeys = keys);
        unsafe { PostMessageW(self.app, WM_APP_HOTKEYS_CHANGED, 0, 0) };
    }

    fn recorded(&mut self, hk: Hotkey) {
        if !self.recording {
            return;
        }
        if hk == (Hotkey { mods: 0, vk: VK_ESCAPE }) {
            self.error = None;
            return self.stop_recording();
        }
        let mut keys = settings::with(|s| s.hotkeys.clone());
        self.error = if let Some(why) = hk.problem() {
            Some(format!("{} won't work. {why}.", hk.label()))
        } else if keys.contains(&hk) {
            Some(format!("{} is already a shortcut.", hk.label()))
        } else {
            keys.push(hk);
            self.set_hotkeys(keys);
            None
        };
        if self.error.is_some() {
            self.relayout(); // keep listening for another try
        } else {
            self.stop_recording();
        }
    }

    fn act(&mut self, hit: Hit) {
        match hit {
            Hit::Remove(i) => {
                let mut keys = settings::with(|s| s.hotkeys.clone());
                if i < keys.len() {
                    keys.remove(i);
                    self.set_hotkeys(keys);
                }
            }
            Hit::Add => return self.start_recording(),
            Hit::Reset => self.set_hotkeys(settings::default_hotkeys()),
            Hit::ChangeDir => {
                if let Some(dir) = pick_folder(self.hwnd, &settings::save_dir()) {
                    log(format!("screenshots now save to {}", dir.display()));
                    settings::update(|s| s.save_dir = Some(dir));
                }
            }
            Hit::OpenDir => open_folder(&settings::save_dir()),
            Hit::Toggle(Opt::AutoSave) => settings::update(|s| s.auto_save = !s.auto_save),
            Hit::Toggle(Opt::AutoUpdate) => settings::update(|s| s.auto_update = !s.auto_update),
            Hit::Toggle(Opt::Autostart) => {
                let exe = std::env::current_exe().ok();
                let on = install::autostart_enabled();
                if let Err(e) = install::set_autostart(if on { None } else { exe.as_deref() }) {
                    log(format!("autostart: {e}"));
                }
            }
            Hit::Update if update::status() == Status::Ready => unsafe {
                PostMessageW(self.app, WM_APP_UPDATE_NOW, 0, 0);
            },
            Hit::Update => update::check_in_background(self.app),
        }
        self.error = None;
        self.relayout();
    }

    fn paint(&mut self) {
        let k = |v: i32| scale(v, self.dpi) as f32;
        let (cw, ch) = (self.cw, self.ch);
        if self.canvas.as_ref().map(|c| (c.w, c.h)) != Some((cw, ch)) {
            self.canvas = Surface::new(cw, ch).inspect_err(|e| log(format!("settings canvas: {e}"))).ok();
        }
        let Some(canvas) = self.canvas.as_mut() else { return };
        let (hover, pressed) = (self.hover, self.pressed);
        let hot = |hit: Option<Hit>| hit.is_some() && hit == hover;

        // Shapes.
        if let Some(mut pm) = PixmapMut::from_bytes(canvas.bytes_mut(), cw as u32, ch as u32) {
            pm.fill(tiny_skia::Color::from_rgba8(BG[2], BG[1], BG[0], 255));
            for it in &self.items {
                let r = it.rect;
                let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
                match &it.draw {
                    Draw::Shortcut(_) => fill_round(&mut pm, r, k(8), CARD),
                    Draw::Folder(_) => fill_round(&mut pm, r, k(8), if hot(it.hit) { CARD_HOT } else { CARD }),
                    Draw::Recording => {
                        fill_round(&mut pm, r, k(8), [20, 38, 62]);
                        stroke_round(&mut pm, r, k(8), k(1).max(1.5), ACCENT);
                    }
                    Draw::Remove => {
                        if hot(it.hit) {
                            fill_circle(&mut pm, cx, cy, r.w as f32 / 2.0, BUTTON_HOT);
                        }
                        icons::draw(&mut pm, Icon::Cross, cx, cy, k(16), if hot(it.hit) { INK } else { DIM });
                    }
                    Draw::Button { primary, enabled, .. } => {
                        let down = pressed.is_some() && pressed == it.hit && hot(it.hit);
                        let c = match (primary, *enabled && hot(it.hit)) {
                            (true, true) => ACCENT_HOT,
                            (true, false) => ACCENT,
                            (false, true) => BUTTON_HOT,
                            (false, false) => BUTTON,
                        };
                        let r = if down { r.inflate(-1) } else { r };
                        fill_round(&mut pm, r, k(6), c);
                    }
                    Draw::Toggle(on) => {
                        let track = match (on, hot(it.hit)) {
                            (true, false) => ACCENT,
                            (true, true) => ACCENT_HOT,
                            (false, false) => [72, 72, 80],
                            (false, true) => [88, 88, 96],
                        };
                        fill_round(&mut pm, r, r.h as f32 / 2.0, track);
                        let rad = r.h as f32 / 2.0 - k(3);
                        let kx = if *on { r.right() as f32 - r.h as f32 / 2.0 } else { r.x as f32 + r.h as f32 / 2.0 };
                        fill_circle(&mut pm, kx, cy, rad, if *on { [255, 255, 255] } else { [210, 210, 214] });
                    }
                    _ => {}
                }
            }
        }

        // Text and keycaps (GDI, on top of the shapes).
        let dc = canvas.dc();
        unsafe { SetBkMode(dc, TRANSPARENT as i32) };
        let mut caps: Vec<(Rect, String)> = Vec::new();
        for it in &self.items {
            let r = it.rect;
            match &it.draw {
                Draw::Header(t) => text(dc, t, r, self.fonts.strong, FAINT, DT_LEFT | DT_VCENTER),
                Draw::Text { text: t, color, font } => {
                    let color = if hot(it.hit) { [255, 255, 255] } else { *color };
                    text(dc, t, r, self.fonts.get(*font), color, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS)
                }
                Draw::Link(t) => {
                    let color = if hot(it.hit) { ACCENT_HOT } else { ACCENT };
                    text(dc, t, r, self.fonts.body, color, DT_RIGHT | DT_VCENTER)
                }
                Draw::Button { label, enabled, primary } => {
                    let color = if *primary { [255, 255, 255] } else if *enabled { INK } else { FAINT };
                    text(dc, label, r, self.fonts.body, color, DT_CENTER | DT_VCENTER)
                }
                Draw::Folder(path) => {
                    let inner = Rect::new(r.x + k(14) as i32, r.y, r.w - k(28) as i32, r.h);
                    text(dc, path, inner, self.fonts.body, INK, DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS)
                }
                Draw::Recording => {
                    let inner = Rect::new(r.x + k(16) as i32, r.y, r.w - k(32) as i32, r.h);
                    text(dc, "Press the new shortcut…", inner, self.fonts.body, INK, DT_LEFT | DT_VCENTER);
                    text(dc, "Esc to cancel", inner, self.fonts.small, DIM, DT_RIGHT | DT_VCENTER);
                }
                Draw::Shortcut(hk) => {
                    // Keycaps, left to right: measure, then draw the caps'
                    // shapes in a second tiny-skia pass below.
                    let mut x = r.x + k(12) as i32;
                    for part in hk.parts() {
                        let tw = measure(dc, self.fonts.strong, &part);
                        let cap = Rect::new(x, r.y + k(9) as i32, (tw + k(20) as i32).max(k(30) as i32), r.h - k(18) as i32);
                        x = cap.right() + k(6) as i32;
                        caps.push((cap, part));
                    }
                }
                Draw::Remove | Draw::Toggle(_) => {}
            }
        }
        if !caps.is_empty() {
            if let Some(mut pm) = PixmapMut::from_bytes(canvas.bytes_mut(), cw as u32, ch as u32) {
                for (cap, _) in &caps {
                    fill_round(&mut pm, *cap, k(5), CAP_EDGE);
                    fill_round(&mut pm, Rect::new(cap.x, cap.y, cap.w, cap.h - k(2) as i32), k(5), CAP);
                }
            }
            for (cap, part) in &caps {
                text(dc, part, Rect::new(cap.x, cap.y, cap.w, cap.h - k(2) as i32), self.fonts.strong, INK, DT_CENTER | DT_VCENTER);
            }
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
                let cursor = if self.cursor_hit().is_some() { IDC_HAND } else { IDC_ARROW };
                SetCursor(LoadCursorW(null_mut(), cursor));
                return Some(1);
            },
            WM_MOUSEMOVE => {
                let h = self.hit(x_of(l), y_of(l));
                if h != self.hover {
                    self.hover = h;
                    unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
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
                    unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
                }
            }
            WM_LBUTTONDOWN => {
                let h = self.hit(x_of(l), y_of(l));
                if self.recording {
                    self.error = None;
                    self.stop_recording(); // a click anywhere cancels
                    return Some(0);
                }
                self.pressed = h;
                if h.is_some() {
                    unsafe { SetCapture(self.hwnd) };
                    unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
                }
            }
            WM_LBUTTONUP => {
                let h = self.hit(x_of(l), y_of(l));
                if let Some(p) = self.pressed.take() {
                    unsafe { ReleaseCapture() };
                    if h == Some(p) {
                        self.act(p);
                    } else {
                        unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
                    }
                }
            }
            WM_KEYDOWN if w as u16 == VK_ESCAPE => unsafe {
                PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            },
            WM_APP_RECORDED => self.recorded(hook::recorded(w)),
            WM_APP_REFRESH => self.relayout(),
            WM_ACTIVATE if w & 0xFFFF == WA_INACTIVE as usize => {
                self.error = None;
                self.stop_recording();
                return None;
            }
            WM_DESTROY => {
                if self.recording {
                    hook::set_recorder(None);
                }
                return None;
            }
            WM_DPICHANGED => unsafe {
                let s = &*(l as *const RECT);
                self.dpi = (w >> 16) as u32 & 0xFFFF;
                self.fonts = Fonts::new(self.dpi);
                self.cw = scale(WIDTH, self.dpi);
                let (items, ch) = self.build();
                self.items = items;
                self.ch = ch;
                let mut r = RECT { left: 0, top: 0, right: self.cw, bottom: self.ch };
                AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, self.dpi);
                SetWindowPos(self.hwnd, null_mut(), s.left, s.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                InvalidateRect(self.hwnd, std::ptr::null(), 0);
            },
            _ => return None,
        }
        Some(0)
    }
}

fn item(rect: Rect, draw: Draw, hit: Option<Hit>) -> Item {
    Item { rect, draw, hit }
}

pub(crate) fn text(dc: HDC, s: &str, r: Rect, font: HFONT, color: [u8; 3], flags: DRAW_TEXT_FORMAT) {
    let (w, n) = wide_len(s);
    let mut rc = r.win();
    unsafe {
        SelectObject(dc, font as _);
        SetTextColor(dc, rgb(color[0], color[1], color[2]));
        DrawTextW(dc, w.as_ptr(), n, &mut rc, flags | DT_SINGLELINE | DT_NOPREFIX);
    }
}

fn measure(dc: HDC, font: HFONT, s: &str) -> i32 {
    let (w, n) = wide_len(s);
    let mut size = SIZE::default();
    unsafe {
        SelectObject(dc, font as _);
        GetTextExtentPoint32W(dc, w.as_ptr(), n, &mut size);
    }
    size.cx
}

/// The system folder picker. None if cancelled.
fn pick_folder(owner: HWND, start: &Path) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let title = wide("Save screenshots to");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        // Start in the current folder, or the nearest one that exists.
        if let Some(dir) = start.ancestors().find(|d| d.is_dir()) {
            let dir = wide(&dir.to_string_lossy());
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir.as_ptr()), None) {
                let _ = dialog.SetFolder(&item);
            }
        }
        dialog.Show(Some(WinHwnd(owner))).ok()?; // an error when cancelled
        let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let out = path.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(path.0 as _));
        out
    }
}

fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let (verb, file) = (wide("open"), wide(&dir.to_string_lossy()));
    unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
}
