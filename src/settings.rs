//! User settings, kept in %LOCALAPPDATA%\Snapline\settings.json:
//!
//! ```json
//! {
//!   "hotkeys": ["Win+Shift+S", "PrintScreen"],
//!   "save_dir": "D:\\Shots",
//!   "auto_save": false,
//!   "auto_update": true
//! }
//! ```
//!
//! Changed from the tray menu; the file can also be edited by hand (it is
//! read when Snapline starts).

use crate::util::{data_dir, log};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    ptr::null_mut,
    sync::{LazyLock, RwLock},
};
use windows_sys::Win32::{
    System::Com::CoTaskMemFree,
    UI::{
        Input::KeyboardAndMouse::*,
        Shell::{FOLDERID_Pictures, SHGetKnownFolderPath},
    },
};

pub const WIN: u8 = 1;
pub const CTRL: u8 = 2;
pub const ALT: u8 = 4;
pub const SHIFT: u8 = 8;

/// A key plus the exact set of modifiers that must be held with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hotkey {
    pub mods: u8,
    pub vk: u16,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub hotkeys: Vec<Hotkey>,
    /// None: Pictures\Screenshots.
    pub save_dir: Option<PathBuf>,
    pub auto_save: bool,
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { hotkeys: default_hotkeys(), save_dir: None, auto_save: false, auto_update: true }
    }
}

pub fn default_hotkeys() -> Vec<Hotkey> {
    vec![Hotkey { mods: WIN | SHIFT, vk: b'S' as u16 }, Hotkey { mods: 0, vk: VK_SNAPSHOT }]
}

static SETTINGS: LazyLock<RwLock<Settings>> = LazyLock::new(|| RwLock::new(load()));

fn path() -> PathBuf {
    data_dir().join("settings.json")
}

fn load() -> Settings {
    let Ok(text) = fs::read_to_string(path()) else { return Settings::default() };
    let v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            log(format!("settings.json is not valid JSON ({e}); using defaults"));
            return Settings::default();
        }
    };
    let mut s = Settings::default();
    if let Some(list) = v["hotkeys"].as_array() {
        s.hotkeys = list
            .iter()
            .filter_map(|h| {
                let text = h.as_str()?;
                Hotkey::parse(text).or_else(|| {
                    log(format!("settings.json: ignoring unknown hotkey {text:?}"));
                    None
                })
            })
            .collect();
    }
    s.save_dir = v["save_dir"].as_str().filter(|d| !d.is_empty()).map(PathBuf::from);
    s.auto_save = v["auto_save"].as_bool().unwrap_or(false);
    s.auto_update = v["auto_update"].as_bool().unwrap_or(true);
    s
}

/// Read the settings (cheap: an uncontended read lock).
pub fn with<T>(f: impl FnOnce(&Settings) -> T) -> T {
    f(&SETTINGS.read().unwrap_or_else(|e| e.into_inner()))
}

pub fn get() -> Settings {
    with(Settings::clone)
}

/// Change the settings and write them to disk.
pub fn update(f: impl FnOnce(&mut Settings)) {
    let snapshot = {
        let mut s = SETTINGS.write().unwrap_or_else(|e| e.into_inner());
        f(&mut s);
        s.clone()
    };
    let v = json!({
        "hotkeys": snapshot.hotkeys.iter().map(Hotkey::to_string).collect::<Vec<_>>(),
        "save_dir": snapshot.save_dir.as_ref().map(|d| d.to_string_lossy().into_owned()),
        "auto_save": snapshot.auto_save,
        "auto_update": snapshot.auto_update,
    });
    let text = serde_json::to_string_pretty(&v).expect("settings serialize");
    let (p, tmp) = (path(), data_dir().join("settings.json.tmp"));
    let r = fs::create_dir_all(data_dir()).and_then(|_| fs::write(&tmp, text)).and_then(|_| fs::rename(&tmp, &p));
    if let Err(e) = r {
        log(format!("could not write {}: {e}", p.display()));
    }
}

/// Where screenshots are saved.
pub fn save_dir() -> PathBuf {
    with(|s| s.save_dir.clone()).unwrap_or_else(default_save_dir)
}

pub fn default_save_dir() -> PathBuf {
    let pictures = unsafe {
        let mut p = null_mut();
        if SHGetKnownFolderPath(&FOLDERID_Pictures, 0, null_mut(), &mut p) != 0 || p.is_null() {
            None
        } else {
            let len = (0..).take_while(|&i| *p.add(i) != 0).count();
            let dir = PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
            CoTaskMemFree(p as _);
            Some(dir)
        }
    };
    pictures.unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Pictures")).join("Screenshots")
}

const NAMED: &[(u16, &str)] = &[
    (VK_SNAPSHOT, "PrintScreen"),
    (VK_PAUSE, "Pause"),
    (VK_SCROLL, "ScrollLock"),
    (VK_INSERT, "Insert"),
    (VK_DELETE, "Delete"),
    (VK_HOME, "Home"),
    (VK_END, "End"),
    (VK_PRIOR, "PageUp"),
    (VK_NEXT, "PageDown"),
    (VK_UP, "Up"),
    (VK_DOWN, "Down"),
    (VK_LEFT, "Left"),
    (VK_RIGHT, "Right"),
    (VK_SPACE, "Space"),
    (VK_TAB, "Tab"),
    (VK_RETURN, "Enter"),
    (VK_BACK, "Backspace"),
    (VK_ESCAPE, "Esc"),
    (VK_APPS, "Menu"),
    (VK_OEM_3, "`"),
    (VK_OEM_MINUS, "-"),
    (VK_OEM_PLUS, "="),
    (VK_OEM_4, "["),
    (VK_OEM_6, "]"),
    (VK_OEM_5, "\\"),
    (VK_OEM_1, ";"),
    (VK_OEM_7, "'"),
    (VK_OEM_COMMA, ","),
    (VK_OEM_PERIOD, "."),
    (VK_OEM_2, "/"),
];

fn key_name(vk: u16) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        _ if (VK_F1..=VK_F24).contains(&vk) => format!("F{}", vk - VK_F1 + 1),
        _ if (VK_NUMPAD0..=VK_NUMPAD9).contains(&vk) => format!("Num{}", vk - VK_NUMPAD0),
        _ => NAMED.iter().find(|(v, _)| *v == vk).map_or_else(|| format!("#{vk:02X}"), |(_, n)| n.to_string()),
    }
}

fn key_from(name: &str) -> Option<u16> {
    let up = name.to_ascii_uppercase();
    let b = up.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0] as u16);
    }
    if let Some(n) = up.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(VK_F1 + n - 1);
    }
    if let Some(n) = up.strip_prefix("NUM").and_then(|n| n.parse::<u16>().ok()).filter(|n| *n <= 9) {
        return Some(VK_NUMPAD0 + n);
    }
    if let Some(hex) = name.strip_prefix('#') {
        return u16::from_str_radix(hex, 16).ok().filter(|v| (1..0xFF).contains(v));
    }
    let aliases = [("PRTSC", VK_SNAPSHOT), ("PRINT", VK_SNAPSHOT), ("PRTSCN", VK_SNAPSHOT), ("ESCAPE", VK_ESCAPE), ("RETURN", VK_RETURN)];
    NAMED
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(name))
        .map(|(v, _)| *v)
        .or_else(|| aliases.iter().find(|(n, _)| *n == up).map(|(_, v)| *v))
}

pub fn is_modifier(vk: u16) -> bool {
    matches!(
        vk,
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN
    )
}

impl Hotkey {
    pub fn parse(text: &str) -> Option<Hotkey> {
        let mut mods = 0;
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        // "Ctrl++" style is not supported; the last part is the key.
        let (key, modifiers) = parts.split_last()?;
        for m in modifiers {
            mods |= match m.to_ascii_lowercase().as_str() {
                "win" | "windows" | "meta" | "super" => WIN,
                "ctrl" | "control" => CTRL,
                "alt" => ALT,
                "shift" => SHIFT,
                _ => return None,
            };
        }
        Some(Hotkey { mods, vk: key_from(key)? })
    }

    /// Why this combination cannot be a hotkey, if it cannot.
    pub fn problem(&self) -> Option<&'static str> {
        if is_modifier(self.vk) {
            return Some("Add a key to the modifiers");
        }
        // A bare (or Shift+) typing key would stop that key from typing.
        let typing = matches!(self.vk, 0x30..=0x39 | 0x41..=0x5A | VK_SPACE | VK_TAB | VK_RETURN | VK_BACK | VK_ESCAPE)
            || (VK_NUMPAD0..=VK_DIVIDE).contains(&self.vk)
            || (VK_OEM_1..=VK_OEM_8).contains(&self.vk)
            || (VK_PRIOR..=VK_DOWN).contains(&self.vk)
            || self.vk == VK_DELETE
            || self.vk == VK_INSERT;
        if typing && self.mods & (WIN | CTRL | ALT) == 0 {
            return Some("Hold Win, Ctrl or Alt with that key");
        }
        if self.mods == 0 && self.vk == VK_ESCAPE {
            return Some("Esc can't be a shortcut");
        }
        None
    }

    pub fn label(&self) -> String {
        self.parts().join("+")
    }

    /// The keys to show, e.g. ["Win", "Shift", "S"].
    pub fn parts(&self) -> Vec<String> {
        let mut out: Vec<String> = [(WIN, "Win"), (CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift")]
            .iter()
            .filter(|(bit, _)| self.mods & bit != 0)
            .map(|(_, name)| name.to_string())
            .collect();
        out.push(if self.vk == VK_SNAPSHOT { "Print Screen".into() } else { key_name(self.vk) });
        out
    }
}

impl std::fmt::Display for Hotkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (bit, name) in [(WIN, "Win"), (CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift")] {
            if self.mods & bit != 0 {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&key_name(self.vk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for text in ["Win+Shift+S", "PrintScreen", "Ctrl+Alt+F12", "Alt+Num5", "Win+/", "Ctrl+Shift+#C1"] {
            assert_eq!(Hotkey::parse(text).unwrap().to_string(), text);
        }
        assert_eq!(Hotkey::parse("shift + win + s").unwrap(), Hotkey { mods: WIN | SHIFT, vk: b'S' as u16 });
        assert_eq!(Hotkey::parse("prtsc").unwrap().vk, VK_SNAPSHOT);
        assert!(Hotkey::parse("Hyper+S").is_none());
        assert!(Hotkey::parse("Ctrl+Nope").is_none());
    }

    #[test]
    fn typing_keys_need_a_modifier() {
        assert!(Hotkey::parse("S").unwrap().problem().is_some());
        assert!(Hotkey::parse("Shift+S").unwrap().problem().is_some());
        assert!(Hotkey::parse("Ctrl+Shift+S").unwrap().problem().is_none());
        assert!(Hotkey::parse("PrintScreen").unwrap().problem().is_none());
        assert!(Hotkey::parse("F9").unwrap().problem().is_none());
    }
}
