//! Self-update from GitHub Releases.
//!
//! The installed copy checks shortly after start and then every 6 hours. A
//! newer `snapline.exe` is downloaded in the background, verified against the
//! release's `snapline.exe.sha256`, and staged next to the running exe. The
//! UI thread swaps it in when no snip or editor is open (a running exe can
//! be renamed on Windows, not overwritten), then restarts. If the new version
//! keeps crashing, the supervisor rolls back to the previous exe and skips
//! that version.

use crate::{app::WM_APP_UPDATE, install::install_dir, util::{data_dir, log, wide}};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::PathBuf,
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::HWND,
    Networking::WinHttp::*,
    UI::WindowsAndMessaging::PostMessageW,
};

pub const REPO: &str = "imvincz/snapline";
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const FIRST_CHECK: Duration = Duration::from_secs(20);
/// The previous exe is kept this long after an update, for rollback.
const KEEP_OLD: Duration = Duration::from_secs(10 * 60);

pub fn current_exe() -> PathBuf {
    install_dir().join("snapline.exe")
}
fn staged_exe() -> PathBuf {
    install_dir().join("snapline.new.exe")
}
pub fn old_exe() -> PathBuf {
    install_dir().join("snapline.old.exe")
}
fn skip_file() -> PathBuf {
    data_dir().join("skip-version.txt")
}

/// Only the installed copy updates itself; a dev build never does.
pub fn is_installed_copy() -> bool {
    match (std::env::current_exe().and_then(|p| p.canonicalize()), current_exe().canonicalize()) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    }
}

/// Results posted to the app window as `WM_APP_UPDATE(result, manual)`.
pub const NONE: usize = 0;
pub const READY: usize = 1;
pub const FAILED: usize = 2;

static CHECKING: AtomicBool = AtomicBool::new(false);

/// What the settings window shows about updates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Idle,
    Checking,
    Latest,
    Failed,
    /// Downloaded and verified; applied when idle or on request.
    Ready,
    /// The user asked to restart; waiting for open editors to close.
    Waiting,
}

static STATUS: AtomicU8 = AtomicU8::new(Status::Idle as u8);

pub fn status() -> Status {
    match STATUS.load(Relaxed) {
        1 => Status::Checking,
        2 => Status::Latest,
        3 => Status::Failed,
        4 => Status::Ready,
        5 => Status::Waiting,
        _ => Status::Idle,
    }
}

pub fn set_status(s: Status) {
    STATUS.store(s as u8, Relaxed);
    crate::settings_ui::refresh();
}

/// Remove leftovers of an interrupted or rolled-back update. A staged exe
/// is dropped too: it may be older than a version installed since.
pub fn clean_up() {
    for name in ["snapline.new.exe", "snapline.download", "snapline.bad.exe"] {
        let _ = fs::remove_file(install_dir().join(name));
    }
}

/// Check 20 s after start, then every 6 hours. Staging the same release
/// again while one waits to be applied just replaces the staged file.
pub fn spawn_checker(target: HWND) {
    if !is_installed_copy() {
        return;
    }
    let target = target as isize;
    thread::Builder::new()
        .name("snapline-update".into())
        .spawn(move || {
            thread::sleep(FIRST_CHECK);
            let mut slept = FIRST_CHECK;
            loop {
                if slept >= KEEP_OLD {
                    let _ = fs::remove_file(old_exe());
                }
                if crate::settings::with(|s| s.auto_update) {
                    check(target as HWND, false);
                }
                let wait = if slept < KEEP_OLD { KEEP_OLD - slept } else { CHECK_EVERY };
                thread::sleep(wait);
                slept += wait;
            }
        })
        .expect("spawn update thread");
}

/// The tray's "Check for updates".
pub fn check_in_background(target: HWND) {
    let target = target as isize;
    thread::spawn(move || check(target as HWND, true));
}

fn check(target: HWND, manual: bool) {
    if CHECKING.swap(true, Relaxed) {
        return;
    }
    let before = status();
    set_status(Status::Checking);
    let result = match check_and_stage() {
        Ok(Some(v)) => {
            log(format!("update {v} downloaded; will apply when idle"));
            READY
        }
        Ok(None) => NONE,
        Err(e) => {
            log(format!("update check: {e}"));
            FAILED
        }
    };
    CHECKING.store(false, Relaxed);
    set_status(match result {
        READY => Status::Ready,
        _ if matches!(before, Status::Ready | Status::Waiting) => before, // still staged
        NONE => Status::Latest,
        _ => Status::Failed,
    });
    unsafe { PostMessageW(target, WM_APP_UPDATE, result, manual as isize) };
}

fn version(s: &str) -> Option<(u64, u64, u64)> {
    let mut it = s.trim().trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

pub fn is_newer(tag: &str, current: &str) -> bool {
    matches!((version(tag), version(current)), (Some(a), Some(b)) if a > b)
}

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// Returns the staged version, if a newer release was downloaded.
fn check_and_stage() -> io::Result<Option<String>> {
    let body = get(&format!("https://api.github.com/repos/{REPO}/releases/latest"))?;
    let release: serde_json::Value = serde_json::from_slice(&body).map_err(|e| err(format!("release JSON: {e}")))?;
    let tag = release["tag_name"].as_str().ok_or_else(|| err("release has no tag"))?;
    if !is_newer(tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    if fs::read_to_string(skip_file()).is_ok_and(|s| s.trim() == tag) {
        return Ok(None);
    }
    let url = |name: &str| {
        release["assets"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == name))
            .and_then(|x| x["browser_download_url"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| err(format!("release {tag} has no {name}")))
    };
    let sum = String::from_utf8_lossy(&get(&url("snapline.exe.sha256")?)?).to_string();
    let want = sum.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
    let exe = get(&url("snapline.exe")?)?;
    let got: String = Sha256::digest(&exe).iter().map(|b| format!("{b:02x}")).collect();
    if want.len() != 64 || got != want {
        return Err(err(format!("checksum mismatch for {tag}: expected {want}, got {got}")));
    }
    if !exe.starts_with(b"MZ") {
        return Err(err(format!("{tag} is not a Windows executable")));
    }
    let tmp = install_dir().join("snapline.download");
    fs::write(&tmp, &exe)?;
    fs::rename(&tmp, staged_exe())?;
    Ok(Some(tag.to_owned()))
}

/// Swap the staged exe in. Returns false if nothing was staged.
pub fn apply() -> io::Result<bool> {
    let (new, cur, old) = (staged_exe(), current_exe(), old_exe());
    if !new.exists() {
        return Ok(false);
    }
    let _ = fs::remove_file(&old);
    fs::rename(&cur, &old)?;
    if let Err(e) = fs::rename(&new, &cur) {
        let _ = fs::rename(&old, &cur);
        return Err(e);
    }
    Ok(true)
}

/// The new version keeps crashing: put the previous exe back and remember
/// not to install this version again. Returns true if rolled back.
pub fn roll_back() -> bool {
    let (cur, old) = (current_exe(), old_exe());
    if !old.exists() {
        return false;
    }
    let bad = install_dir().join("snapline.bad.exe");
    let _ = fs::remove_file(&bad);
    if fs::rename(&cur, &bad).is_err() {
        return false;
    }
    if fs::rename(&old, &cur).is_err() {
        let _ = fs::rename(&bad, &cur);
        return false;
    }
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(skip_file(), format!("v{}", env!("CARGO_PKG_VERSION")));
    log(format!("v{} kept crashing; rolled back to the previous version", env!("CARGO_PKG_VERSION")));
    true
}

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn handle(h: *mut core::ffi::c_void, what: &str) -> io::Result<Handle> {
    if h.is_null() { Err(err(format!("{what}: {}", io::Error::last_os_error()))) } else { Ok(Handle(h)) }
}

/// HTTPS GET via WinHTTP (system proxy settings, redirects followed).
fn get(url: &str) -> io::Result<Vec<u8>> {
    let rest = url.strip_prefix("https://").ok_or_else(|| err(format!("not https: {url}")))?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    let agent = wide(concat!("Snapline/", env!("CARGO_PKG_VERSION")));
    unsafe {
        let session = handle(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null_mut(), null_mut(), 0), "WinHttpOpen")?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        let conn = handle(WinHttpConnect(session.0, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0), "WinHttpConnect")?;
        let req = handle(
            WinHttpOpenRequest(conn.0, wide("GET").as_ptr(), wide(&path).as_ptr(), null_mut(), null_mut(), null_mut(), WINHTTP_FLAG_SECURE),
            "WinHttpOpenRequest",
        )?;
        let headers = wide("Accept: application/vnd.github+json, application/octet-stream\r\n");
        if WinHttpSendRequest(req.0, headers.as_ptr(), u32::MAX, null_mut(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(req.0, null_mut()) == 0
        {
            return Err(err(format!("GET {url}: {}", io::Error::last_os_error())));
        }
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null_mut(),
            &mut status as *mut u32 as _,
            &mut len,
            null_mut(),
        );
        if status != 200 {
            return Err(err(format!("GET {url}: HTTP {status}")));
        }
        let mut body = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err(err(format!("reading {url}: {}", io::Error::last_os_error())));
            }
            if n == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > 64 << 20 {
                return Err(err(format!("{url} is unexpectedly large")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn versions() {
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("v1.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
    }
}
