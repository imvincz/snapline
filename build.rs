//! Embeds the app icon, version info and manifest in snapline.exe, so
//! Explorer, the Start menu, Task Manager and Installed apps show them.
//!
//! Writes a compiled resource (.res) file directly and hands it to the MSVC
//! linker: no rc.exe or resource crate needed.

#[path = "src/icon_art.rs"]
mod icon_art;

use std::{env, fs, path::PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
const LANG_EN_US: u16 = 0x0409;
/// Every size Windows asks for, up to the 256 px of large Explorer views.
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Snapline" version="1.0.0.0" processorArchitecture="amd64"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon_art.rs");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return; // .res input is an MSVC linker feature
    }
    let mut res = Vec::new();
    // A .res file starts with an empty entry.
    resource(&mut res, 0, 0, 0, &[]);

    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes()); // reserved
    group.extend(1u16.to_le_bytes()); // type: icon
    group.extend((SIZES.len() as u16).to_le_bytes());
    for (i, &n) in SIZES.iter().enumerate() {
        let image = if n >= 256 { png(n) } else { dib(n) };
        let id = i as u16 + 1;
        group.push(if n >= 256 { 0 } else { n as u8 }); // width; 0 means 256
        group.push(if n >= 256 { 0 } else { n as u8 });
        group.extend([0, 0]); // colors, reserved
        group.extend(1u16.to_le_bytes()); // planes
        group.extend(32u16.to_le_bytes()); // bits per pixel
        group.extend((image.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
        resource(&mut res, RT_ICON, id, LANG_EN_US, &image);
    }
    // Group 1 is the exe's own icon (Explorer shows the first group).
    resource(&mut res, RT_GROUP_ICON, 1, LANG_EN_US, &group);
    resource(&mut res, RT_VERSION, 1, LANG_EN_US, &version_info());
    resource(&mut res, RT_MANIFEST, 1, LANG_EN_US, MANIFEST.as_bytes());

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("snapline.res");
    fs::write(&out, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// One entry of a .res file, with a numeric type and name.
fn resource(out: &mut Vec<u8>, kind: u16, id: u16, lang: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // header size
    out.extend([0xFF, 0xFF]);
    out.extend(kind.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(id.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // data version
    out.extend(0x1030u16.to_le_bytes()); // moveable, pure, discardable
    out.extend(lang.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // version
    out.extend(0u32.to_le_bytes()); // characteristics
    out.extend(data);
    pad4(out);
}

fn pad4(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

/// An icon image as a DIB: 32-bit BGRA bottom-up, then an empty AND mask.
fn dib(n: u32) -> Vec<u8> {
    let rgba = icon_art::rgba(n);
    let mask_row = (n as usize).div_ceil(32) * 4;
    let mut v = Vec::new();
    v.extend(40u32.to_le_bytes());
    v.extend((n as i32).to_le_bytes());
    v.extend((2 * n as i32).to_le_bytes()); // color + mask
    v.extend(1u16.to_le_bytes());
    v.extend(32u16.to_le_bytes());
    v.extend(0u32.to_le_bytes()); // BI_RGB
    v.extend((n * n * 4 + (mask_row * n as usize) as u32).to_le_bytes());
    v.extend([0u8; 16]);
    for row in rgba.chunks_exact(n as usize * 4).rev() {
        for p in row.as_chunks::<4>().0 {
            v.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    v.extend(vec![0u8; mask_row * n as usize]);
    v
}

fn png(n: u32) -> Vec<u8> {
    let mut v = Vec::new();
    let mut e = png::Encoder::new(&mut v, n, n);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::High);
    let mut w = e.write_header().unwrap();
    w.write_image_data(&icon_art::rgba(n)).unwrap();
    w.finish().unwrap();
    v
}

/// VS_VERSIONINFO: what Explorer's Details tab and Task Manager show.
fn version_info() -> Vec<u8> {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let parts: Vec<u16> = version.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    let (major, minor, patch) = (parts[0] as u32, parts[1] as u32, parts[2] as u32);
    let mut fixed = Vec::new();
    for v in [
        0xFEEF04BDu32,          // signature
        0x0001_0000,            // struct version
        major << 16 | minor,    // file version
        patch << 16,
        major << 16 | minor,    // product version
        patch << 16,
        0x3F,                   // flags mask
        0,                      // flags
        0x0004_0004,            // VOS_NT_WINDOWS32
        1,                      // VFT_APP
        0,
        0,
        0,
    ] {
        fixed.extend(v.to_le_bytes());
    }
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "imvincz"),
        ("FileDescription", "Snapline"),
        ("FileVersion", version.as_str()),
        ("InternalName", "snapline"),
        ("LegalCopyright", "Copyright (c) 2026 imvincz. MIT License."),
        ("OriginalFilename", "snapline.exe"),
        ("ProductName", "Snapline"),
        ("ProductVersion", version.as_str()),
    ]
    .iter()
    .map(|(k, v)| {
        let value = utf16z(v);
        block(k, 1, &value, (value.len() / 2) as u16, &[])
    })
    .collect();
    let table = block("040904B0", 1, &[], 0, &strings);
    let string_info = block("StringFileInfo", 1, &[], 0, &[table]);
    let translation: Vec<u8> = [0x0409u16, 0x04B0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let var = block("Translation", 0, &translation, 4, &[]);
    let var_info = block("VarFileInfo", 1, &[], 0, &[var]);
    block("VS_VERSION_INFO", 0, &fixed, fixed.len() as u16, &[string_info, var_info])
}

/// A version-info block: header, key, value and children, each 4-aligned.
fn block(key: &str, kind: u16, value: &[u8], value_len: u16, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend(utf16z(key));
    pad4(&mut b);
    b.extend(value);
    for child in children {
        pad4(&mut b);
        b.extend(child);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b[2..4].copy_from_slice(&value_len.to_le_bytes());
    b[4..6].copy_from_slice(&kind.to_le_bytes());
    b
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect()
}
