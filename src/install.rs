//! Per-user install: %LOCALAPPDATA%\Programs\Snapline + an HKCU Run entry.
//! No admin rights, no installer framework.

use crate::{app::{APP_CLASS, WM_APP_EXIT}, util::{log, wide}};
use std::{io, path::{Path, PathBuf}, process::Command, ptr::null_mut, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    System::Registry::*,
    UI::WindowsAndMessaging::{FindWindowW, PostMessageW},
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "Snapline";

pub fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("Programs").join("Snapline")
}

pub fn autostart_enabled() -> bool {
    let (key, value) = (wide(RUN_KEY), wide(VALUE));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0
    }
}

/// Point the Run entry at `exe`, or remove it.
pub fn set_autostart(exe: Option<&Path>) -> io::Result<()> {
    let (key, value) = (wide(RUN_KEY), wide(VALUE));
    let err = match exe {
        Some(p) => {
            let data = wide(&format!("\"{}\" --background", p.display()));
            unsafe {
                RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
            }
        }
        None => match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) } {
            ERROR_FILE_NOT_FOUND => 0,
            e => e,
        },
    };
    if err == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(err as i32)) }
}

/// Ask a running Snapline to exit and wait until it has.
pub fn stop_running() -> bool {
    let class = wide(APP_CLASS);
    let find = || unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    let hwnd = find();
    if hwnd.is_null() {
        return true;
    }
    unsafe { PostMessageW(hwnd, WM_APP_EXIT, 0, 0) };
    for _ in 0..100 {
        if find().is_null() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    }
}

pub fn install() -> io::Result<PathBuf> {
    let src = std::env::current_exe()?;
    let dir = install_dir();
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join("snapline.exe");
    if !stop_running() {
        return Err(io::Error::other("the running Snapline did not exit"));
    }
    // A manual install wins over an update downloaded earlier.
    crate::update::clean_up();
    if !same_path(&src, &dest) {
        // The old supervisor may take a moment to release the file.
        let mut last = None;
        for _ in 0..50 {
            match std::fs::copy(&src, &dest) {
                Ok(_) => {
                    last = None;
                    break;
                }
                Err(e) => last = Some(e),
            }
            thread::sleep(Duration::from_millis(100));
        }
        if let Some(e) = last {
            return Err(e);
        }
    }
    set_autostart(Some(&dest))?;
    Command::new(&dest).arg("--background").spawn()?;
    log(format!("installed to {}", dest.display()));
    Ok(dest)
}

pub fn uninstall() -> io::Result<()> {
    stop_running();
    set_autostart(None)?;
    log("uninstalled (autostart removed)");
    Ok(())
}
