//! The full-screen "frozen desktop" where you pick a region.
//!
//! All state lives in a thread-local and is only borrowed briefly inside the
//! window procedure. Anything that can re-enter the window procedure
//! (SetCapture, ReleaseCapture, DestroyWindow, dialogs) runs after the borrow
//! is released, driven by the `Action` a handler returns.

use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::core::PCWSTR;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, Dib, Image, Screenshot};
use crate::output;
use crate::util::{error_box, rgb, wide};

const CLASS_NAME: &str = "Snapr.Overlay";

const ACCENT: u32 = rgb(0x4C, 0x8D, 0xFF);
const PANEL: u32 = rgb(0x1E, 0x1F, 0x24);
const PANEL_BORDER: u32 = rgb(0x3A, 0x3C, 0x44);
const PANEL_HOVER: u32 = rgb(0x3A, 0x3D, 0x46);
const DANGER: u32 = rgb(0xE0, 0x43, 0x4B);
const TEXT: u32 = rgb(0xF2, 0xF3, 0xF5);
const WHITE: u32 = rgb(0xFF, 0xFF, 0xFF);

// ---------------------------------------------------------------------------
// Small geometry helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct R {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

impl R {
    const fn new(l: i32, t: i32, r: i32, b: i32) -> R {
        R { l, t, r, b }
    }
    fn w(&self) -> i32 {
        self.r - self.l
    }
    fn h(&self) -> i32 {
        self.b - self.t
    }
    fn is_empty(&self) -> bool {
        self.w() <= 0 || self.h() <= 0
    }
    fn contains(&self, p: POINT) -> bool {
        p.x >= self.l && p.x < self.r && p.y >= self.t && p.y < self.b
    }
    fn normalized(&self) -> R {
        R::new(self.l.min(self.r), self.t.min(self.b), self.l.max(self.r), self.t.max(self.b))
    }
    fn inflate(&self, d: i32) -> R {
        R::new(self.l - d, self.t - d, self.r + d, self.b + d)
    }
    fn offset(&self, dx: i32, dy: i32) -> R {
        R::new(self.l + dx, self.t + dy, self.r + dx, self.b + dy)
    }
    fn clamp_to(&self, o: &R) -> R {
        R::new(
            self.l.clamp(o.l, o.r),
            self.t.clamp(o.t, o.b),
            self.r.clamp(o.l, o.r),
            self.b.clamp(o.t, o.b),
        )
    }
    fn intersect(&self, o: &R) -> R {
        R::new(self.l.max(o.l), self.t.max(o.t), self.r.min(o.r), self.b.min(o.b))
    }
    fn union(&self, o: &R) -> R {
        R::new(self.l.min(o.l), self.t.min(o.t), self.r.max(o.r), self.b.max(o.b))
    }
    fn win(&self) -> RECT {
        RECT { left: self.l, top: self.t, right: self.r, bottom: self.b }
    }
    fn from_win(r: &RECT) -> R {
        R::new(r.left, r.top, r.right, r.bottom)
    }
    fn centre(&self) -> POINT {
        POINT { x: (self.l + self.r) / 2, y: (self.t + self.b) / 2 }
    }
}

/// Which edges a resize grip moves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Grip {
    l: bool,
    t: bool,
    r: bool,
    b: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Save,
    Copy,
    Close,
}

impl Tool {
    const ALL: [Tool; 3] = [Tool::Save, Tool::Copy, Tool::Close];

    /// Segoe MDL2 Assets glyphs.
    fn glyph(self) -> &'static str {
        match self {
            Tool::Save => "\u{E74E}",
            Tool::Copy => "\u{E8C8}",
            Tool::Close => "\u{E711}",
        }
    }
    fn tooltip(self) -> &'static str {
        match self {
            Tool::Save => "Save  (Ctrl+S)",
            Tool::Copy => "Copy  (Ctrl+C)",
            Tool::Close => "Close  (Esc)",
        }
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Idle,
    Create { anchor: POINT },
    Move { start: POINT, orig: R },
    Resize { grip: Grip, start: POINT, orig: R },
}

/// Side effects to run once the state borrow is released.
enum Action {
    None,
    CaptureMouse,
    ReleaseMouse,
    Close,
    Copy,
    Save,
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

struct Overlay {
    hwnd: HWND,
    shot: Screenshot,
    back: Dib,
    bounds: R,
    sel: Option<R>,
    drag: Drag,
    mouse: POINT,
    hover: Option<Tool>,
    scale: f32,
    ui_font: HFONT,
    icon_font: HFONT,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.ui_font);
            DeleteObject(self.icon_font);
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

/// Borrow the overlay state, if there is one and it isn't already borrowed.
fn with<T>(f: impl FnOnce(&mut Overlay) -> T) -> Option<T> {
    STATE.with(|s| {
        let mut b = s.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

fn is_active() -> bool {
    STATE.with(|s| s.try_borrow().map(|b| b.is_some()).unwrap_or(true))
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

pub fn register_class(hinst: HINSTANCE) {
    let class = wide(CLASS_NAME);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
    }
}

/// Freeze the screen and show the selection overlay.
pub fn start() {
    if is_active() {
        return;
    }
    let Some(shot) = capture::capture() else {
        error_box(null_mut(), "Couldn't capture the screen.");
        return;
    };
    unsafe {
        let class = wide(CLASS_NAME);
        let title = wide("Snapr");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            shot.x,
            shot.y,
            shot.w,
            shot.h,
            null_mut(),
            null_mut(),
            GetModuleHandleW_(),
            null(),
        );
        if hwnd.is_null() {
            error_box(null_mut(), "Couldn't open the capture window.");
            return;
        }
        let Some(back) = Dib::new(shot.w, shot.h) else {
            DestroyWindow(hwnd);
            error_box(null_mut(), "Not enough memory to show the capture window.");
            return;
        };

        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let ui_font = make_font("Segoe UI", (13.0 * scale).round() as i32, FW_SEMIBOLD as i32);
        let icon_font = make_font("Segoe MDL2 Assets", (16.0 * scale).round() as i32, FW_NORMAL as i32);

        let mut mouse: POINT = zeroed();
        GetCursorPos(&mut mouse);
        mouse.x -= shot.x;
        mouse.y -= shot.y;

        let bounds = R::new(0, 0, shot.w, shot.h);
        STATE.with(|s| {
            *s.borrow_mut() = Some(Overlay {
                hwnd,
                shot,
                back,
                bounds,
                sel: None,
                drag: Drag::Idle,
                mouse,
                hover: None,
                scale,
                ui_font,
                icon_font,
            })
        });

        ShowWindow(hwnd, SW_SHOW);
        force_foreground(hwnd);
    }
}

/// Close the overlay (if open) and free the captured image.
pub fn close() {
    let state = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
    if let Some(o) = state {
        unsafe {
            DestroyWindow(o.hwnd);
        }
        drop(o);
    }
}

#[allow(non_snake_case)]
fn GetModuleHandleW_() -> HINSTANCE {
    unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()) }
}

/// Windows only lets the foreground app activate windows. A keyboard hook
/// doesn't count, so briefly attach to the foreground thread's input queue.
unsafe fn force_foreground(hwnd: HWND) {
    let fg = GetForegroundWindow();
    let fg_thread = if fg.is_null() { 0 } else { GetWindowThreadProcessId(fg, null_mut()) };
    let me = GetCurrentThreadId();
    let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0;
    SetForegroundWindow(hwnd);
    BringWindowToTop(hwnd);
    SetFocus(hwnd);
    if attached {
        AttachThreadInput(me, fg_thread, 0);
    }
}

unsafe fn make_font(face: &str, px: i32, weight: i32) -> HFONT {
    let mut lf: LOGFONTW = zeroed();
    lf.lfHeight = -px;
    lf.lfWeight = weight;
    lf.lfQuality = CLEARTYPE_QUALITY as _;
    for (d, c) in lf.lfFaceName.iter_mut().zip(face.encode_utf16()) {
        *d = c;
    }
    CreateFontIndirectW(&lf)
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

impl Overlay {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn active_sel(&self) -> Option<R> {
        self.sel.filter(|s| !s.is_empty())
    }

    /// Bounds of the monitor containing `p` (client coordinates).
    fn monitor_at(&self, p: POINT) -> R {
        unsafe {
            let sp = POINT { x: p.x + self.shot.x, y: p.y + self.shot.y };
            let mon = MonitorFromPoint(sp, MONITOR_DEFAULTTONEAREST);
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut mi) != 0 {
                R::from_win(&mi.rcMonitor).offset(-self.shot.x, -self.shot.y)
            } else {
                self.bounds
            }
        }
    }

    fn measure(&self, font: HFONT, text: &str) -> SIZE {
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE { cx: 0, cy: 0 };
        unsafe {
            let old = SelectObject(self.back.dc, font);
            GetTextExtentPoint32W(self.back.dc, w.as_ptr(), w.len() as i32, &mut sz);
            SelectObject(self.back.dc, old);
        }
        sz
    }

    /// A pill-shaped label rect for `text`.
    fn pill_size(&self, text: &str) -> (i32, i32) {
        let sz = self.measure(self.ui_font, text);
        (sz.cx + self.px(10.0) * 2, sz.cy + self.px(4.0) * 2)
    }

    fn size_label(&self, s: R) -> (R, String) {
        let text = format!("{} × {}", s.w(), s.h());
        let (lw, lh) = self.pill_size(&text);
        let gap = self.px(6.0);
        let mon = self.monitor_at(POINT { x: s.l, y: s.t });
        let (mut x, mut y) = (s.l, s.t - gap - lh);
        if y < mon.t {
            // No room above: tuck it inside the selection.
            x = s.l + gap;
            y = s.t + gap;
        }
        x = x.min(mon.r - lw).max(mon.l);
        (R::new(x, y, x + lw, y + lh), text)
    }

    fn toolbar(&self) -> Option<(R, [(Tool, R); 3])> {
        if !matches!(self.drag, Drag::Idle) {
            return None;
        }
        let s = self.active_sel()?;
        let btn = self.px(34.0);
        let pad = self.px(4.0);
        let gap = self.px(2.0);
        let margin = self.px(8.0);
        let tw = pad * 2 + btn * 3 + gap * 2;
        let th = pad * 2 + btn;

        let mon = self.monitor_at(POINT { x: (s.l + s.r) / 2, y: s.b - 1 });
        let (mut x, mut y) = (s.r - tw, s.b + margin);
        if y + th > mon.b {
            y = s.t - margin - th; // above the selection
            if y < mon.t {
                // Selection fills the monitor: put it inside, bottom-right.
                y = s.b - margin - th;
                x = s.r - margin - tw;
            }
        }
        x = x.min(mon.r - tw).max(mon.l);
        y = y.min(mon.b - th).max(mon.t);

        let mut buttons = [(Tool::Save, R::default()); 3];
        for (i, (tool, r)) in buttons.iter_mut().enumerate() {
            let bx = x + pad + i as i32 * (btn + gap);
            *tool = Tool::ALL[i];
            *r = R::new(bx, y + pad, bx + btn, y + pad + btn);
        }
        Some((R::new(x, y, x + tw, y + th), buttons))
    }

    fn tool_at(&self, p: POINT) -> Option<Tool> {
        let (_, buttons) = self.toolbar()?;
        buttons.iter().find(|(_, r)| r.contains(p)).map(|(t, _)| *t)
    }

    fn tooltip(&self) -> Option<(R, &'static str)> {
        let tool = self.hover?;
        let (bar, buttons) = self.toolbar()?;
        let btn = buttons.iter().find(|(t, _)| *t == tool)?.1;
        let text = tool.tooltip();
        let (lw, lh) = self.pill_size(text);
        let gap = self.px(6.0);
        let mon = self.monitor_at(bar.centre());
        let mut x = (btn.l + btn.r) / 2 - lw / 2;
        let mut y = bar.b + gap;
        if y + lh > mon.b {
            y = bar.t - gap - lh;
        }
        x = x.min(mon.r - lw).max(mon.l);
        Some((R::new(x, y, x + lw, y + lh), text))
    }

    fn hint(&self) -> Option<(R, &'static str)> {
        if self.active_sel().is_some() || !matches!(self.drag, Drag::Idle) {
            return None;
        }
        let text = "Drag to select an area   •   Ctrl+C copies the whole screen   •   Esc to cancel";
        let (lw, lh) = self.pill_size(text);
        let mon = self.monitor_at(self.mouse);
        let x = (mon.l + mon.r) / 2 - lw / 2;
        let y = mon.t + self.px(28.0);
        Some((R::new(x, y, x + lw, y + lh), text))
    }

    /// Everything we draw on top of the backdrop; used to repaint only what changed.
    fn visual_bounds(&self) -> Option<R> {
        let mut parts: Vec<R> = Vec::new();
        if let Some(s) = self.active_sel() {
            parts.push(s.inflate(self.px(8.0)));
            parts.push(self.size_label(s).0);
        }
        if let Some((bar, _)) = self.toolbar() {
            parts.push(bar);
        }
        if let Some((r, _)) = self.tooltip() {
            parts.push(r);
        }
        if let Some((r, _)) = self.hint() {
            parts.push(r);
        }
        parts.into_iter().reduce(|a, b| a.union(&b)).map(|r| r.inflate(2))
    }

    fn invalidate(&self, before: Option<R>) {
        for r in [before, self.visual_bounds()].into_iter().flatten() {
            unsafe {
                InvalidateRect(self.hwnd, &r.win(), 0);
            }
        }
    }

    fn grip_at(&self, p: POINT) -> Option<Grip> {
        let s = self.active_sel()?;
        let tol = self.px(6.0);
        let near = |a: i32, b: i32| (a - b).abs() <= tol;
        let in_x = p.x >= s.l - tol && p.x <= s.r + tol;
        let in_y = p.y >= s.t - tol && p.y <= s.b + tol;
        let g = Grip {
            l: near(p.x, s.l) && in_y,
            r: near(p.x, s.r) && in_y,
            t: near(p.y, s.t) && in_x,
            b: near(p.y, s.b) && in_x,
        };
        // Tiny selections: prefer the far edges so you can still grow them.
        let g = Grip { l: g.l && !g.r, t: g.t && !g.b, ..g };
        (g.l || g.r || g.t || g.b).then_some(g)
    }

    fn cursor_for(&self, p: POINT) -> PCWSTR {
        let grip_cursor = |g: Grip| {
            let horiz = g.l || g.r;
            let vert = g.t || g.b;
            if horiz && vert {
                if (g.l && g.t) || (g.r && g.b) { IDC_SIZENWSE } else { IDC_SIZENESW }
            } else if horiz {
                IDC_SIZEWE
            } else {
                IDC_SIZENS
            }
        };
        match self.drag {
            Drag::Create { .. } => IDC_CROSS,
            Drag::Move { .. } => IDC_SIZEALL,
            Drag::Resize { grip, .. } => grip_cursor(grip),
            Drag::Idle => {
                if self.tool_at(p).is_some() {
                    IDC_HAND
                } else if let Some(g) = self.grip_at(p) {
                    grip_cursor(g)
                } else if self.active_sel().is_some_and(|s| s.contains(p)) {
                    IDC_SIZEALL
                } else {
                    IDC_CROSS
                }
            }
        }
    }

    fn crop(&self) -> Option<Image> {
        let s = self.active_sel()?;
        Some(self.shot.crop(s.l, s.t, s.w(), s.h()))
    }
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

impl Overlay {
    fn on_mouse_down(&mut self, p: POINT) -> Action {
        self.mouse = p;
        if let Some(tool) = self.tool_at(p) {
            return match tool {
                Tool::Save => Action::Save,
                Tool::Copy => Action::Copy,
                Tool::Close => Action::Close,
            };
        }
        let before = self.visual_bounds();
        self.drag = match (self.active_sel(), self.grip_at(p)) {
            (Some(orig), Some(grip)) => Drag::Resize { grip, start: p, orig },
            (Some(orig), None) if orig.contains(p) => Drag::Move { start: p, orig },
            _ => {
                self.sel = None;
                Drag::Create { anchor: p }
            }
        };
        self.hover = None;
        self.invalidate(before);
        Action::CaptureMouse
    }

    fn on_mouse_move(&mut self, p: POINT) {
        let before = self.visual_bounds();
        let (old_sel, old_hover) = (self.sel, self.hover);
        self.mouse = p;
        match self.drag {
            Drag::Create { anchor } => {
                let r = R::new(anchor.x.min(p.x), anchor.y.min(p.y), anchor.x.max(p.x) + 1, anchor.y.max(p.y) + 1);
                self.sel = Some(r.clamp_to(&self.bounds));
            }
            Drag::Move { start, orig } => {
                let dx = (p.x - start.x).clamp(self.bounds.l - orig.l, self.bounds.r - orig.r);
                let dy = (p.y - start.y).clamp(self.bounds.t - orig.t, self.bounds.b - orig.b);
                self.sel = Some(orig.offset(dx, dy));
            }
            Drag::Resize { grip, start, orig } => {
                let (dx, dy) = (p.x - start.x, p.y - start.y);
                let mut r = orig;
                if grip.l { r.l += dx; }
                if grip.r { r.r += dx; }
                if grip.t { r.t += dy; }
                if grip.b { r.b += dy; }
                self.sel = Some(r.normalized().clamp_to(&self.bounds));
            }
            Drag::Idle => self.hover = self.tool_at(p),
        }
        // The hint follows the mouse between monitors, so always check it.
        if self.sel != old_sel || self.hover != old_hover || self.hint().is_some() {
            self.invalidate(before);
        }
    }

    fn on_mouse_up(&mut self, p: POINT) -> Action {
        if matches!(self.drag, Drag::Idle) {
            return Action::None;
        }
        let before = self.visual_bounds();
        if matches!(self.drag, Drag::Create { .. }) && self.sel.is_some_and(|s| s.w() <= 2 && s.h() <= 2) {
            self.sel = None; // a click, not a drag
        }
        self.drag = Drag::Idle;
        self.mouse = p;
        self.hover = self.tool_at(p);
        self.invalidate(before);
        Action::ReleaseMouse
    }

    fn cancel_drag(&mut self) {
        if !matches!(self.drag, Drag::Idle) {
            let before = self.visual_bounds();
            self.drag = Drag::Idle;
            self.invalidate(before);
        }
    }

    fn set_sel(&mut self, sel: Option<R>) {
        let before = self.visual_bounds();
        self.sel = sel;
        self.invalidate(before);
    }

    /// Select the whole monitor under the cursor.
    fn select_monitor(&mut self) {
        let mon = self.monitor_at(self.mouse);
        self.set_sel(Some(mon.clamp_to(&self.bounds)));
    }

    fn on_key(&mut self, vk: u16) -> Action {
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        let has_sel = self.active_sel().is_some();
        match vk {
            VK_ESCAPE => Action::Close,
            VK_RETURN if has_sel => Action::Copy,
            k if ctrl && (k == b'C' as u16 || k == b'S' as u16) && matches!(self.drag, Drag::Idle) => {
                // Nothing selected yet: take the whole screen the cursor is on.
                if !has_sel {
                    self.select_monitor();
                }
                if k == b'C' as u16 { Action::Copy } else { Action::Save }
            }
            k if ctrl && k == b'A' as u16 => {
                self.select_monitor();
                Action::None
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN if has_sel && matches!(self.drag, Drag::Idle) => {
                let step = if shift { 10 } else { 1 };
                let s = self.active_sel().unwrap();
                let (dx, dy) = match vk {
                    VK_LEFT => (-step, 0),
                    VK_RIGHT => (step, 0),
                    VK_UP => (0, -step),
                    _ => (0, step),
                };
                let dx = dx.clamp(self.bounds.l - s.l, self.bounds.r - s.r);
                let dy = dy.clamp(self.bounds.t - s.t, self.bounds.b - s.b);
                self.set_sel(Some(s.offset(dx, dy)));
                Action::None
            }
            _ => Action::None,
        }
    }
}

unsafe fn run(hwnd: HWND, action: Action) {
    match action {
        Action::None => {}
        Action::CaptureMouse => {
            SetCapture(hwnd);
        }
        Action::ReleaseMouse => {
            ReleaseCapture();
        }
        Action::Close => close(),
        Action::Copy => {
            let Some(img) = with(|o| o.crop()).flatten() else { return };
            close();
            if let Err(e) = output::copy_to_clipboard(crate::main_hwnd(), &img) {
                error_box(null_mut(), &e);
            }
        }
        Action::Save => {
            let Some(img) = with(|o| o.crop()).flatten() else { return };
            // The overlay stays up behind the dialog; cancelling returns to it.
            match output::save_with_dialog(hwnd, &img) {
                Ok(true) => close(),
                Ok(false) => {}
                Err(e) => error_box(hwnd, &e),
            }
        }
    }
}

fn lparam_point(lp: LPARAM) -> POINT {
    POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            if with(|o| o.paint()).is_none() {
                // No state (or re-entered): still validate so we don't spin.
                let mut ps: PAINTSTRUCT = zeroed();
                BeginPaint(hwnd, &mut ps);
                EndPaint(hwnd, &ps);
            }
            return 0;
        }
        WM_SETCURSOR if (lp & 0xFFFF) as u32 == HTCLIENT => {
            let mut p: POINT = zeroed();
            GetCursorPos(&mut p);
            ScreenToClient(hwnd, &mut p);
            if let Some(cur) = with(|o| o.cursor_for(p)) {
                SetCursor(LoadCursorW(null_mut(), cur));
                return 1;
            }
        }
        WM_LBUTTONDOWN => {
            let a = with(|o| o.on_mouse_down(lparam_point(lp))).unwrap_or(Action::None);
            run(hwnd, a);
            return 0;
        }
        WM_MOUSEMOVE => {
            with(|o| o.on_mouse_move(lparam_point(lp)));
            return 0;
        }
        WM_LBUTTONUP => {
            let a = with(|o| o.on_mouse_up(lparam_point(lp))).unwrap_or(Action::None);
            run(hwnd, a);
            return 0;
        }
        WM_LBUTTONDBLCLK => {
            let p = lparam_point(lp);
            let inside = with(|o| o.active_sel().is_some_and(|s| s.contains(p))).unwrap_or(false);
            if inside {
                run(hwnd, Action::Copy);
            } else {
                // Treat as a normal press so a quick re-click still starts a selection.
                let a = with(|o| o.on_mouse_down(p)).unwrap_or(Action::None);
                run(hwnd, a);
            }
            return 0;
        }
        WM_RBUTTONUP => {
            // Right click: drop the selection, or leave if there is none.
            let had_sel = with(|o| {
                let had = o.active_sel().is_some() && matches!(o.drag, Drag::Idle);
                if had {
                    o.set_sel(None);
                }
                had
            })
            .unwrap_or(false);
            if !had_sel {
                run(hwnd, Action::Close);
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            with(|o| o.cancel_drag());
            return 0;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let a = with(|o| o.on_key(wp as u16)).unwrap_or(Action::None);
            run(hwnd, a);
            return 0;
        }
        WM_DPICHANGED => return 0, // never resize: we always cover the whole virtual screen
        WM_CLOSE => {
            close();
            return 0;
        }
        WM_DESTROY => {
            // Destroyed some other way: make sure the state goes too.
            STATE.with(|s| {
                if let Ok(mut b) = s.try_borrow_mut() {
                    if b.as_ref().is_some_and(|o| o.hwnd == hwnd) {
                        *b = None;
                    }
                }
            });
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

unsafe fn fill_round(hdc: HDC, r: R, radius: i32, fill: u32, border: u32) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let ob = SelectObject(hdc, brush);
    let op = SelectObject(hdc, pen);
    RoundRect(hdc, r.l, r.t, r.r, r.b, radius, radius);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(brush);
    DeleteObject(pen);
}

unsafe fn fill_rect(hdc: HDC, r: R, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(hdc, &r.win(), brush);
    DeleteObject(brush);
}

unsafe fn draw_text(hdc: HDC, font: HFONT, text: &str, r: R, color: u32) {
    let mut w: Vec<u16> = text.encode_utf16().collect();
    let mut rc = r.win();
    let old = SelectObject(hdc, font);
    SetBkMode(hdc, TRANSPARENT as _);
    SetTextColor(hdc, color);
    DrawTextW(hdc, w.as_mut_ptr(), w.len() as i32, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(hdc, old);
}

impl Overlay {
    unsafe fn paint(&mut self) {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(self.hwnd, &mut ps);
        let bb = self.back.dc;
        let dirty = R::from_win(&ps.rcPaint);

        // Backdrop: dimmed everywhere, bright inside the selection.
        BitBlt(bb, dirty.l, dirty.t, dirty.w(), dirty.h(), self.shot.dim.dc, dirty.l, dirty.t, SRCCOPY);
        if let Some(s) = self.active_sel() {
            let i = s.intersect(&dirty);
            if !i.is_empty() {
                BitBlt(bb, i.l, i.t, i.w(), i.h(), self.shot.bright.dc, i.l, i.t, SRCCOPY);
            }
            self.draw_selection(bb, s);
        } else if let Some((r, text)) = self.hint() {
            self.draw_pill(bb, r, text);
        }

        BitBlt(hdc, dirty.l, dirty.t, dirty.w(), dirty.h(), bb, dirty.l, dirty.t, SRCCOPY);
        EndPaint(self.hwnd, &ps);
    }

    unsafe fn draw_pill(&self, hdc: HDC, r: R, text: &str) {
        fill_round(hdc, r, self.px(8.0), PANEL, PANEL_BORDER);
        draw_text(hdc, self.ui_font, text, r, TEXT);
    }

    unsafe fn draw_selection(&self, hdc: HDC, s: R) {
        // Border just outside the selection, so it never hides captured pixels.
        let pen = CreatePen(PS_SOLID, 1, ACCENT);
        let op = SelectObject(hdc, pen);
        let ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        Rectangle(hdc, s.l - 1, s.t - 1, s.r + 1, s.b + 1);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        DeleteObject(pen);

        // Resize grips.
        let hs = self.px(7.0) | 1;
        let half = hs / 2;
        let (cx, cy) = ((s.l + s.r) / 2, (s.t + s.b) / 2);
        let mut points = vec![(s.l, s.t), (s.r, s.t), (s.l, s.b), (s.r, s.b)];
        if s.w() > hs * 4 {
            points.extend([(cx, s.t), (cx, s.b)]);
        }
        if s.h() > hs * 4 {
            points.extend([(s.l, cy), (s.r, cy)]);
        }
        for (x, y) in points {
            let g = R::new(x - half - 1, y - half - 1, x + half + 1, y + half + 1);
            fill_rect(hdc, g, ACCENT);
            fill_rect(hdc, g.inflate(-1), WHITE);
        }

        let (lr, text) = self.size_label(s);
        self.draw_pill(hdc, lr, &text);

        if let Some((bar, buttons)) = self.toolbar() {
            fill_round(hdc, bar, self.px(10.0), PANEL, PANEL_BORDER);
            for (tool, r) in buttons {
                if self.hover == Some(tool) {
                    let bg = if tool == Tool::Close { DANGER } else { PANEL_HOVER };
                    fill_round(hdc, r, self.px(6.0), bg, bg);
                }
                draw_text(hdc, self.icon_font, tool.glyph(), r, TEXT);
            }
            if let Some((tr, text)) = self.tooltip() {
                self.draw_pill(hdc, tr, text);
            }
        }
    }
}
