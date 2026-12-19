//! Desktop capture and the GPU overlay renderer.
//!
//! DXGI Desktop Duplication hands us each monitor as a GPU texture (~15 ms,
//! dominated by waiting one vsync for a fresh frame). The fast path never
//! brings those 66 MB (2x 4K) to the CPU: Direct2D draws the frozen, dimmed
//! screen into a swap chain on the overlay window, and only the selected
//! region is read back. The slow path (CPU readback into GDI bitmaps, or GDI
//! BitBlt) covers everything else: HDR or rotated outputs, a second GPU, a
//! driver error.
//!
//! All D3D/D2D objects live on this one thread. The device takes ~300 ms to
//! create, so it is built ahead of time; the UI thread never waits for that.

use crate::{
    overlay::{label_rect, ring},
    surface::{Image, Rect},
    util::{log, trace},
};
use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{D2DERR_RECREATE_TARGET, HWND},
    Graphics::{
        Direct2D::{Common::*, *},
        Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
        Direct3D11::*,
        DirectWrite::*,
        Dxgi::{Common::*, *},
    },
};
use windows::core::{Interface, w};

/// Destination memory for a CPU capture: two top-down BGRA buffers covering
/// `area` (virtual desktop coordinates). `dim` receives the darkened copy the
/// overlay shows outside the selection, written in the same pass.
#[derive(Clone, Copy)]
pub struct Target {
    pub addr: usize,
    pub dim: usize,
    pub stride: usize,
    pub area: Rect,
}

/// The overlay's darkening: 62.5% brightness, opaque.
#[inline(always)]
pub fn darken(p: u32) -> u32 {
    0xFF00_0000 | (((p >> 1) & 0x7F7F7F) + ((p >> 3) & 0x1F1F1F))
}
const DIM_ALPHA: f32 = 0.375;

/// What the GPU overlay needs to draw its first frame.
pub struct Scene {
    pub hwnd: isize,
    pub area: Rect,
    /// Monitors DXGI could not capture, grabbed with GDI (desk-local rects).
    pub uploads: Vec<(Rect, Image)>,
    pub label: (i32, i32),
    pub gap: i32,
    pub font_px: f32,
}

enum Req {
    Capture(Target, Sender<Vec<isize>>),
    Freeze(Rect, Sender<Vec<isize>>),
    Show(Scene, Sender<Result<(), String>>),
    Render(Option<Rect>),
    Crop(Rect, Sender<Option<Image>>),
    Release,
    Reset,
}

/// The capture thread did not answer in time. It may still write into a
/// CPU target later, so the caller must abandon (leak) that memory.
#[derive(Debug)]
pub struct Hung;

/// Cheap handle the overlay uses to request redraws.
#[derive(Clone)]
pub struct Renderer(Sender<Req>);

impl Renderer {
    pub fn render(&self, sel: Option<Rect>) {
        let _ = self.0.send(Req::Render(sel));
    }
    /// Drop the swap chain and frozen frames (frees their video memory).
    pub fn release(&self) {
        let _ = self.0.send(Req::Release);
    }
}

pub struct Capturer {
    tx: Sender<Req>,
}

impl Capturer {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("snapline-capture".into())
            .spawn(move || worker(rx))
            .expect("spawn capture thread");
        let _ = tx.send(Req::Reset); // build the device now, not on the first snip
        Self { tx }
    }

    pub fn renderer(&self) -> Renderer {
        Renderer(self.tx.clone())
    }

    /// Displays changed: drop and rebuild the DXGI objects in the background.
    pub fn reset(&self) {
        let _ = self.tx.send(Req::Reset);
    }

    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> Req, timeout: Duration) -> Result<T, Hung> {
        let (reply, rx) = mpsc::channel();
        self.tx.send(make(reply)).map_err(|_| Hung)?;
        match rx.recv_timeout(timeout) {
            Ok(v) => Ok(v),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Err(Hung),
        }
    }

    /// CPU path: read every monitor DXGI can serve into `t`. Returns the
    /// HMONITORs written; the caller fills in the rest with GDI.
    pub fn capture(&self, t: Target, timeout: Duration) -> Result<Vec<isize>, Hung> {
        self.ask(|r| Req::Capture(t, r), timeout)
    }

    /// GPU path: grab fresh frames of the monitors in `area` and keep them in
    /// video memory. Returns the HMONITORs held.
    pub fn freeze(&self, area: Rect, timeout: Duration) -> Result<Vec<isize>, Hung> {
        self.ask(|r| Req::Freeze(area, r), timeout)
    }

    /// Create the overlay's swap chain and present the first (unselected) frame.
    pub fn show(&self, scene: Scene, timeout: Duration) -> Result<(), String> {
        self.ask(|r| Req::Show(scene, r), timeout).unwrap_or_else(|_| Err("capture thread did not answer".into()))
    }

    /// Read back `r` (desk-local) of the frozen frame.
    pub fn crop(&self, r: Rect, timeout: Duration) -> Option<Image> {
        self.ask(|tx| Req::Crop(r, tx), timeout).ok().flatten()
    }
}

fn worker(rx: Receiver<Req>) {
    let mut dx: Option<Dx> = None;
    let mut next: Option<Req> = None;
    loop {
        let req = match next.take() {
            Some(r) => r,
            None => match rx.recv() {
                Ok(r) => r,
                Err(_) => return,
            },
        };
        let ok = dx.as_ref().is_some_and(|d| !d.broken && unsafe { d.factory.IsCurrent() }.as_bool());
        let mut rebuild = false;
        match req {
            Req::Reset => {
                dx = None;
                rebuild = true;
            }
            Req::Capture(t, reply) => {
                let _ = reply.send(if ok { dx.as_mut().unwrap().capture(t) } else { Vec::new() });
                rebuild = !ok;
            }
            Req::Freeze(area, reply) => {
                let _ = reply.send(if ok { dx.as_mut().unwrap().freeze(area) } else { Vec::new() });
                rebuild = !ok;
            }
            Req::Show(scene, reply) => {
                let r = match dx.as_mut() {
                    Some(d) => d.show(scene).map_err(|e| {
                        d.broken |= fatal(&e);
                        e.to_string()
                    }),
                    None => Err("no GPU device".into()),
                };
                let _ = reply.send(r);
            }
            Req::Render(mut sel) => {
                // Only the newest selection matters; skip stale ones.
                while let Ok(r) = rx.try_recv() {
                    match r {
                        Req::Render(s) => sel = s,
                        other => {
                            next = Some(other);
                            break;
                        }
                    }
                }
                if let Some(d) = dx.as_mut()
                    && let Err(e) = d.render(sel)
                {
                    log(format!("render: {e}"));
                    d.broken |= fatal(&e);
                }
            }
            Req::Crop(r, reply) => {
                let img = dx.as_mut().and_then(|d| d.crop(r).inspect_err(|e| log(format!("crop {r:?}: {e}"))).ok());
                let _ = reply.send(img);
            }
            Req::Release => {
                if let Some(d) = dx.as_mut() {
                    d.scene = None;
                    d.frames.clear();
                }
            }
        }
        if dx.as_ref().is_some_and(|d| d.broken) {
            dx = None;
            rebuild = true;
        }
        if rebuild && next.is_none() {
            // Coalesce bursts of display-change notifications into one rebuild.
            while let Ok(r) = rx.try_recv() {
                match r {
                    Req::Reset | Req::Render(_) | Req::Release => {}
                    other => {
                        next = Some(other);
                        break;
                    }
                }
            }
            let t = Instant::now();
            match Dx::build() {
                Ok(d) => {
                    log(format!("dxgi ready in {:.0?}: {} output(s)", t.elapsed(), d.outputs()));
                    dx = Some(d);
                }
                Err(e) => log(format!("dxgi unavailable, using GDI: {e}")),
            }
        }
    }
}

struct Output {
    output: IDXGIOutput1,
    monitor: isize,
    rect: Rect,
    staging: Option<ID3D11Texture2D>,
}

struct Adapter {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    outputs: Vec<Output>,
}

struct D2d {
    dc: ID2D1DeviceContext,
    dwrite: IDWriteFactory,
    dim: ID2D1SolidColorBrush,
    white: ID2D1SolidColorBrush,
    label_bg: ID2D1SolidColorBrush,
    format: Option<(f32, IDWriteTextFormat)>,
}

/// A frozen monitor image in video memory (virtual-desktop rect).
struct Frame {
    rect: Rect,
    tex: ID3D11Texture2D,
}

struct Live {
    swap: IDXGISwapChain1,
    target: ID2D1Bitmap1,
    area: Rect,
    bitmaps: Vec<(Rect, ID2D1Bitmap1)>,
    uploads: Vec<(Rect, Image)>,
    label: (i32, i32),
    gap: i32,
}

struct Dx {
    factory: IDXGIFactory1,
    adapters: Vec<Adapter>,
    /// The adapter the GPU overlay runs on: the one driving the most pixels.
    main: usize,
    d2d: Option<D2d>,
    frames: Vec<Frame>,
    scene: Option<Live>,
    broken: bool,
}

fn fatal(e: &windows::core::Error) -> bool {
    [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_ACCESS_LOST, D2DERR_RECREATE_TARGET].contains(&e.code())
}

fn rectf(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x as f32, top: r.y as f32, right: r.right() as f32, bottom: r.bottom() as f32 }
}

fn bitmap_props(options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        ..Default::default()
    }
}

impl Dx {
    fn outputs(&self) -> usize {
        self.adapters.iter().map(|a| a.outputs.len()).sum()
    }

    fn build() -> windows::core::Result<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut adapters = Vec::new();
        let mut ai = 0;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(ai) } {
            ai += 1;
            let desc = unsafe { adapter.GetDesc1()? };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let mut outputs = Vec::new();
            let mut oi = 0;
            while let Ok(output) = unsafe { adapter.EnumOutputs(oi) } {
                oi += 1;
                let d = unsafe { output.GetDesc()? };
                let r = d.DesktopCoordinates;
                let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
                if !d.AttachedToDesktop.as_bool() || rect.is_empty() {
                    continue;
                }
                // Duplication returns rotated displays unrotated, and HDR
                // displays as untonemapped FP16; GDI handles both correctly.
                let rotated = !matches!(d.Rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED);
                let hdr = output
                    .cast::<IDXGIOutput6>()
                    .and_then(|o| unsafe { o.GetDesc1() })
                    .is_ok_and(|d1| d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
                if rotated || hdr {
                    log(format!("output {rect:?}: rotated={rotated} hdr={hdr}, using GDI"));
                    continue;
                }
                outputs.push(Output { output: output.cast()?, monitor: d.Monitor.0 as isize, rect, staging: None });
            }
            if outputs.is_empty() {
                continue;
            }
            let (mut device, mut ctx) = (None, None);
            let created = unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                )
            };
            match (created, device, ctx) {
                (Ok(()), Some(device), Some(ctx)) => adapters.push(Adapter { device, ctx, outputs }),
                (r, ..) => log(format!("D3D11CreateDevice failed on adapter {ai}: {r:?}")),
            }
        }
        let main = (0..adapters.len())
            .max_by_key(|&i| adapters[i].outputs.iter().map(|o| o.rect.area()).sum::<i64>())
            .unwrap_or(0);
        Ok(Self { factory, adapters, main, d2d: None, frames: Vec::new(), scene: None, broken: false })
    }

    /// Start duplications for every output (of adapter `only`, if given) that
    /// intersects `area`, then wait for one real frame from each and hand it
    /// to `take`. Returns the (adapter, output) pairs taken.
    fn acquire_all(
        &mut self,
        area: Rect,
        only: Option<usize>,
        mut take: impl FnMut(&mut Adapter, usize, &ID3D11Texture2D) -> windows::core::Result<bool>,
    ) -> Vec<(usize, usize)> {
        // Start every duplication first so all outputs wait for the same vsync.
        let mut dups = Vec::new();
        for (ai, a) in self.adapters.iter().enumerate() {
            if only.is_some_and(|o| o != ai) {
                continue;
            }
            for (oi, o) in a.outputs.iter().enumerate() {
                if o.rect.intersect(area).is_none() {
                    continue;
                }
                match unsafe { o.output.DuplicateOutput(&a.device) } {
                    Ok(d) => dups.push((ai, oi, d)),
                    Err(e) => {
                        log(format!("DuplicateOutput {:?}: {e}", o.rect));
                        self.broken |= fatal(&e);
                    }
                }
            }
        }
        // A fresh duplication's first frames can be pointer-only (black image);
        // wait for one that carries a present, but never past the deadline.
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut got = Vec::new();
        for (ai, oi, dup) in &dups {
            let a = &mut self.adapters[*ai];
            let rect = a.outputs[*oi].rect;
            let taken = acquire(dup, deadline, |tex| {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { tex.GetDesc(&mut desc) };
                if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width as i32 != rect.w || desc.Height as i32 != rect.h {
                    log(format!("unexpected frame {}x{} {:?} for {rect:?}", desc.Width, desc.Height, desc.Format));
                    return Ok(false);
                }
                take(a, *oi, tex)
            });
            match taken {
                Ok(true) => got.push((*ai, *oi)),
                Ok(false) => log(format!("no frame from {rect:?} before the deadline")),
                Err(e) => {
                    log(format!("AcquireNextFrame {rect:?}: {e}"));
                    self.broken |= fatal(&e);
                }
            }
        }
        got
    }

    fn capture(&mut self, t: Target) -> Vec<isize> {
        let t0 = Instant::now();
        let staged = self.acquire_all(t.area, None, |a, oi, tex| {
            let o = &mut a.outputs[oi];
            if o.staging.is_none() {
                o.staging = Some(texture(&a.device, o.rect, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32)?);
            }
            unsafe { a.ctx.CopyResource(o.staging.as_ref().unwrap(), tex) };
            Ok(true)
        });
        for a in &self.adapters {
            unsafe { a.ctx.Flush() };
        }
        let t_acq = t0.elapsed();
        // Map each output in turn and copy it on worker threads while the
        // next output's readback is still finishing.
        let mut maps = Vec::new();
        let adapters = &self.adapters;
        let broken = &mut self.broken;
        thread::scope(|s| {
            for &(ai, oi) in &staged {
                let (a, o) = (&adapters[ai], &adapters[ai].outputs[oi]);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                match unsafe { a.ctx.Map(o.staging.as_ref().unwrap(), 0, D3D11_MAP_READ, 0, Some(&mut m)) } {
                    Ok(()) => {
                        maps.push((ai, oi));
                        let (src, pitch, rect) = (m.pData as usize, m.RowPitch as usize, o.rect);
                        let Some(r) = rect.intersect(t.area) else { continue };
                        let band = (r.h + 3) / 4;
                        for b in 0..4 {
                            let rows = Rect::new(r.x, r.y + b * band, r.w, band.min(r.h - b * band));
                            if !rows.is_empty() {
                                s.spawn(move || copy_rows(src, pitch, rect, rows, t));
                            }
                        }
                    }
                    Err(e) => {
                        log(format!("Map {:?}: {e}", o.rect));
                        *broken |= fatal(&e);
                    }
                }
            }
        });
        trace(format!("cpu capture: acquire {t_acq:.1?} readback+copy {:.1?}", t0.elapsed() - t_acq));
        maps.into_iter()
            .map(|(ai, oi)| {
                let a = &self.adapters[ai];
                unsafe { a.ctx.Unmap(a.outputs[oi].staging.as_ref().unwrap(), 0) };
                a.outputs[oi].monitor
            })
            .collect()
    }

    fn freeze(&mut self, area: Rect) -> Vec<isize> {
        self.scene = None;
        self.frames.clear();
        if self.adapters.is_empty() {
            return Vec::new();
        }
        let mut frames = Vec::new();
        let got = self.acquire_all(area, Some(self.main), |a, oi, tex| {
            let rect = a.outputs[oi].rect;
            let frame = texture(&a.device, rect, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0)?;
            unsafe { a.ctx.CopyResource(&frame, tex) };
            frames.push(Frame { rect, tex: frame });
            Ok(true)
        });
        self.frames = frames;
        got.into_iter().map(|(ai, oi)| self.adapters[ai].outputs[oi].monitor).collect()
    }

    fn d2d(&mut self) -> windows::core::Result<&mut D2d> {
        if self.d2d.is_none() {
            let a = &self.adapters[self.main];
            let factory: ID2D1Factory1 = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
            let device = unsafe { factory.CreateDevice(&a.device.cast::<IDXGIDevice>()?)? };
            let dc = unsafe { device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
            unsafe { dc.SetDpi(96.0, 96.0) };
            let brush = |r, g, b, a| unsafe { dc.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None) };
            self.d2d = Some(D2d {
                dim: brush(0.0, 0.0, 0.0, DIM_ALPHA)?,
                white: brush(1.0, 1.0, 1.0, 1.0)?,
                label_bg: brush(24.0 / 255.0, 24.0 / 255.0, 27.0 / 255.0, 1.0)?,
                dwrite: unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? },
                format: None,
                dc,
            });
        }
        Ok(self.d2d.as_mut().unwrap())
    }

    fn show(&mut self, s: Scene) -> windows::core::Result<()> {
        if self.adapters.is_empty() {
            return Err(DXGI_ERROR_NOT_FOUND.into());
        }
        self.scene = None;
        let t0 = Instant::now();
        let device = self.adapters[self.main].device.clone();
        let factory: IDXGIFactory2 = self.factory.cast()?;
        let frames: Vec<(Rect, ID3D11Texture2D)> = self.frames.iter().map(|f| (f.rect, f.tex.clone())).collect();
        let d2d = self.d2d()?;
        let max = unsafe { d2d.dc.GetMaximumBitmapSize() } as i32;
        if s.area.w > max || s.area.h > max {
            return Err(windows::core::Error::new(DXGI_ERROR_UNSUPPORTED, format!("desktop exceeds {max}px")));
        }
        if d2d.format.as_ref().is_none_or(|(px, _)| *px != s.font_px) {
            let f = unsafe {
                d2d.dwrite.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    s.font_px,
                    w!("en-us"),
                )?
            };
            unsafe {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            d2d.format = Some((s.font_px, f));
        }
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: s.area.w as u32,
            Height: s.area.h as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let hwnd = HWND(s.hwnd as *mut _);
        let swap = unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None::<&IDXGIOutput>)? };
        unsafe { factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)? };
        let back: IDXGISurface = unsafe { swap.GetBuffer(0)? };
        let target = unsafe {
            d2d.dc.CreateBitmapFromDxgiSurface(&back, Some(&bitmap_props(D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)))?
        };
        let mut bitmaps = Vec::new();
        for (rect, tex) in &frames {
            let surf: IDXGISurface = tex.cast()?;
            let bmp = unsafe { d2d.dc.CreateBitmapFromDxgiSurface(&surf, Some(&bitmap_props(D2D1_BITMAP_OPTIONS_NONE)))? };
            bitmaps.push((rect.offset(-s.area.x, -s.area.y), bmp));
        }
        for (rect, img) in &s.uploads {
            let size = D2D_SIZE_U { width: img.w as u32, height: img.h as u32 };
            let bmp = unsafe {
                d2d.dc.CreateBitmap(size, Some(img.px.as_ptr().cast()), img.w as u32 * 4, &bitmap_props(D2D1_BITMAP_OPTIONS_NONE))?
            };
            bitmaps.push((*rect, bmp));
        }
        self.scene = Some(Live { swap, target, area: s.area, bitmaps, uploads: s.uploads, label: s.label, gap: s.gap });
        let t_setup = t0.elapsed();
        self.render(None)?;
        trace(format!("gpu show: setup {t_setup:.1?} first frame {:.1?}", t0.elapsed() - t_setup));
        Ok(())
    }

    fn render(&mut self, sel: Option<Rect>) -> windows::core::Result<()> {
        let (Some(live), Some(d2d)) = (&self.scene, &self.d2d) else { return Ok(()) };
        let (w, h) = (live.area.w, live.area.h);
        let dc = &d2d.dc;
        unsafe {
            dc.SetTarget(&live.target);
            dc.BeginDraw();
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
            for (r, bmp) in &live.bitmaps {
                dc.DrawBitmap(bmp, Some(&rectf(*r)), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            }
            match sel {
                None => dc.FillRectangle(&rectf(Rect::new(0, 0, w, h)), &d2d.dim),
                Some(s) => {
                    for r in [
                        Rect::new(0, 0, w, s.y),
                        Rect::new(0, s.bottom(), w, h - s.bottom()),
                        Rect::new(0, s.y, s.x, s.h),
                        Rect::new(s.right(), s.y, w - s.right(), s.h),
                    ] {
                        if !r.is_empty() {
                            dc.FillRectangle(&rectf(r), &d2d.dim);
                        }
                    }
                    for side in ring(s) {
                        dc.FillRectangle(&rectf(side), &d2d.white);
                    }
                    let l = label_rect(s, w, live.label, live.gap);
                    dc.FillRectangle(&rectf(l), &d2d.label_bg);
                    if let Some((_, f)) = &d2d.format {
                        let text: Vec<u16> = format!("{} × {}", s.w, s.h).encode_utf16().collect();
                        dc.DrawText(&text, f, &rectf(l), &d2d.white, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
            }
            let drawn = dc.EndDraw(None, None);
            dc.SetTarget(None);
            drawn?;
            // Sync interval 0: never block this thread on vsync (a pending crop
            // would wait behind it); DWM shows the newest frame anyway.
            live.swap.Present(0, DXGI_PRESENT(0)).ok()
        }
    }

    fn crop(&mut self, r: Rect) -> windows::core::Result<Image> {
        let live = self.scene.as_ref().ok_or_else(|| windows::core::Error::from(DXGI_ERROR_INVALID_CALL))?;
        let origin = (live.area.x, live.area.y);
        let mut out = Image { w: r.w, h: r.h, px: vec![0xFF00_0000; r.area() as usize] };
        if !self.frames.is_empty() {
            let a = &self.adapters[self.main];
            let staging = texture(&a.device, r, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32)?;
            let mut copied = Vec::new();
            for f in &self.frames {
                let fr = f.rect.offset(-origin.0, -origin.1);
                let Some(i) = fr.intersect(r) else { continue };
                let src = D3D11_BOX {
                    left: (i.x - fr.x) as u32,
                    top: (i.y - fr.y) as u32,
                    front: 0,
                    right: (i.right() - fr.x) as u32,
                    bottom: (i.bottom() - fr.y) as u32,
                    back: 1,
                };
                unsafe {
                    a.ctx.CopySubresourceRegion(&staging, 0, (i.x - r.x) as u32, (i.y - r.y) as u32, 0, &f.tex, 0, Some(&src))
                };
                copied.push(i);
            }
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe { a.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))? };
            for i in copied {
                for y in i.y..i.bottom() {
                    let src = unsafe {
                        let p = (m.pData as *const u8).add((y - r.y) as usize * m.RowPitch as usize + (i.x - r.x) as usize * 4);
                        std::slice::from_raw_parts(p as *const u32, i.w as usize)
                    };
                    let row = (y - r.y) as usize * r.w as usize + (i.x - r.x) as usize;
                    for (d, s) in out.px[row..row + i.w as usize].iter_mut().zip(src) {
                        *d = s | 0xFF00_0000;
                    }
                }
            }
            unsafe { a.ctx.Unmap(&staging, 0) };
        }
        for (ur, img) in &live.uploads {
            let Some(i) = ur.intersect(r) else { continue };
            for y in i.y..i.bottom() {
                let s = (y - ur.y) as usize * img.w as usize + (i.x - ur.x) as usize;
                let d = (y - r.y) as usize * r.w as usize + (i.x - r.x) as usize;
                out.px[d..d + i.w as usize].copy_from_slice(&img.px[s..s + i.w as usize]);
            }
        }
        Ok(out)
    }
}

fn texture(device: &ID3D11Device, r: Rect, usage: D3D11_USAGE, bind: u32, cpu: u32) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: r.w as u32,
        Height: r.h as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(|| DXGI_ERROR_INVALID_CALL.into())
}

/// Wait for a frame that carries a real present and hand it to `take`
/// before releasing it.
fn acquire(
    dup: &IDXGIOutputDuplication,
    deadline: Instant,
    take: impl FnOnce(&ID3D11Texture2D) -> windows::core::Result<bool>,
) -> windows::core::Result<bool> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res = None;
        match unsafe { dup.AcquireNextFrame(left.as_millis().max(1) as u32, &mut info, &mut res) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        if info.LastPresentTime == 0 {
            unsafe { dup.ReleaseFrame()? };
            continue;
        }
        let taken = match res {
            Some(r) => r.cast::<ID3D11Texture2D>().and_then(|t| take(&t)),
            None => Ok(false),
        };
        unsafe { dup.ReleaseFrame()? };
        return taken;
    }
}

/// Copy `rows` (virtual coords, inside `rect`) from a mapped output whose
/// top-left is `rect`, writing both the original and the darkened buffer.
fn copy_rows(src: usize, pitch: usize, rect: Rect, rows: Rect, t: Target) {
    let n = rows.w as usize;
    for y in rows.y..rows.bottom() {
        let s = src + (y - rect.y) as usize * pitch + (rows.x - rect.x) as usize * 4;
        let off = (y - t.area.y) as usize * t.stride + (rows.x - t.area.x) as usize * 4;
        unsafe {
            let s = std::slice::from_raw_parts(s as *const u32, n);
            let d = std::slice::from_raw_parts_mut((t.addr + off) as *mut u32, n);
            let k = std::slice::from_raw_parts_mut((t.dim + off) as *mut u32, n);
            d.copy_from_slice(s);
            for (k, p) in k.iter_mut().zip(s) {
                *k = darken(*p);
            }
        }
    }
}
