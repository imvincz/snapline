//! Snapline: a fast, resident screen snipper for Windows.
//!
//! Threads: the UI thread owns every window; a hotkey thread runs only the
//! low-level keyboard hook (it posts and returns, so Windows never drops it);
//! a capture thread owns the D3D11/DXGI objects, which take ~300 ms to build
//! and are therefore built once, off the UI thread.

// Win32 handles (HWND, HINSTANCE, ...) are raw pointers in windows-sys but
// opaque IDs to us: they are passed to the OS, never dereferenced.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod annot;
pub mod app;
pub mod capture;
pub mod clipboard;
pub mod editor;
pub mod hook;
pub mod icons;
pub mod icon;
pub mod icon_art;
pub mod install;
pub mod overlay;
pub mod settings;
pub mod settings_ui;
pub mod setup;
pub mod surface;
pub mod update;
pub mod util;
