//! The preview/annotate window opened after each snip.
//!
//! Interactive drawing happens at display resolution on a downscaled copy,
//! so even a dual-4K snip stays smooth; the full-resolution image is only
//! composited when copying or saving.

use crate::{
    annot::{self, Kind, Pt, Shape, Tool},
    clipboard,
    overlay::force_foreground,
    settings,
    surface::{Image, Rect, Surface, bitmap_info},
    icons::{self, Icon, fill_circle, fill_round, stroke_circle},
    util::{log, monitor_at, now_stamp, rgb, trace, wide, x_of, y_of},
};
use std::{
    borrow::Cow,
    fs::{File, OpenOptions},
    io,
    io::BufWriter,
    path::{Path, PathBuf},
    ptr::null_mut,
    time::Instant,
};
use tiny_skia::PixmapMut;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    UI::{
        Controls::{Dialogs::*, WM_MOUSELEAVE},
        HiDpi::AdjustWindowRectExForDpi,
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};

pub const CLASS: &str = "SnaplineEditor";
const WM_APP_SAVED: u32 = WM_APP + 20;
const TIMER_AUTOCOPY: usize = 1;
const TIMER_STATUS: usize = 2;
const STYLE: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;

const COLORS: [[u8; 3]; 7] = [
    [255, 59, 48],
    [255, 149, 0],
    [255, 214, 10],
    [52, 199, 89],
    [10, 132, 255],
    [255, 255, 255],
    [24, 24, 24],
];
const BAR_BG: [u8; 3] = [32, 32, 34];
const INK: [u8; 3] = [232, 232, 236];
const OK: [u8; 3] = [110, 220, 140];
const FAIL: [u8; 3] = [255, 110, 100];
/// Toolbar height at 96 dpi.
const BAR: i32 = 40;
/// Text height as it appears in the editor, at 96 dpi.
const TEXT_PX: f32 = 22.0;
const WIN_BG: u32 = rgb(20, 20, 22);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Btn {
    Tool(Tool),
    /// Toggles filled rectangles and ellipses.
    Fill,
    Color(usize),
    Undo,
    Copy,
    Save,
}

impl Btn {
    fn icon(self) -> Option<Icon> {
        match self {
            Btn::Tool(Tool::Select) => Some(Icon::Select),
            Btn::Tool(Tool::Pen) => Some(Icon::Pen),
            Btn::Tool(Tool::Arrow) => Some(Icon::Arrow),
            Btn::Tool(Tool::Rect) => Some(Icon::Rect),
            Btn::Tool(Tool::Ellipse) => Some(Icon::Ellipse),
            Btn::Tool(Tool::Text) => Some(Icon::Text),
            Btn::Tool(Tool::Blur) => Some(Icon::Blur),
            Btn::Fill => Some(Icon::Fill),
            Btn::Undo => Some(Icon::Undo),
            Btn::Copy => Some(Icon::Copy),
            Btn::Save => Some(Icon::Save),
            Btn::Color(_) => None,
        }
    }
}

/// Tools in toolbar order, with their keys.
const TOOLS: [(Tool, u8); 7] = [
    (Tool::Select, b'V'),
    (Tool::Pen, b'P'),
    (Tool::Arrow, b'A'),
    (Tool::Rect, b'R'),
    (Tool::Ellipse, b'E'),
    (Tool::Text, b'T'),
    (Tool::Blur, b'B'),
];
/// Undo steps kept.
const HISTORY: usize = 200;

/// Moving a selected shape.
struct Drag {
    index: usize,
    start: Pt,
    orig: Shape,
    moved: bool,
}

pub struct Editor {
    hwnd: HWND,
    owner: HWND,
    img: Image,
    shapes: Vec<Shape>,
    /// Snapshots of `shapes` before each change, and after each undo.
    undo_stack: Vec<Vec<Shape>>,
    redo_stack: Vec<Vec<Shape>>,
    /// Index into `shapes` (Select tool).
    selected: Option<usize>,
    drag: Option<Drag>,
    /// Where the text being edited came from in `shapes`.
    editing: Option<usize>,
    /// New rectangles and ellipses are filled.
    fill: bool,
    /// The shape being drawn, or the text being typed.
    cur: Option<Shape>,
    /// `cur` is a text box taking keyboard input.
    typing: bool,
    /// The first half of a UTF-16 surrogate pair typed into a text box.
    high_surrogate: Option<u16>,
    tool: Tool,
    color: usize,
    stroke: f32,
    scale: f32,
    dw: i32,
    dh: i32,
    base: Surface,
    comp: Surface,
    bar: Option<Surface>,
    dpi: u32,
    tb_h: i32,
    img_x: i32,
    cw: i32,
    ch: i32,
    buttons: Vec<(Btn, Rect)>,
    hover: Option<Btn>,
    tracking: bool,
    clip_seq: u32,
    pending_copy: bool,
    /// A button briefly showing a result (check or cross) instead of its icon.
    flash: Option<(Btn, bool)>,
    bg: HBRUSH,
}

fn px(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

pub fn register(instance: HINSTANCE, icon: HICON) {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(proc),
        hInstance: instance,
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
}

/// Open an editor for `img`, centered on where it was snipped (`at`, screen coords).
pub fn open(owner: HWND, instance: HINSTANCE, icons: (HICON, HICON), img: Image, at: Rect, clip_seq: u32) -> io::Result<()> {
    let t0 = Instant::now();
    let (cx, cy) = (at.x + at.w / 2, at.y + at.h / 2);
    let mon = monitor_at(cx, cy);
    let dpi = mon.dpi;
    let mut frame = RECT::default();
    unsafe { AdjustWindowRectExForDpi(&mut frame, STYLE, 0, 0, dpi) };
    let (fw, fh) = (frame.right - frame.left, frame.bottom - frame.top);
    let tb_h = px(BAR, dpi);
    let max_w = (mon.work.w as f32 * 0.9) as i32 - fw;
    let max_h = (mon.work.h as f32 * 0.9) as i32 - fh - tb_h;
    let scale = 1f32.min(max_w as f32 / img.w as f32).min(max_h as f32 / img.h as f32).max(0.01);
    let dw = ((img.w as f32 * scale).round() as i32).max(1);
    let dh = ((img.h as f32 * scale).round() as i32).max(1);

    let mut base = Surface::new(dw, dh)?;
    if (dw, dh) == (img.w, img.h) {
        base.px_mut().copy_from_slice(&img.px);
    } else {
        unsafe {
            SetStretchBltMode(base.dc(), HALFTONE);
            SetBrushOrgEx(base.dc(), 0, 0, null_mut());
            let info = bitmap_info(img.w, img.h);
            StretchDIBits(base.dc(), 0, 0, dw, dh, 0, 0, img.w, img.h, img.px.as_ptr().cast(), &info, DIB_RGB_COLORS, SRCCOPY);
        }
    }
    let t_scale = t0.elapsed();
    let comp = Surface::new(dw, dh)?;
    let mut ed = Box::new(Editor {
        hwnd: null_mut(),
        owner,
        shapes: Vec::new(),
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
        selected: None,
        drag: None,
        editing: None,
        fill: false,
        cur: None,
        typing: false,
        high_surrogate: None,
        tool: Tool::Pen,
        color: 0,
        stroke: (4.0 * dpi as f32 / 96.0).round(),
        scale,
        dw,
        dh,
        base,
        comp,
        bar: None,
        dpi,
        tb_h,
        img_x: 0,
        cw: 0,
        ch: 0,
        buttons: Vec::new(),
        hover: None,
        tracking: false,
        clip_seq,
        pending_copy: false,
        flash: (clip_seq != 0).then_some((Btn::Copy, true)),
        bg: unsafe { CreateSolidBrush(WIN_BG) },
        img,
    });
    ed.set_dpi(dpi);
    ed.redraw();

    let mut r = RECT { left: 0, top: 0, right: ed.cw, bottom: ed.ch };
    unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, dpi) };
    let (ww, wh) = (r.right - r.left, r.bottom - r.top);
    let w = mon.work;
    let x = (cx - ww / 2).min(w.right() - ww).max(w.x);
    let y = (cy - wh / 2).min(w.bottom() - wh).max(w.y);
    let title = wide(&format!("Snapline  ·  {} × {}", ed.img.w, ed.img.h));
    let class = wide(CLASS);
    let hwnd = unsafe {
        CreateWindowExW(0, class.as_ptr(), title.as_ptr(), STYLE, x, y, ww, wh, null_mut(), null_mut(), instance, null_mut())
    };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error());
    }
    let t_create = t0.elapsed();
    ed.hwnd = hwnd;
    unsafe {
        let on: i32 = 1;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &on as *const _ as _, 4);
        // Skip the open animation: the window should simply be there.
        DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED as u32, &on as *const _ as _, 4);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icons.0 as isize);
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icons.1 as isize);
        if ed.flash.is_some() {
            SetTimer(hwnd, TIMER_STATUS, 1800, None);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ed) as isize);
    }
    let t_attr = t0.elapsed();
    unsafe { ShowWindow(hwnd, SW_SHOW) };
    let t_show = t0.elapsed();
    unsafe { UpdateWindow(hwnd) };
    let t_paint = t0.elapsed();
    force_foreground(hwnd);
    trace(format!("editor: scale {:.1?}, create {:.1?}, attrs {:.1?}, show {:.1?}, paint {:.1?}, fg {:.1?}", t_scale, t_create - t_scale, t_attr - t_create, t_show - t_attr, t_paint - t_show, t0.elapsed() - t_paint));
    Ok(())
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Editor;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    if msg == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            return DefWindowProcW(hwnd, msg, w, l);
        }
    }
    match unsafe { (*ptr).handle(msg, w, l) } {
        Some(r) => r,
        None => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.bg);
        }
    }
}

impl Editor {
    /// Lay out the toolbar: tools on the left, colors centered, actions on
    /// the right. The window is at least as wide as the toolbar needs.
    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        self.tb_h = px(BAR, dpi);
        let (pad, gap, group, b, sw) = (px(6, dpi), px(2, dpi), px(20, dpi), px(32, dpi), px(26, dpi));
        let n = COLORS.len() as i32;
        let tools = TOOLS.len() as i32;
        // Tools, then the fill toggle a little apart; undo/copy/save on the right.
        let left_w = (tools + 1) * b + tools * gap + px(6, dpi);
        let right_w = 3 * b + 2 * gap;
        let min_w = 2 * pad + left_w + right_w + 2 * group + n * sw;
        self.cw = self.dw.max(min_w);
        self.ch = self.tb_h + self.dh;
        self.img_x = (self.cw - self.dw) / 2;
        let y = (self.tb_h - b) / 2;
        let at = |x: i32, w: i32| Rect::new(x, y, w, b);
        let mut buttons: Vec<(Btn, Rect)> =
            TOOLS.iter().enumerate().map(|(i, (t, _))| (Btn::Tool(*t), at(pad + i as i32 * (b + gap), b))).collect();
        buttons.push((Btn::Fill, at(pad + left_w - b, b)));
        // Colors centered in the window, or between the groups if it is narrow.
        let x0 = ((self.cw - n * sw) / 2).max(pad + left_w + group).min(self.cw - pad - right_w - group - n * sw);
        buttons.extend((0..COLORS.len()).map(|i| (Btn::Color(i), at(x0 + i as i32 * sw, sw))));
        let right = self.cw - pad;
        buttons.push((Btn::Undo, at(right - 3 * b - 2 * gap, b)));
        buttons.push((Btn::Copy, at(right - 2 * b - gap, b)));
        buttons.push((Btn::Save, at(right - b, b)));
        self.buttons = buttons;
        self.bar = None;
    }

    fn image_rect(&self) -> Rect {
        Rect::new(self.img_x, self.tb_h, self.dw, self.dh)
    }

    fn to_image(&self, x: i32, y: i32) -> Pt {
        (((x - self.img_x) as f32 + 0.5) / self.scale, ((y - self.tb_h) as f32 + 0.5) / self.scale)
    }

    fn hit(&self, x: i32, y: i32) -> Option<Btn> {
        self.buttons.iter().find(|(_, r)| r.contains(x, y)).map(|(b, _)| *b)
    }

    fn invalidate(&self, r: Rect) {
        unsafe { InvalidateRect(self.hwnd, &r.win(), 0) };
    }

    fn invalidate_bar(&self) {
        self.invalidate(Rect::new(0, 0, self.cw, self.tb_h));
    }

    /// Recomposite the display image: downscaled base + every shape.
    fn redraw(&mut self) {
        let t = Instant::now();
        self.comp.px_mut().copy_from_slice(self.base.px());
        let (w, h) = (self.dw as u32, self.dh as u32);
        annot::render(self.comp.bytes_mut(), w, h, self.shapes.iter().chain(&self.cur), self.scale);
        if self.typing && let Some(s) = &self.cur && let Some((x, y, ch)) = annot::caret(s, self.scale) {
            let (cw, color) = ((self.dpi as i32 / 96).max(1) + 1, s.rgb);
            let px = self.comp.px_mut();
            for yy in y.max(0)..(y + ch).min(self.dh) {
                for xx in x.max(0)..(x + cw).min(self.dw) {
                    px[(yy * self.dw + xx) as usize] = 0xFF00_0000 | (color[0] as u32) << 16 | (color[1] as u32) << 8 | color[2] as u32;
                }
            }
        }
        if let Some(sel) = self.selected.and_then(|i| self.shapes.get(i)) {
            let gap = 4.0 * self.dpi as f32 / 96.0;
            annot::draw_selection(self.comp.bytes_mut(), w, h, sel.bounds(), self.scale, gap);
        }
        let _ = t;
    }

    /// The full-resolution image with annotations burned in.
    fn flatten(&self) -> Cow<'_, Image> {
        if self.shapes.is_empty() {
            return Cow::Borrowed(&self.img);
        }
        let mut out = self.img.clone();
        let (w, h) = (out.w as u32, out.h as u32);
        annot::render(out.bytes_mut(), w, h, &self.shapes, 1.0);
        Cow::Owned(out)
    }

    /// Show a check (or cross) on `b` for a moment.
    fn flash(&mut self, b: Btn, ok: bool) {
        self.flash = Some((b, ok));
        self.invalidate_bar();
        unsafe { SetTimer(self.hwnd, TIMER_STATUS, 1400, None) };
    }

    fn copy(&mut self, announce: bool) {
        let t = Instant::now();
        let img = self.flatten();
        match clipboard::set_image(self.owner, &img) {
            Ok(seq) => {
                self.clip_seq = seq;
                if announce {
                    self.flash(Btn::Copy, true);
                }
            }
            Err(e) => {
                log(format!("copy failed: {e}"));
                self.flash(Btn::Copy, false);
            }
        }
        trace(format!("copy {}x{} {:.0?}", self.img.w, self.img.h, t.elapsed()));
    }

    /// After an edit, refresh the clipboard if it still holds this snip.
    fn edited(&mut self) {
        self.pending_copy = true;
        unsafe { SetTimer(self.hwnd, TIMER_AUTOCOPY, 250, None) };
    }

    fn flush_autocopy(&mut self) {
        unsafe { KillTimer(self.hwnd, TIMER_AUTOCOPY) };
        if std::mem::take(&mut self.pending_copy) && self.clip_seq != 0 && clipboard::sequence() == self.clip_seq {
            self.copy(false);
        }
    }

    /// Remember the shapes as they are, before a change.
    fn checkpoint(&mut self) {
        self.undo_stack.push(self.shapes.clone());
        if self.undo_stack.len() > HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        self.finish_text();
        if self.cur.is_none() && self.drag.is_none() && let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(std::mem::replace(&mut self.shapes, prev));
            self.selected = None;
            self.after_change();
        }
    }

    fn redo(&mut self) {
        self.finish_text();
        if self.cur.is_none() && self.drag.is_none() && let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(std::mem::replace(&mut self.shapes, next));
            self.selected = None;
            self.after_change();
        }
    }

    /// The topmost shape under image point `p`.
    fn pick(&self, p: Pt, text_only: bool) -> Option<usize> {
        let tol = 6.0 * self.dpi as f32 / 96.0 / self.scale;
        self.shapes.iter().rposition(|s| (!text_only || matches!(s.kind, Kind::Text { .. })) && s.hit(p, tol))
    }

    fn delete_selected(&mut self) {
        if let Some(i) = self.selected.take().filter(|&i| i < self.shapes.len()) {
            self.checkpoint();
            self.shapes.remove(i);
            self.after_change();
        }
    }

    /// Change the selected shape (recolor, fill) as one undo step.
    fn change_selected(&mut self, f: impl FnOnce(&mut Shape)) {
        if let Some(i) = self.selected.filter(|&i| i < self.shapes.len()) {
            self.checkpoint();
            f(&mut self.shapes[i]);
            self.after_change();
        }
    }

    fn after_change(&mut self) {
        self.redraw();
        self.invalidate(self.image_rect());
        self.edited();
    }

    fn click(&mut self, b: Btn) {
        if let (Btn::Color(i), true, Some(s)) = (b, self.typing, &mut self.cur) {
            // Recolor the text being typed and keep typing.
            s.rgb = COLORS[i];
            self.color = i;
            self.redraw();
            self.invalidate(self.image_rect());
            self.invalidate_bar();
            return;
        }
        self.finish_text();
        match b {
            Btn::Tool(t) => {
                self.tool = t;
                if t != Tool::Select && self.selected.take().is_some() {
                    self.redraw();
                    self.invalidate(self.image_rect());
                }
            }
            Btn::Color(i) => {
                self.color = i;
                self.change_selected(|s| s.rgb = COLORS[i]);
            }
            Btn::Fill => {
                self.fill = !self.fill;
                let fill = self.fill;
                if self.selected.is_some_and(|i| matches!(self.shapes.get(i).map(|s| &s.kind), Some(Kind::Rect(..) | Kind::Ellipse(..)))) {
                    self.change_selected(|s| s.fill = fill);
                }
            }
            Btn::Undo => self.undo(),
            Btn::Copy => {
                unsafe { KillTimer(self.hwnd, TIMER_AUTOCOPY) };
                self.pending_copy = false;
                self.copy(true);
            }
            Btn::Save => self.save(),
        }
        self.invalidate_bar();
    }

    /// Start a text box with its first line centered on image point `p`.
    fn start_text(&mut self, p: Pt) {
        let size = (TEXT_PX * self.dpi as f32 / 96.0) / self.scale;
        let at = (p.0, p.1 - size * 0.65);
        self.cur = Some(Shape { kind: Kind::Text { at, text: String::new(), size }, rgb: COLORS[self.color], width: self.stroke, fill: false });
        self.editing = None;
        self.typing = true;
        self.high_surrogate = None;
        self.redraw();
        self.invalidate(self.image_rect());
    }

    /// Edit existing text `i`: it comes off the canvas until typing ends.
    fn edit_text(&mut self, i: usize) {
        self.checkpoint();
        let s = self.shapes.remove(i);
        if let Kind::Text { .. } = s.kind {
            self.color = COLORS.iter().position(|c| *c == s.rgb).unwrap_or(self.color);
        }
        self.cur = Some(s);
        self.editing = Some(i);
        self.selected = None;
        self.typing = true;
        self.high_surrogate = None;
        self.redraw();
        self.invalidate(self.image_rect());
        self.invalidate_bar();
    }

    /// End typing: keep the text if there is any (an emptied text is deleted).
    fn finish_text(&mut self) {
        if !std::mem::take(&mut self.typing) {
            return;
        }
        let s = self.cur.take().filter(Shape::is_meaningful);
        match (self.editing.take(), s) {
            (Some(i), Some(s)) => self.shapes.insert(i.min(self.shapes.len()), s),
            (Some(_), None) => {} // checkpointed when editing began
            (None, Some(s)) => {
                self.checkpoint();
                self.shapes.push(s);
            }
            (None, None) => {}
        }
        self.after_change();
    }

    fn type_char(&mut self, unit: u16) {
        let Some(Shape { kind: Kind::Text { text, .. }, .. }) = &mut self.cur else { return };
        match unit {
            0x08 => {
                text.pop();
            }
            0x0D => text.push('\n'),
            0xD800..=0xDBFF => {
                self.high_surrogate = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => {
                if let Some(high) = self.high_surrogate.take() {
                    text.extend(char::decode_utf16([high, unit]).flatten());
                }
            }
            u if u < 0x20 || u == 0x7F => return, // Ctrl+letter and other controls
            u => text.extend(char::from_u32(u as u32)),
        }
        self.high_surrogate = None;
        self.redraw();
        self.invalidate(self.image_rect());
    }

    /// Save straight into the screenshots folder (Save button, Ctrl+S).
    fn save(&mut self) {
        self.finish_text();
        let img = self.flatten().into_owned();
        let hwnd = self.hwnd as isize;
        std::thread::spawn(move || {
            let dir = settings::save_dir();
            let ok = save_in(&dir, &img).inspect_err(|e| log(format!("save to {}: {e}", dir.display()))).is_ok();
            unsafe { PostMessageW(hwnd as HWND, WM_APP_SAVED, ok as usize, 0) };
        });
    }

    /// Choose where to save (right-click Save, Ctrl+Shift+S).
    fn save_as(&mut self) {
        self.finish_text();
        let dir = settings::save_dir();
        let (d, t, _) = now_stamp();
        let name: Vec<u16> = format!("Snapline {d} {t}.png").encode_utf16().collect();
        let mut buf = [0u16; 1024];
        buf[..name.len()].copy_from_slice(&name);
        let filter = wide("PNG image (*.png)\0*.png\0");
        let init = dir.ancestors().find(|d| d.is_dir()).map(|d| wide(&d.to_string_lossy()));
        let ext = wide("png");
        let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = self.hwnd;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrInitialDir = init.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
        ofn.lpstrDefExt = ext.as_ptr();
        ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;
        if unsafe { GetSaveFileNameW(&mut ofn) } == 0 {
            return;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        let img = self.flatten().into_owned();
        let hwnd = self.hwnd as isize;
        std::thread::spawn(move || {
            let ok = write_png(&path, &img).inspect_err(|e| log(format!("save {}: {e}", path.display()))).is_ok();
            unsafe { PostMessageW(hwnd as HWND, WM_APP_SAVED, ok as usize, 0) };
        });
    }

    fn draw_bar(&mut self) {
        let (cw, th) = (self.cw, self.tb_h);
        if self.bar.as_ref().map(|b| (b.w, b.h)) != Some((cw, th)) {
            self.bar = Surface::new(cw, th).inspect_err(|e| log(format!("toolbar surface: {e}"))).ok();
        }
        let Some(bar) = self.bar.as_mut() else { return };
        let k = self.dpi as f32 / 96.0;
        let Some(mut pm) = PixmapMut::from_bytes(bar.bytes_mut(), cw as u32, th as u32) else { return };
        pm.fill(tiny_skia::Color::from_rgba8(BAR_BG[2], BAR_BG[1], BAR_BG[0], 255));
        for &(b, r) in &self.buttons {
            let hover = self.hover == Some(b);
            let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
            match b {
                Btn::Color(i) => {
                    if i == self.color || hover {
                        let ring = if i == self.color { [235, 235, 235] } else { [110, 110, 114] };
                        stroke_circle(&mut pm, cx, cy, 9.5 * k, 1.6 * k, ring);
                    }
                    fill_circle(&mut pm, cx, cy, 6.5 * k, COLORS[i]);
                    if i == COLORS.len() - 1 {
                        stroke_circle(&mut pm, cx, cy, 6.5 * k, k, [90, 90, 94]);
                    }
                }
                _ => {
                    let selected = b == Btn::Tool(self.tool) || (b == Btn::Fill && self.fill);
                    let fill = if selected { Some([60, 60, 66]) } else if hover { Some([46, 46, 50]) } else { None };
                    if let Some(c) = fill {
                        fill_round(&mut pm, r, 6.0 * k, c);
                    }
                    let (icon, ink) = match self.flash {
                        Some((f, true)) if f == b => (Icon::Check, OK),
                        Some((f, false)) if f == b => (Icon::Cross, FAIL),
                        _ => (b.icon().expect("non-color buttons have icons"), INK),
                    };
                    icons::draw(&mut pm, icon, cx, cy, 20.0 * k, ink);
                }
            }
        }
        fill_round(&mut pm, Rect::new(0, th - 1, cw, 1), 0.0, [44, 44, 48]);
    }

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let dirty = Rect::from_win(ps.rcPaint);
            if dirty.intersect(Rect::new(0, 0, self.cw, self.tb_h)).is_some() {
                self.draw_bar();
                if let Some(bar) = &self.bar {
                    BitBlt(hdc, 0, 0, self.cw, self.tb_h, bar.dc(), 0, 0, SRCCOPY);
                }
            }
            let ir = self.image_rect();
            if let Some(i) = dirty.intersect(ir) {
                BitBlt(hdc, i.x, i.y, i.w, i.h, self.comp.dc(), i.x - ir.x, i.y - ir.y, SRCCOPY);
            }
            if self.img_x > 0 {
                FillRect(hdc, &Rect::new(0, ir.y, ir.x, ir.h).win(), self.bg);
                FillRect(hdc, &Rect::new(ir.right(), ir.y, self.cw - ir.right(), ir.h).win(), self.bg);
            }
            EndPaint(self.hwnd, &ps);
        }
    }

    /// Moves the dragged shape, or the end of the shape being drawn, to `p`.
    /// Returns false when nothing is being dragged or drawn.
    fn drag_to(&mut self, p: Pt) -> bool {
        if let Some(mut d) = self.drag.take() {
            let (dx, dy) = (p.0 - d.start.0, p.1 - d.start.1);
            if !d.moved && dx.hypot(dy) * self.scale >= 1.0 {
                self.checkpoint(); // the shapes still hold the original
                d.moved = true;
            }
            if d.moved && d.index < self.shapes.len() {
                let mut s = d.orig.clone();
                s.translate(dx, dy);
                self.shapes[d.index] = s;
                self.redraw();
                self.invalidate(self.image_rect());
            }
            self.drag = Some(d);
            return true;
        }
        let min_step = 0.75 / self.scale;
        let (false, Some(s)) = (self.typing, &mut self.cur) else { return false };
        match &mut s.kind {
            Kind::Pen(pts) => {
                let last = pts[pts.len() - 1];
                if (p.0 - last.0).hypot(p.1 - last.1) < min_step {
                    return true;
                }
                pts.push(p);
            }
            Kind::Arrow(_, end) | Kind::Rect(_, end) | Kind::Ellipse(_, end) | Kind::Blur(_, end) => *end = p,
            Kind::Text { .. } => return true,
        }
        self.redraw();
        self.invalidate(self.image_rect());
        true
    }

    fn handle(&mut self, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(1),
            WM_SETCURSOR if (l & 0xFFFF) as u32 == HTCLIENT => unsafe {
                let mut p = POINT::default();
                GetCursorPos(&mut p);
                ScreenToClient(self.hwnd, &mut p);
                let on_image = self.image_rect().contains(p.x, p.y);
                let cursor = if on_image && self.tool == Tool::Select {
                    if self.drag.is_some() || self.pick(self.to_image(p.x, p.y), false).is_some() { IDC_SIZEALL } else { IDC_ARROW }
                } else if on_image && self.tool == Tool::Text {
                    IDC_IBEAM
                } else if on_image {
                    IDC_CROSS
                } else if self.hit(p.x, p.y).is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                SetCursor(LoadCursorW(null_mut(), cursor));
                return Some(1);
            },
            WM_LBUTTONDBLCLK if self.tool == Tool::Select && self.image_rect().contains(x_of(l), y_of(l)) => {
                if let Some(i) = self.pick(self.to_image(x_of(l), y_of(l)), true) {
                    self.edit_text(i);
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = (x_of(l), y_of(l));
                if let Some(b) = self.hit(x, y) {
                    self.click(b);
                } else if self.image_rect().contains(x, y) {
                    self.finish_text();
                    let p = self.to_image(x, y);
                    let kind = match self.tool {
                        Tool::Select => {
                            self.selected = self.pick(p, false);
                            if let Some(i) = self.selected {
                                self.drag = Some(Drag { index: i, start: p, orig: self.shapes[i].clone(), moved: false });
                                unsafe { SetCapture(self.hwnd) };
                            }
                            self.redraw();
                            self.invalidate(self.image_rect());
                            return Some(0);
                        }
                        Tool::Text => {
                            match self.pick(p, true) {
                                Some(i) => self.edit_text(i),
                                None => self.start_text(p),
                            }
                            return Some(0);
                        }
                        Tool::Pen => Kind::Pen(vec![p]),
                        Tool::Arrow => Kind::Arrow(p, p),
                        Tool::Rect => Kind::Rect(p, p),
                        Tool::Ellipse => Kind::Ellipse(p, p),
                        Tool::Blur => Kind::Blur(p, p),
                    };
                    self.cur = Some(Shape { kind, rgb: COLORS[self.color], width: self.stroke, fill: self.fill });
                    unsafe { SetCapture(self.hwnd) };
                    self.redraw();
                    self.invalidate(self.image_rect());
                }
            }
            WM_RBUTTONUP if self.hit(x_of(l), y_of(l)) == Some(Btn::Save) => self.save_as(),
            WM_MOUSEMOVE => {
                let (x, y) = (x_of(l), y_of(l));
                if !self.drag_to(self.to_image(x, y)) {
                    let h = self.hit(x, y);
                    if h != self.hover {
                        self.hover = h;
                        self.invalidate_bar();
                    }
                    if !self.tracking {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: self.hwnd,
                            dwHoverTime: 0,
                        };
                        self.tracking = unsafe { TrackMouseEvent(&mut tme) } != 0;
                    }
                }
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                if self.hover.take().is_some() {
                    self.invalidate_bar();
                }
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED if !self.typing => {
                if msg == WM_LBUTTONUP {
                    // The release point is the final word, whatever moves came before it.
                    self.drag_to(self.to_image(x_of(l), y_of(l)));
                }
                if let Some(d) = self.drag.take() {
                    if msg == WM_LBUTTONUP {
                        unsafe { ReleaseCapture() };
                    }
                    if d.moved {
                        self.after_change();
                    }
                } else if let Some(s) = self.cur.take() {
                    if msg == WM_LBUTTONUP {
                        unsafe { ReleaseCapture() };
                    }
                    if s.is_meaningful() {
                        self.checkpoint();
                        self.shapes.push(s);
                    }
                    self.after_change();
                }
            }
            WM_CHAR if self.typing => self.type_char(w as u16),
            WM_KEYDOWN if self.typing && w as u16 == VK_ESCAPE => self.finish_text(),
            // Plain keys become WM_CHAR for the text box; Ctrl shortcuts
            // still work (they finish the text first where it matters).
            WM_KEYDOWN if self.typing && unsafe { GetKeyState(VK_CONTROL as i32) } >= 0 => return None,
            WM_KEYDOWN => {
                let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
                match (w as u16, ctrl) {
                    (k, true) if k == b'C' as u16 => self.click(Btn::Copy),
                    (k, true) if k == b'Z' as u16 && shift => self.redo(),
                    (k, true) if k == b'Z' as u16 => self.undo(),
                    (k, true) if k == b'Y' as u16 => self.redo(),
                    (k, true) if k == b'S' as u16 && shift => self.save_as(),
                    (k, true) if k == b'S' as u16 => self.save(),
                    (k, true) if k == b'W' as u16 => unsafe {
                        PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                    },
                    (VK_ESCAPE, _) if self.selected.is_some() => {
                        self.selected = None;
                        self.redraw();
                        self.invalidate(self.image_rect());
                    }
                    (VK_ESCAPE, _) => unsafe {
                        PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                    },
                    (VK_DELETE | VK_BACK, false) if self.selected.is_some() => self.delete_selected(),
                    (k, false) if k == b'F' as u16 => self.click(Btn::Fill),
                    (k, false) if let Some((t, _)) = TOOLS.iter().find(|(_, key)| k == *key as u16) => self.click(Btn::Tool(*t)),
                    (k, false) if (b'1' as u16..b'1' as u16 + COLORS.len() as u16).contains(&k) => {
                        self.click(Btn::Color((k - b'1' as u16) as usize))
                    }
                    _ => return None,
                }
            }
            WM_TIMER if w == TIMER_AUTOCOPY => self.flush_autocopy(),
            WM_TIMER if w == TIMER_STATUS => unsafe {
                KillTimer(self.hwnd, TIMER_STATUS);
                self.flash = None;
                self.invalidate_bar();
            },
            WM_APP_SAVED => self.flash(Btn::Save, w != 0),
            WM_CLOSE => {
                self.finish_text();
                self.flush_autocopy();
                return None; // DefWindowProc destroys the window
            }
            WM_DPICHANGED => unsafe {
                let s = &*(l as *const RECT);
                self.set_dpi((w >> 16) as u32 & 0xFFFF);
                let mut r = RECT { left: 0, top: 0, right: self.cw, bottom: self.ch };
                AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, self.dpi);
                SetWindowPos(self.hwnd, null_mut(), s.left, s.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                InvalidateRect(self.hwnd, std::ptr::null(), 0);
            },
            _ => return None,
        }
        Some(0)
    }
}

/// Write `img` as a new timestamped PNG in `dir` (created if needed).
pub fn save_in(dir: &Path, img: &Image) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let (d, t, _) = now_stamp();
    for n in 1.. {
        let name = if n == 1 { format!("Snapline {d} {t}.png") } else { format!("Snapline {d} {t} ({n}).png") };
        let path = dir.join(name);
        // create_new: never overwrite, even if two saves race.
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => {
                write_png_to(f, img).inspect_err(|_| {
                    let _ = std::fs::remove_file(&path);
                })?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn write_png(path: &Path, img: &Image) -> io::Result<()> {
    write_png_to(File::create(path)?, img)
}

fn write_png_to(file: File, img: &Image) -> io::Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(file), img.w as u32, img.h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().map_err(io::Error::other)?;
    let rgb: Vec<u8> = img.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    wr.write_image_data(&rgb).map_err(io::Error::other)?;
    wr.finish().map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_in_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("snapline-test-{}", std::process::id()));
        let img = Image { w: 3, h: 2, px: vec![0xFF11_2233; 6] };
        let a = save_in(&dir, &img).unwrap();
        let b = save_in(&dir, &img).unwrap();
        assert_ne!(a, b);
        assert!(std::fs::read(&a).unwrap().starts_with(b"\x89PNG"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
