//! Process roles and the resident UI thread.
//!
//! `snapline.exe --background` is a tiny supervisor that runs
//! `snapline.exe --worker` and restarts it if it ever dies, so the hotkey
//! keeps working even after an unexpected crash. Launching `snapline.exe`
//! while it is running takes a snip.

use crate::{
    capture::{Capturer, Scene, Target, darken},
    clipboard, editor, hook, icon, install,
    overlay::{self, Overlay, Reply},
    prefs::{self, Act, Recorder},
    settings::{self, Hotkey},
    update,
    surface::{Rect, Surface},
    util::{log, monitors, trace, wide},
};
use std::{
    process::Command,
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering::Relaxed},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
        LibraryLoader::GetModuleHandleW,
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        Threading::CreateMutexW,
    },
    UI::{HiDpi::*, Input::KeyboardAndMouse::VK_ESCAPE, Shell::*, WindowsAndMessaging::*},
};

pub const WM_APP_SNIP: u32 = WM_APP + 1;
pub const WM_APP_CANCEL: u32 = WM_APP + 2;
const WM_APP_TRAY: u32 = WM_APP + 3;
pub const WM_APP_EXIT: u32 = WM_APP + 4;
/// From the updater: wParam is update::{NONE, READY, FAILED}, lParam 1 if
/// the user asked.
pub const WM_APP_UPDATE: u32 = WM_APP + 5;
/// From the hook while recording a shortcut: see hook::recorded.
pub const WM_APP_RECORDED: u32 = WM_APP + 6;
pub const APP_CLASS: &str = "SnaplineApp";
const TIMER_SNIP: usize = 1;
const TIMER_TRAY: usize = 2;
const TIMER_UPDATE: usize = 3;
const EXIT_ALREADY_RUNNING: i32 = 3;
/// The worker swapped in a new exe; the supervisor starts it.
const EXIT_RESTART: i32 = 4;
const MENU_SNIP: usize = 1;
const MENU_AUTOSTART: usize = 2;
const MENU_EXIT: usize = 3;
const MENU_SAVE_DIR: usize = 4;
const MENU_OPEN_DIR: usize = 5;
const MENU_AUTOSAVE: usize = 6;
const MENU_UPDATE: usize = 7;
const MENU_ADD_KEY: usize = 8;
const MENU_RESET_KEYS: usize = 9;
const MENU_AUTOUPDATE: usize = 10;
/// MENU_REMOVE_KEY + i removes shortcut i.
const MENU_REMOVE_KEY: usize = 100;

pub struct App {
    hwnd: HWND,
    instance: HINSTANCE,
    capturer: Capturer,
    overlay: Overlay,
    icon_big: HICON,
    icon_small: HICON,
    taskbar_created: u32,
    tray_ok: bool,
    tray_tries: u32,
    recorder: Option<Recorder>,
    update_ready: bool,
}

static APP: AtomicPtr<App> = AtomicPtr::new(null_mut());

/// The UI-thread singleton. Only window procedures on the UI thread call this.
unsafe fn app<'a>() -> Option<&'a mut App> {
    unsafe { APP.load(Relaxed).as_mut() }
}

pub fn main() -> i32 {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--worker") => run_worker(),
        Some("--background") => {
            if find_running().is_some() { 0 } else { supervise() }
        }
        Some("--snip") => i32::from(!signal_running(WM_APP_SNIP)),
        Some("--install") => report(install::install().map(|_| ())),
        Some("--uninstall") => report(install::uninstall()),
        Some("--exit") => i32::from(!install::stop_running()),
        None => {
            if signal_running(WM_APP_SNIP) { 0 } else { supervise() }
        }
        Some(other) => {
            message(&format!(
                "Unknown option {other}\n\nsnapline            start, or snip if already running\nsnapline --install  install for this user and start with Windows\nsnapline --uninstall\nsnapline --snip\nsnapline --exit"
            ));
            2
        }
    }
}

fn message(text: &str) {
    let (t, c) = (wide(text), wide("Snapline"));
    unsafe { MessageBoxW(null_mut(), t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

fn report(r: std::io::Result<()>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            log(format!("error: {e}"));
            message(&format!("Snapline: {e}"));
            1
        }
    }
}

fn find_running() -> Option<HWND> {
    let class = wide(APP_CLASS);
    let h = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    (!h.is_null()).then_some(h)
}

fn signal_running(msg: u32) -> bool {
    let Some(h) = find_running() else { return false };
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        AllowSetForegroundWindow(pid); // we were launched by the user, so we may pass the foreground on
        PostMessageW(h, msg, 0, 0) != 0
    }
}

fn supervise() -> i32 {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return report(Err(e)),
    };
    // Hand over to a new exe (after an update or a rollback) by starting
    // its own supervisor.
    let restart = || match Command::new(update::current_exe()).arg("--background").spawn() {
        Ok(_) => 0,
        Err(e) => report(Err(e)),
    };
    let mut crashes: Vec<Instant> = Vec::new();
    loop {
        match Command::new(&exe).arg("--worker").status() {
            Ok(s) if s.success() || s.code() == Some(EXIT_ALREADY_RUNNING) => return 0,
            Ok(s) if s.code() == Some(EXIT_RESTART) => {
                log("restarting into the updated version");
                return restart();
            }
            Ok(s) => {
                log(format!("worker exited with {s}; restarting"));
                crashes.retain(|t| t.elapsed() < Duration::from_secs(60));
                crashes.push(Instant::now());
                if crashes.len() >= 3 && update::roll_back() {
                    return restart();
                }
                if crashes.len() >= 5 {
                    message("Snapline crashed 5 times in a minute and has stopped.\nDetails are in %LOCALAPPDATA%\\Snapline\\snapline.log");
                    return 1;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            Err(e) => return report(Err(e)),
        }
    }
}

fn register(class: &str, proc: WNDPROC, instance: HINSTANCE, icon: HICON) {
    let name = wide(class);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc,
        hInstance: instance,
        hIcon: icon,
        lpszClassName: name.as_ptr(),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
}

fn run_worker() -> i32 {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mutex_name = wide("Local\\Snapline.Worker");
        let _mutex = CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return EXIT_ALREADY_RUNNING;
        }
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let instance = GetModuleHandleW(null_mut());
        let icon_big = icon::make(GetSystemMetrics(SM_CXICON));
        let icon_small = icon::make(GetSystemMetrics(SM_CXSMICON));
        register(APP_CLASS, Some(app_proc), instance, icon_big);
        register(overlay::CLASS, Some(overlay_proc), instance, icon_big);
        editor::register(instance, icon_big);
        prefs::register(instance, icon_big, Some(recorder_proc));
        settings::get(); // load now, not on the first key the hook sees
        update::clean_up();

        let app = Box::into_raw(Box::new(App {
            hwnd: null_mut(),
            instance,
            capturer: Capturer::spawn(),
            overlay: Overlay::new(),
            icon_big,
            icon_small,
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            tray_ok: false,
            tray_tries: 0,
            recorder: None,
            update_ready: false,
        }));
        APP.store(app, Relaxed);
        let class = wide(APP_CLASS);
        // A hidden top-level window (not message-only) so it receives the
        // TaskbarCreated and WM_DISPLAYCHANGE broadcasts.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW, class.as_ptr(), wide("Snapline").as_ptr(), WS_POPUP,
            0, 0, 0, 0, null_mut(), null_mut(), instance, null_mut(),
        );
        if hwnd.is_null() {
            log(format!("could not create the app window: {}", std::io::Error::last_os_error()));
            return 1;
        }
        (*app).hwnd = hwnd;
        (*app).overlay.create(instance);
        (*app).overlay.renderer = Some((*app).capturer.renderer());
        hook::start(hwnd);
        (*app).tray_add();
        update::spawn_checker(hwnd);
        log(concat!("started v", env!("CARGO_PKG_VERSION")));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        (*app).tray(NIM_DELETE);
        log("exiting");
        msg.wParam as i32
    }
}

unsafe extern "system" fn app_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(app) = (unsafe { app() }) else { return unsafe { DefWindowProcW(hwnd, msg, w, l) } };
    if app.hwnd != hwnd {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    unsafe {
        match msg {
            WM_APP_SNIP => app.snip(),
            WM_APP_CANCEL if app.overlay.active => app.overlay.hide(),
            WM_APP_TRAY => match l as u32 {
                WM_LBUTTONUP => {
                    // Let the click's visual feedback settle before freezing the screen.
                    SetTimer(hwnd, TIMER_SNIP, 120, None);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => app.menu(),
                _ => {}
            },
            WM_TIMER if w == TIMER_SNIP => {
                KillTimer(hwnd, TIMER_SNIP);
                app.snip();
            }
            WM_TIMER if w == TIMER_TRAY => app.tray_add(),
            WM_TIMER if w == TIMER_UPDATE => app.apply_update(),
            WM_APP_UPDATE => app.update_checked(w, l != 0),
            WM_APP_RECORDED => app.recorded(hook::recorded(w)),
            WM_APP_EXIT => PostQuitMessage(0),
            WM_DISPLAYCHANGE => app.capturer.reset(),
            m if m == app.taskbar_created => {
                app.tray_ok = false;
                app.tray_tries = 0;
                app.tray_add();
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
    }
    0
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let reply = match unsafe { app() } {
        Some(a) if a.overlay.owns(hwnd) => a.overlay.handle(msg, w, l),
        _ => Reply::Default,
    };
    match reply {
        Reply::Default => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        Reply::Result(r) => r,
        Reply::Finish(sel) => {
            if let Some(a) = unsafe { app() } {
                a.finish(sel);
            }
            0
        }
        Reply::Cancel => {
            if let Some(a) = unsafe { app() } {
                a.overlay.hide();
            }
            0
        }
    }
}

unsafe extern "system" fn recorder_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let act = match unsafe { app() } {
        Some(a) => match &mut a.recorder {
            Some(r) if r.hwnd == hwnd => r.handle(msg, w),
            _ => Act::Default,
        },
        None => Act::Default,
    };
    match act {
        Act::Done(r) => r,
        Act::Default => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        Act::Close => {
            if let Some(a) = unsafe { app() } {
                a.stop_recording();
            }
            0
        }
    }
}

fn qpc_ms_since(start: i64) -> Option<f64> {
    if start == 0 {
        return None;
    }
    let (mut now, mut freq) = (0, 0);
    unsafe {
        QueryPerformanceCounter(&mut now);
        QueryPerformanceFrequency(&mut freq);
    }
    Some((now - start) as f64 * 1000.0 / freq as f64)
}

impl App {
    fn snip(&mut self) {
        if self.overlay.active {
            return;
        }
        let pressed = hook::PRESSED_AT.swap(0, Relaxed);
        let queued = qpc_ms_since(pressed);
        let t0 = Instant::now();
        let desk = Rect::desktop();
        let mons = monitors();
        match self.snip_gpu(desk, &mons) {
            Ok(()) => {
                trace(format!(
                    "snip {}x{} (gpu): hook->ui {:.1?}ms, shown {:.1?}, total since key {:.1}ms",
                    desk.w, desk.h, queued.unwrap_or(-1.0), t0.elapsed(), qpc_ms_since(pressed).unwrap_or(-1.0)
                ));
                return;
            }
            Err(why) => trace(format!("gpu overlay unavailable ({why}); using the CPU path")),
        }
        if let Err(e) = self.overlay.prepare(desk) {
            log(format!("snip: {e}"));
            return;
        }
        let on_screen: i64 = mons.iter().filter_map(|(_, r)| r.intersect(desk)).map(Rect::area).sum();
        let Overlay { orig, dim, .. } = &mut self.overlay;
        let (orig, dim) = (orig.as_mut().expect("prepared"), dim.as_mut().expect("prepared"));
        if on_screen < desk.area() {
            orig.px_mut().fill(0xFF00_0000); // gaps between differently sized monitors
            dim.px_mut().fill(0xFF00_0000);
        }
        let target = Target { addr: orig.bits_addr(), dim: dim.bits_addr(), stride: orig.stride(), area: desk };
        let dxgi = match self.capturer.capture(target, Duration::from_secs(2)) {
            Ok(v) => v,
            Err(_) => {
                log("capture thread did not answer; replacing it and using GDI");
                self.replace_capturer();
                if let Err(e) = self.overlay.prepare(desk) {
                    log(format!("snip: {e}"));
                    return;
                }
                Vec::new()
            }
        };
        let t_dxgi = t0.elapsed();
        let Overlay { orig, dim, .. } = &mut self.overlay;
        let (orig, dim) = (orig.as_mut().expect("prepared"), dim.as_mut().expect("prepared"));
        let mut captured = 0;
        let mut gdi = 0;
        for (h, r) in &mons {
            let Some(r) = r.intersect(desk) else { continue };
            if dxgi.contains(h) {
                captured += 1;
                continue;
            }
            let local = r.offset(-desk.x, -desk.y);
            match orig.blit_from_screen(local.x, local.y, r) {
                Ok(()) => {
                    captured += 1;
                    gdi += 1;
                    dim_rect(orig.px(), dim.px_mut(), desk.w as usize, local);
                }
                Err(e) => log(format!("GDI capture of {r:?} failed: {e}")),
            }
        }
        if captured == 0 {
            log("snip: no monitor could be captured (locked or secure desktop?)");
            return;
        }
        let t_cap = t0.elapsed();
        self.overlay.show();
        trace(format!(
            "snip {}x{} (cpu): hook->ui {:.1?}ms, dxgi {:.1?} ({} mon), gdi {} mon {:.1?}, shown {:.1?}, total since key {:.1}ms",
            desk.w, desk.h, queued.unwrap_or(-1.0), t_dxgi, dxgi.len(), gdi, t_cap - t_dxgi, t0.elapsed() - t_cap,
            qpc_ms_since(pressed).unwrap_or(-1.0)
        ));
    }

    /// Fast path: frames stay on the GPU and Direct2D draws the overlay.
    fn snip_gpu(&mut self, desk: Rect, mons: &[(isize, Rect)]) -> Result<(), String> {
        let covered = match self.capturer.freeze(desk, Duration::from_secs(2)) {
            Ok(v) => v,
            Err(_) => {
                log("capture thread did not answer; replacing it");
                self.replace_capturer();
                return Err("capture thread hung".into());
            }
        };
        if covered.is_empty() {
            return Err("no DXGI frames".into());
        }
        // Monitors DXGI could not serve (HDR, rotated, another GPU) via GDI.
        let mut uploads = Vec::new();
        for (h, r) in mons {
            let Some(r) = r.intersect(desk) else { continue };
            if covered.contains(h) {
                continue;
            }
            let mut s = Surface::new(r.w, r.h).map_err(|e| e.to_string())?;
            s.blit_from_screen(0, 0, r).map_err(|e| format!("GDI capture of {r:?}: {e}"))?;
            uploads.push((r.offset(-desk.x, -desk.y), s.crop(Rect::new(0, 0, r.w, r.h))));
        }
        let capturer = &self.capturer;
        self.overlay.show_gpu(desk, |hwnd, label, gap, font_px| {
            let scene = Scene { hwnd: hwnd as isize, area: desk, uploads, label, gap, font_px };
            capturer.show(scene, Duration::from_secs(2))
        })
    }

    fn replace_capturer(&mut self) {
        self.overlay.abandon_surfaces();
        self.capturer = Capturer::spawn();
        self.overlay.renderer = Some(self.capturer.renderer());
    }

    fn finish(&mut self, sel: Rect) {
        let t0 = Instant::now();
        let img = if self.overlay.gpu {
            match self.capturer.crop(sel, Duration::from_secs(2)) {
                Some(img) => img,
                None => {
                    log(format!("could not read back {sel:?}"));
                    self.overlay.hide();
                    return;
                }
            }
        } else {
            self.overlay.orig.as_ref().expect("overlay was showing a capture").crop(sel)
        };
        // Hand focus straight from the overlay to the editor: hiding the
        // overlay first would activate another app in between, and Windows
        // waits for that app to process the activation.
        self.overlay.disarm();
        let t_crop = t0.elapsed();
        let seq = clipboard::set_image(self.hwnd, &img).unwrap_or_else(|e| {
            log(format!("clipboard: {e}"));
            0
        });
        let t_clip = t0.elapsed();
        if settings::with(|s| s.auto_save) {
            let copy = img.clone();
            std::thread::spawn(move || {
                let dir = settings::save_dir();
                if let Err(e) = editor::save_in(&dir, &copy) {
                    log(format!("auto-save to {}: {e}", dir.display()));
                }
            });
        }
        let at = sel.offset(self.overlay.desk.x, self.overlay.desk.y);
        let (w, h) = (img.w, img.h);
        if let Err(e) = editor::open(self.hwnd, self.instance, (self.icon_big, self.icon_small), img, at, seq) {
            log(format!("editor: {e}"));
        }
        let t_editor = t0.elapsed();
        self.overlay.hide();
        trace(format!(
            "finish {w}x{h} at {sel:?}: crop {:.1?}, clipboard {:.1?}, editor {:.1?}, hide overlay {:.1?}",
            t_crop, t_clip - t_crop, t_editor - t_clip, t0.elapsed() - t_editor
        ));
    }

    fn tray(&self, op: NOTIFY_ICON_MESSAGE) -> bool {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = self.icon_small;
        let keys = shortcut_list(" or ");
        let text = if keys.is_empty() { "Snapline — click to snip".to_owned() } else { format!("Snapline — {keys} to snip") };
        let tip: Vec<u16> = text.encode_utf16().take(nid.szTip.len() - 1).collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        unsafe { Shell_NotifyIconW(op, &nid) != 0 }
    }

    /// At logon the taskbar may not exist yet; keep trying for a minute.
    fn tray_add(&mut self) {
        if self.tray_ok {
            return;
        }
        self.tray_ok = self.tray(NIM_ADD) || self.tray(NIM_MODIFY);
        self.tray_tries += 1;
        unsafe {
            if self.tray_ok || self.tray_tries > 30 {
                KillTimer(self.hwnd, TIMER_TRAY);
            } else if self.tray_tries == 1 {
                SetTimer(self.hwnd, TIMER_TRAY, 2000, None);
            }
        }
    }

    fn menu(&mut self) {
        let auto = install::autostart_enabled();
        let cfg = settings::get();
        let save_dir = settings::save_dir();
        let item = |m: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str| unsafe {
            AppendMenuW(m, MF_STRING | flags, id, wide(&text.replace('&', "&&")).as_ptr());
        };
        let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
        unsafe {
            let keys = CreatePopupMenu();
            for (i, hk) in cfg.hotkeys.iter().enumerate() {
                item(keys, 0, MENU_REMOVE_KEY + i, &format!("Remove {}", hk.label()));
            }
            if !cfg.hotkeys.is_empty() {
                AppendMenuW(keys, MF_SEPARATOR, 0, std::ptr::null());
            }
            item(keys, 0, MENU_ADD_KEY, "Add shortcut…");
            let defaults = if cfg.hotkeys == settings::default_hotkeys() { MF_GRAYED } else { 0 };
            item(keys, defaults, MENU_RESET_KEYS, "Reset to Win+Shift+S and Print Screen");

            let m = CreatePopupMenu();
            item(m, MF_GRAYED, 0, concat!("Snapline ", env!("CARGO_PKG_VERSION")));
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            item(m, 0, MENU_SNIP, &format!("Snip\t{}", shortcut_list(" / ")));
            AppendMenuW(m, MF_POPUP, keys as usize, wide("Shortcuts").as_ptr());
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            item(m, 0, MENU_SAVE_DIR, &format!("Save to: {}…", short_path(&save_dir)));
            item(m, 0, MENU_OPEN_DIR, "Open screenshots folder");
            item(m, check(cfg.auto_save), MENU_AUTOSAVE, "Auto-save every snip");
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            item(m, check(auto), MENU_AUTOSTART, "Start with Windows");
            item(m, check(cfg.auto_update), MENU_AUTOUPDATE, "Update automatically");
            item(m, 0, MENU_UPDATE, if self.update_ready { "Restart to update" } else { "Check for updates" });
            item(m, 0, MENU_EXIT, "Exit");
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            // The menu only closes on an outside click if we are foreground.
            overlay::force_foreground(self.hwnd);
            let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, p.x, p.y, 0, self.hwnd, std::ptr::null()) as usize;
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(m); // destroys the submenu too
            match cmd {
                MENU_SNIP => {
                    SetTimer(self.hwnd, TIMER_SNIP, 200, None); // let the menu fade out first
                }
                MENU_AUTOSTART => {
                    let exe = std::env::current_exe().ok();
                    let r = install::set_autostart(if auto { None } else { exe.as_deref() });
                    if let Err(e) = r {
                        log(format!("autostart: {e}"));
                    }
                }
                MENU_SAVE_DIR => {
                    if let Some(dir) = prefs::pick_folder(self.hwnd, &save_dir) {
                        log(format!("screenshots now save to {}", dir.display()));
                        settings::update(|s| s.save_dir = Some(dir));
                    }
                }
                MENU_OPEN_DIR => prefs::open_folder(&save_dir),
                MENU_AUTOSAVE => settings::update(|s| s.auto_save = !s.auto_save),
                MENU_AUTOUPDATE => settings::update(|s| s.auto_update = !s.auto_update),
                MENU_UPDATE if self.update_ready => self.apply_update(),
                MENU_UPDATE if update::is_installed_copy() => update::check_in_background(self.hwnd),
                MENU_UPDATE => notify("Updates install into the installed copy only.\nRun  snapline --install  to install this one."),
                MENU_ADD_KEY => self.start_recording(),
                MENU_RESET_KEYS => self.set_hotkeys(settings::default_hotkeys()),
                MENU_EXIT => PostQuitMessage(0),
                c if c >= MENU_REMOVE_KEY && c - MENU_REMOVE_KEY < cfg.hotkeys.len() => {
                    let mut keys = cfg.hotkeys;
                    keys.remove(c - MENU_REMOVE_KEY);
                    self.set_hotkeys(keys);
                }
                _ => {}
            }
        }
    }

    fn set_hotkeys(&mut self, keys: Vec<Hotkey>) {
        log(format!("shortcuts: {}", keys.iter().map(Hotkey::to_string).collect::<Vec<_>>().join(", ")));
        settings::update(|s| s.hotkeys = keys);
        self.tray(NIM_MODIFY);
    }

    fn start_recording(&mut self) {
        if let Some(r) = self.recorder.take() {
            r.close();
        }
        self.recorder = Recorder::open(self.instance);
    }

    fn stop_recording(&mut self) {
        if let Some(r) = self.recorder.take() {
            r.close();
        }
    }

    fn recorded(&mut self, hk: Hotkey) {
        let Some(rec) = &mut self.recorder else { return };
        if hk == (Hotkey { mods: 0, vk: VK_ESCAPE }) {
            return self.stop_recording();
        }
        if let Some(why) = hk.problem() {
            return rec.complain(&format!("{} won't work: {why}", hk.label()));
        }
        let mut keys = settings::with(|s| s.hotkeys.clone());
        if keys.contains(&hk) {
            return rec.complain(&format!("{} is already a shortcut", hk.label()));
        }
        keys.push(hk);
        self.set_hotkeys(keys);
        self.stop_recording();
    }

    fn update_checked(&mut self, result: usize, manual: bool) {
        match result {
            update::READY => {
                self.update_ready = true;
                self.apply_update();
            }
            update::NONE if manual => notify(concat!("Snapline ", env!("CARGO_PKG_VERSION"), " is the latest version.")),
            update::FAILED if manual => notify("Could not check for updates.\nDetails are in %LOCALAPPDATA%\\Snapline\\snapline.log"),
            _ => {}
        }
    }

    /// Swap in the downloaded exe and restart, unless the user is busy (a
    /// snip, an open editor or the shortcut popup); then retry in a bit.
    fn apply_update(&mut self) {
        let editor_class = wide(editor::CLASS);
        let editor_open = unsafe { !FindWindowW(editor_class.as_ptr(), std::ptr::null()).is_null() };
        if self.overlay.active || editor_open || self.recorder.is_some() {
            unsafe { SetTimer(self.hwnd, TIMER_UPDATE, 30_000, None) };
            return;
        }
        unsafe { KillTimer(self.hwnd, TIMER_UPDATE) };
        match update::apply() {
            Ok(true) => {
                log("update installed; restarting");
                unsafe { PostQuitMessage(EXIT_RESTART) };
            }
            Ok(false) => self.update_ready = false,
            Err(e) => {
                log(format!("could not install the update: {e}"));
                self.update_ready = false;
            }
        }
    }
}

fn shortcut_list(sep: &str) -> String {
    settings::with(|s| s.hotkeys.iter().map(Hotkey::label).collect::<Vec<_>>().join(sep))
}

/// `C:\Users\me\Pictures\Screenshots` shows as `…\Pictures\Screenshots` when long.
fn short_path(p: &std::path::Path) -> String {
    let full = p.display().to_string();
    if full.chars().count() <= 42 {
        return full;
    }
    let tail: Vec<_> = p.components().rev().take(2).collect();
    let tail: std::path::PathBuf = tail.into_iter().rev().collect();
    format!("…\\{}", tail.display())
}

/// A message box that does not block the UI thread.
fn notify(text: &'static str) {
    std::thread::spawn(move || message(text));
}

/// Darken `r` (surface coords) of `src` into `dst`; both have row stride `w`.
fn dim_rect(src: &[u32], dst: &mut [u32], w: usize, r: Rect) {
    for y in r.y as usize..r.bottom() as usize {
        let row = y * w + r.x as usize..y * w + r.right() as usize;
        for (d, s) in dst[row.clone()].iter_mut().zip(&src[row]) {
            *d = darken(*s);
        }
    }
}
