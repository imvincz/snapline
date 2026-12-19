//! Settings UI reached from the tray menu: a small "press the new shortcut"
//! popup and the folder picker for saved screenshots.

use crate::{
    hook,
    overlay::force_foreground,
    surface::Rect,
    util::{monitor_at, rgb, ui_font, wide},
};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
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
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
};

pub const CLASS: &str = "SnaplineRecord";
const TIMER_GIVE_UP: usize = 1;
const BG: u32 = rgb(32, 32, 34);
const INK: u32 = rgb(236, 236, 240);
const DIM: u32 = rgb(150, 150, 156);
const BAD: u32 = rgb(255, 120, 110);

pub fn register(instance: HINSTANCE, icon: HICON, proc: WNDPROC) {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc,
        hInstance: instance,
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
}

pub enum Act {
    Done(LRESULT),
    Default,
    /// Cancelled: clicked away, timed out.
    Close,
}

/// While open, the keyboard hook reports the next key combination instead
/// of acting on it.
pub struct Recorder {
    pub hwnd: HWND,
    dpi: u32,
    hint: String,
    error: bool,
}

impl Recorder {
    pub fn open(instance: HINSTANCE) -> Option<Recorder> {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) };
        let mon = monitor_at(p.x, p.y);
        let k = |v: i32| v * mon.dpi as i32 / 96;
        let (w, h) = (k(380), k(112));
        let r = Rect::new(mon.work.x + (mon.work.w - w) / 2, mon.work.y + (mon.work.h - h) / 3, w, h);
        let class = wide(CLASS);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class.as_ptr(), wide("Snapline shortcut").as_ptr(), WS_POPUP,
                r.x, r.y, r.w, r.h, null_mut(), null_mut(), instance, null_mut(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        unsafe {
            let round = DWMWCP_ROUND;
            DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &round as *const _ as _, 4);
            ShowWindow(hwnd, SW_SHOW);
            force_foreground(hwnd);
            // Never leave the keyboard captured if the popup is forgotten.
            SetTimer(hwnd, TIMER_GIVE_UP, 20_000, None);
        }
        hook::set_recorder(Some(hwnd));
        Some(Recorder { hwnd, dpi: mon.dpi, hint: "Esc to cancel".into(), error: false })
    }

    pub fn complain(&mut self, why: &str) {
        self.hint = format!("{why}. Try another, or Esc to cancel");
        self.error = true;
        unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 1) };
    }

    pub fn close(self) {
        hook::set_recorder(None);
        unsafe { DestroyWindow(self.hwnd) };
    }

    pub fn handle(&mut self, msg: u32, w: WPARAM) -> Act {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Act::Done(1),
            WM_ACTIVATE if w & 0xFFFF == WA_INACTIVE as usize => return Act::Close,
            WM_TIMER if w == TIMER_GIVE_UP => return Act::Close,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => return Act::Close,
            _ => return Act::Default,
        }
        Act::Done(0)
    }

    fn paint(&self) {
        let k = |v: i32| v * self.dpi as i32 / 96;
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            GetClientRect(self.hwnd, &mut rc);
            let bg = CreateSolidBrush(BG);
            FillRect(dc, &rc, bg);
            DeleteObject(bg as _);
            SetBkMode(dc, TRANSPARENT as i32);
            let (big, small) = (ui_font(k(17), true), ui_font(k(13), false));
            let mut title = RECT { left: k(20), top: k(26), right: rc.right - k(20), bottom: k(56) };
            SelectObject(dc, big as _);
            SetTextColor(dc, INK);
            let t = wide("Press the new snip shortcut");
            DrawTextW(dc, t.as_ptr(), -1, &mut title, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
            let mut sub = RECT { left: k(16), top: k(60), right: rc.right - k(16), bottom: k(90) };
            SelectObject(dc, small as _);
            SetTextColor(dc, if self.error { BAD } else { DIM });
            let s = wide(&self.hint);
            DrawTextW(dc, s.as_ptr(), -1, &mut sub, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            DeleteObject(big as _);
            DeleteObject(small as _);
            EndPaint(self.hwnd, &ps);
        }
    }
}

/// The system folder picker. None if cancelled.
pub fn pick_folder(owner: HWND, start: &Path) -> Option<PathBuf> {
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

pub fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let (verb, file) = (wide("open"), wide(&dir.to_string_lossy()));
    unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
}
