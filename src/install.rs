//! Per-user install, no admin rights and no installer framework:
//! - the exe in %LOCALAPPDATA%\Programs\Snapline
//! - a Start menu shortcut (opens Settings, starting Snapline if needed)
//! - an Installed apps entry, whose Uninstall runs `snapline --uninstall`
//! - an HKCU Run entry, so it starts with Windows (Settings can turn it off)

use crate::{
    app::{APP_CLASS, WM_APP_EXIT},
    update::REPO,
    util::{data_dir, log, wide},
};
use std::{
    io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
        },
        UI::Shell::{FOLDERID_Programs, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellLink},
    },
    core::{Interface, PCWSTR},
};
use windows_sys::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    System::{Registry::*, Threading::CREATE_NO_WINDOW},
    UI::WindowsAndMessaging::{FindWindowW, PostMessageW},
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "Snapline";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Snapline";

pub fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("Programs").join("Snapline")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join("snapline.exe")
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
        Some(p) => return set_string(RUN_KEY, VALUE, &format!("\"{}\" --background", p.display())),
        None => match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) } {
            ERROR_FILE_NOT_FOUND => 0,
            e => e,
        },
    };
    check(err)
}

fn check(err: u32) -> io::Result<()> {
    if err == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(err as i32)) }
}

fn set_string(key: &str, name: &str, data: &str) -> io::Result<()> {
    let (key, name, data) = (wide(key), wide(name), wide(data));
    check(unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
    })
}

fn set_dword(key: &str, name: &str, data: u32) -> io::Result<()> {
    let (key, name) = (wide(key), wide(name));
    check(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_DWORD, (&data as *const u32).cast(), 4) })
}

fn get_string(key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let mut buf = [0u16; 128];
    let mut size = size_of_val(&buf) as u32;
    let err = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (err == 0).then(|| String::from_utf16_lossy(&buf[..len]))
}

/// The installed version, as its Installed apps entry says. None if Snapline
/// isn't installed; "" if a version from before the entry existed is.
pub fn installed_version() -> Option<String> {
    get_string(UNINSTALL_KEY, "DisplayVersion").or_else(|| installed_exe().exists().then(String::new))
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

/// Copy this exe into place, register it and start it.
pub fn install() -> io::Result<PathBuf> {
    let src = std::env::current_exe()?;
    let dest = installed_exe();
    let fresh = !dest.exists();
    std::fs::create_dir_all(install_dir())?;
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
        // The copy keeps the download's "from the internet" mark, which
        // would make Windows warn on every start from the Start menu.
        let _ = std::fs::remove_file(format!("{}:Zone.Identifier", dest.display()));
    }
    // Keep a reinstall from undoing "Start with Windows: off".
    if fresh || autostart_enabled() {
        set_autostart(Some(&dest))?;
    }
    register(&dest)?;
    create_shortcut(&dest)?;
    Command::new(&dest).arg("--background").spawn()?;
    log(format!("installed v{} to {}", env!("CARGO_PKG_VERSION"), dest.display()));
    Ok(dest)
}

/// Keep the Installed apps entry in step after an auto-update; give
/// installs from before it existed the entry and a Start menu shortcut.
pub fn refresh_registration() {
    let exe = installed_exe();
    let first = get_string(UNINSTALL_KEY, "DisplayName").is_none();
    let done = register(&exe).and_then(|()| if first { create_shortcut(&exe) } else { Ok(()) });
    if let Err(e) = done {
        log(format!("registering the install: {e}"));
    }
}

/// The Installed apps (Add or remove programs) entry.
fn register(exe: &Path) -> io::Result<()> {
    let exe_s = exe.display().to_string();
    let k = UNINSTALL_KEY;
    set_string(k, "DisplayName", "Snapline")?;
    set_string(k, "DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    set_string(k, "Publisher", "imvincz")?;
    set_string(k, "DisplayIcon", &format!("{exe_s},0"))?;
    set_string(k, "InstallLocation", &install_dir().display().to_string())?;
    set_string(k, "UninstallString", &format!("\"{exe_s}\" --uninstall"))?;
    set_string(k, "QuietUninstallString", &format!("\"{exe_s}\" --uninstall --quiet"))?;
    set_string(k, "URLInfoAbout", &format!("https://github.com/{REPO}"))?;
    set_string(k, "HelpLink", &format!("https://github.com/{REPO}#readme"))?;
    set_dword(k, "NoModify", 1)?;
    set_dword(k, "NoRepair", 1)?;
    let kb = std::fs::metadata(exe).map(|m| m.len().div_ceil(1024) as u32).unwrap_or(0);
    set_dword(k, "EstimatedSize", kb)
}

fn shortcut_path() -> io::Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Programs, KNOWN_FOLDER_FLAG(0), None).map_err(io::Error::from)?;
        let dir = p.to_string().map(PathBuf::from).map_err(|e| io::Error::other(e.to_string()));
        CoTaskMemFree(Some(p.0 as _));
        Ok(dir?.join("Snapline.lnk"))
    }
}

/// Start menu > Snapline: opens Settings, starting Snapline if needed.
fn create_shortcut(exe: &Path) -> io::Result<()> {
    let path = shortcut_path()?;
    let (exe_w, dir_w, path_w) = (wide(&exe.to_string_lossy()), wide(&install_dir().to_string_lossy()), wide(&path.to_string_lossy()));
    let (args, desc) = (wide("--settings"), wide("Fast screenshots: Win+Shift+S or Print Screen"));
    /// Balances a successful CoInitializeEx (S_OK or S_FALSE) when dropped,
    /// so a thread that ends after this leaves no COM apartment behind.
    struct Com(bool);
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    unsafe {
        // RPC_E_CHANGED_MODE means the thread is already MTA, which
        // ShellLink also works in; then there is nothing to balance.
        let _com = Com(CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok());
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(exe_w.as_ptr()))?;
        link.SetArguments(PCWSTR(args.as_ptr()))?;
        link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))?;
        link.SetDescription(PCWSTR(desc.as_ptr()))?;
        link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0)?;
        link.cast::<IPersistFile>()?.Save(PCWSTR(path_w.as_ptr()), true)?;
    }
    Ok(())
}

/// Remove everything `install` added, plus the settings and log. Saved
/// screenshots are the user's and stay.
pub fn uninstall() -> io::Result<()> {
    stop_running();
    set_autostart(None)?;
    if let Ok(p) = shortcut_path() {
        let _ = std::fs::remove_file(p);
    }
    let key = wide(UNINSTALL_KEY);
    match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) } {
        0 | ERROR_FILE_NOT_FOUND => {}
        e => return Err(io::Error::from_raw_os_error(e as i32)),
    }
    // Nothing may log from here on: it would recreate the data folder.
    let dirs = [install_dir(), data_dir()];
    // A running exe can't delete itself, so a hidden cmd removes the
    // folders once this process has exited (retrying for up to 15 s).
    let running_inside = std::env::current_exe().is_ok_and(|e| e.starts_with(install_dir()) || same_path(&e, &installed_exe()));
    if running_inside {
        let rm: Vec<String> = dirs.iter().map(|d| format!("rmdir /s /q \"{}\" 2>nul", d.display())).collect();
        let gone: String = dirs.iter().map(|d| format!("if not exist \"{}\" ", d.display())).collect();
        let script = format!("for /l %i in (1,1,15) do @(ping -n 2 127.0.0.1 >nul & {} & {gone}exit)", rm.join(" & "));
        Command::new("cmd.exe")
            .raw_arg(format!("/d /s /c \"{script}\""))
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    } else {
        for d in dirs {
            match std::fs::remove_dir_all(&d) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    Ok(())
}
