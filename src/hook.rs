//! Snip shortcuts (Win+Shift+S and Print Screen by default, configurable)
//! via a low-level keyboard hook. Explorer reserves both defaults, so
//! RegisterHotKey cannot claim them; a hook that swallows the keydown runs
//! before the shell sees it. A shortcut matches only with exactly its
//! modifiers, so Alt+PrtScn and Win+PrtScn are left to Windows.
//!
//! The hook runs on its own thread and only posts a message, so it always
//! returns in microseconds. Windows silently removes hooks that are slow;
//! it is also reinstalled every minute in case that ever happens anyway.

use crate::{
    app::{WM_APP_CANCEL, WM_APP_RECORDED, WM_APP_SNIP},
    settings::{self, ALT, CTRL, Hotkey, SHIFT, WIN},
    util::log,
};
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, AtomicU32, Ordering::Relaxed},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Performance::QueryPerformanceCounter, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

static TARGET: AtomicIsize = AtomicIsize::new(0);
static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The settings window while it records a shortcut: while it is the
/// foreground window, the next key combination is posted to it
/// (WM_APP_RECORDED) instead of acted on. Keys typed
/// into any other window are never captured.
static RECORDER: AtomicIsize = AtomicIsize::new(0);
/// The key whose press we swallowed; its repeats and release are swallowed too.
static SWALLOWED: AtomicU32 = AtomicU32::new(0);
/// QueryPerformanceCounter value at the last hotkey press, for latency tracing.
pub static PRESSED_AT: AtomicI64 = AtomicI64::new(0);
/// Tags our own injected input so the hook ignores it.
const OURS: usize = 0x534E_4150;
/// Unassigned virtual key; tapping it while Win or Alt is held stops the
/// Start menu (or a menu bar) from opening when the modifier is released.
const VK_NONE: u16 = 0xE8;

pub fn start(target: HWND) {
    TARGET.store(target as isize, Relaxed);
    std::thread::Builder::new().name("snapline-hotkey".into()).spawn(run).expect("spawn hotkey thread");
}

pub fn set_overlay_active(on: bool) {
    OVERLAY_ACTIVE.store(on, Relaxed);
}

pub fn set_recorder(hwnd: Option<HWND>) {
    RECORDER.store(hwnd.map_or(0, |h| h as isize), Relaxed);
}

/// Decode a WM_APP_RECORDED wParam.
pub fn recorded(w: WPARAM) -> Hotkey {
    Hotkey { vk: w as u16, mods: (w >> 16) as u8 }
}

fn install() -> HHOOK {
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), GetModuleHandleW(null_mut()), 0) };
    if hook.is_null() {
        log(format!("SetWindowsHookExW failed: {}", std::io::Error::last_os_error()));
    }
    hook
}

fn run() {
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let mut hook = install();
    unsafe { SetTimer(null_mut(), 0, 60_000, None) };
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if msg.message == WM_TIMER {
            // Install the new hook before removing the old one: no gap.
            let fresh = install();
            if !fresh.is_null() {
                if !hook.is_null() {
                    unsafe { UnhookWindowsHookEx(hook) };
                }
                hook = fresh;
            }
        }
    }
}

fn down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn mods() -> u8 {
    let mut m = 0;
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= WIN;
    }
    if down(VK_CONTROL) {
        m |= CTRL;
    }
    if down(VK_MENU) {
        m |= ALT;
    }
    if down(VK_SHIFT) {
        m |= SHIFT;
    }
    m
}

fn post(msg: u32, w: WPARAM) {
    unsafe { PostMessageW(TARGET.load(Relaxed) as HWND, msg, w, 0) };
}

fn mark_pressed() {
    let mut now = 0;
    unsafe { QueryPerformanceCounter(&mut now) };
    PRESSED_AT.store(now, Relaxed);
}

fn tap_dummy_key() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_NONE, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: OURS } },
    };
    let inputs = [key(0), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

/// Swallow this press (and its repeats and release).
fn take(vk: u32, mods: u8) -> bool {
    SWALLOWED.store(vk, Relaxed);
    if mods & (WIN | ALT) != 0 {
        tap_dummy_key();
    }
    true
}

/// Returns true to swallow the key.
fn handle(k: &KBDLLHOOKSTRUCT, msg: u32) -> bool {
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
    let vk = k.vkCode;
    if vk == SWALLOWED.load(Relaxed) {
        if is_up {
            SWALLOWED.store(0, Relaxed);
        }
        return is_down || is_up;
    }
    if !is_down || vk > 0xFE || settings::is_modifier(vk as u16) {
        return false;
    }
    let recorder = RECORDER.load(Relaxed);
    if recorder != 0 && unsafe { GetForegroundWindow() } as isize == recorder {
        let m = mods();
        unsafe { PostMessageW(recorder as HWND, WM_APP_RECORDED, vk as usize | (m as usize) << 16, 0) };
        return take(vk, m);
    }
    if vk == VK_ESCAPE as u32 && OVERLAY_ACTIVE.load(Relaxed) {
        // The overlay may not have keyboard focus (foreground rules), so Esc
        // is caught here too.
        post(WM_APP_CANCEL, 0);
        return take(vk, 0);
    }
    let pressed = Hotkey { vk: vk as u16, mods: mods() };
    if settings::with(|s| s.hotkeys.contains(&pressed)) {
        mark_pressed();
        post(WM_APP_SNIP, 0);
        return take(vk, pressed.mods);
    }
    false
}

unsafe extern "system" fn proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        if k.dwExtraInfo != OURS && handle(k, w as u32) {
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}
