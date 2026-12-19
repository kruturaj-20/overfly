use crate::win::dpi::virtual_screen_rect;
use crate::win::{OverlayBox, OverlayShape, OverflyError};
use fontdue::{Font, FontSettings};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform,
};

#[cfg(windows)]
use ::windows::core::PCWSTR;
#[cfg(windows)]
use ::windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
#[cfg(windows)]
use ::windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS,
};
#[cfg(windows)]
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostMessageW,
    RegisterClassW, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, HWND_TOPMOST, MSG, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WINDOW_DISPLAY_AFFINITY, WM_APP,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Default, Clone)]
struct OverlayPayload {
    shapes: Vec<OverlayShape>,
    banner: Option<String>,
    banner_color: (u8, u8, u8),
}

#[derive(Clone, Copy)]
struct ClickRipple {
    x: i32,
    y: i32,
    rgb: (u8, u8, u8),
    started: std::time::Instant,
}

static OVERLAY_STATE: Lazy<Mutex<OverlayPayload>> =
    Lazy::new(|| Mutex::new(OverlayPayload::default()));
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static CURSOR_HWND: AtomicIsize = AtomicIsize::new(0);
static CURSOR_POS: Lazy<Mutex<Option<(i32, i32)>>> = Lazy::new(|| Mutex::new(None));
static RIPPLE_HWND: AtomicIsize = AtomicIsize::new(0);
static RIPPLE_STATE: Lazy<Mutex<Option<ClickRipple>>> = Lazy::new(|| Mutex::new(None));

const CURSOR_RING_SIZE: i32 = 56;
const RIPPLE_SIZE: i32 = 96;
const RIPPLE_DURATION_MS: f32 = 220.0;
const RIPPLE_TIMER_ID: usize = 1044;

static UI_FONT: Lazy<Option<Font>> = Lazy::new(|| {
    let candidates = [
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                return Some(font);
            }
        }
    }
    None
});

#[cfg(windows)]
const WM_OVERFLY_REDRAW: u32 = WM_APP + 42;
#[cfg(windows)]
const WM_OVERFLY_CURSOR: u32 = WM_APP + 43;
#[cfg(windows)]
const WM_OVERFLY_RIPPLE: u32 = WM_APP + 44;
#[cfg(windows)]
pub const WDA_EXCLUDEFROMCAPTURE: WINDOW_DISPLAY_AFFINITY = WINDOW_DISPLAY_AFFINITY(0x0000_0011);

/// Returns `true` by default so Overfly's HUD, vector overlays, click ripples, and Review Bar
/// stay invisible to screen capture (`WDA_EXCLUDEFROMCAPTURE`). Set `OVERFLY_ALLOW_SCREEN_RECORDING=1`
/// explicitly when recording Overfly demos or tutorials.
pub fn should_exclude_from_capture() -> bool {
    match std::env::var("OVERFLY_ALLOW_SCREEN_RECORDING") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        Err(_) => true,
    }
}

/// Probes whether this Windows version supports `WDA_EXCLUDEFROMCAPTURE` (Win10 2004+ / Win11).
pub fn probe_capture_exclusion() -> bool {
    #[cfg(windows)]
    unsafe {
        use ::windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetWindowDisplayAffinity};
        let cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        ) else {
            return false;
        };
        let mut actual: u32 = 0;
        let ok = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok()
            && GetWindowDisplayAffinity(hwnd, &mut actual).is_ok()
            && actual == WDA_EXCLUDEFROMCAPTURE.0;
        let _ = DestroyWindow(hwnd);
        ok
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn ensure_overlay_thread() {
    if OVERLAY_HWND.load(Ordering::SeqCst) != 0 {
        return;
    }
    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("overfly-overlay-window".into())
            .spawn(|| unsafe {
                let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();
                let class_name: Vec<u16> = "OverflyOverlayClass\0".encode_utf16().collect();
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(overlay_wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let vrect = virtual_screen_rect();
                let hwnd = match CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WS_POPUP,
                    vrect.x,
                    vrect.y,
                    vrect.width,
                    vrect.height,
                    None,
                    None,
                    hinstance,
                    None,
                ) {
                    Ok(h) => h,
                    Err(_) => return,
                };

                // Critical: exclude our own overlay from Windows.Graphics.Capture & BitBlt screenshots
                if should_exclude_from_capture() {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
                OVERLAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

                // Dedicated tiny 56x56 click-through, capture-excluded AI cursor halo window
                // (pre-rendered once so 60 Hz glide updates take <0.05 ms via SetWindowPos!)
                if let Ok(ch) = CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WS_POPUP,
                    0,
                    0,
                    CURSOR_RING_SIZE,
                    CURSOR_RING_SIZE,
                    None,
                    None,
                    hinstance,
                    None,
                ) {
                    if should_exclude_from_capture() {
                        let _ = SetWindowDisplayAffinity(ch, WDA_EXCLUDEFROMCAPTURE);
                    }
                    paint_cursor_ring_bitmap(ch);
                    let _ = ShowWindow(ch, SW_HIDE);
                    CURSOR_HWND.store(ch.0 as isize, Ordering::SeqCst);
                }

                // Dedicated 96x96 click-through, capture-excluded animated Click Ripple window
                // (36 KB surface — animates smoothly at 60 Hz for 220 ms with zero full-screen redraw!)
                if let Ok(rh) = CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WS_POPUP,
                    0,
                    0,
                    RIPPLE_SIZE,
                    RIPPLE_SIZE,
                    None,
                    None,
                    hinstance,
                    None,
                ) {
                    if should_exclude_from_capture() {
                        let _ = SetWindowDisplayAffinity(rh, WDA_EXCLUDEFROMCAPTURE);
                    }
                    let _ = ShowWindow(rh, SW_HIDE);
                    RIPPLE_HWND.store(rh.0 as isize, Ordering::SeqCst);
                }

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .ok();
    }
}

pub fn set_overlay(
    boxes: Vec<OverlayBox>,
    banner: Option<String>,
    mode: Option<&str>,
) -> Result<(), OverflyError> {
    let shapes = boxes
        .into_iter()
        .map(|b| OverlayShape::Box {
            x: b.x,
            y: b.y,
            width: b.width,
            height: b.height,
            label: b.label,
            color: b.color,
        })
        .collect();
    set_overlay_shapes(shapes, banner, mode)
}

pub fn set_overlay_shapes(
    shapes: Vec<OverlayShape>,
    banner: Option<String>,
    mode: Option<&str>,
) -> Result<(), OverflyError> {
    ensure_overlay_thread();
    let banner_color = match mode {
        Some("act") => (245, 158, 11),  // Amber
        Some("stop") => (239, 68, 68),  // Red
        _ => (56, 189, 248),            // Cyan
    };
    {
        let mut st = OVERLAY_STATE.lock();
        st.shapes = shapes;
        st.banner = banner;
        st.banner_color = banner_color;
    }
    #[cfg(windows)]
    unsafe {
        let mut raw = OVERLAY_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            for _ in 0..15 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                raw = OVERLAY_HWND.load(Ordering::SeqCst);
                if raw != 0 {
                    break;
                }
            }
        }
        if raw != 0 {
            let _ = PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_OVERFLY_REDRAW,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
    Ok(())
}

pub fn clear_overlay() -> Result<(), OverflyError> {
    clear_cursor_beacon();
    set_overlay_shapes(Vec::new(), None, None)
}

/// Smoothly repositions the glowing click-through AI cursor halo ring (`<0.05 ms` via `SetWindowPos`).
pub fn set_cursor_beacon(screen_x: i32, screen_y: i32) {
    *CURSOR_POS.lock() = Some((screen_x, screen_y));
    #[cfg(windows)]
    unsafe {
        let raw = OVERLAY_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            let _ = PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_OVERFLY_CURSOR,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Immediately hides the glowing AI cursor halo ring.
pub fn clear_cursor_beacon() {
    *CURSOR_POS.lock() = None;
    #[cfg(windows)]
    unsafe {
        let raw = OVERLAY_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            let _ = PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_OVERFLY_CURSOR,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Fires a crisp 220 ms 60 Hz expanding click-ripple ring at physical screen coordinates
/// `(screen_x, screen_y)` using a dedicated 96×96 layered window (capture-excluded, click-through).
pub fn trigger_click_ripple(screen_x: i32, screen_y: i32, rgb: (u8, u8, u8)) {
    ensure_overlay_thread();
    *RIPPLE_STATE.lock() = Some(ClickRipple {
        x: screen_x,
        y: screen_y,
        rgb,
        started: std::time::Instant::now(),
    });
    #[cfg(windows)]
    unsafe {
        let raw = OVERLAY_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            let _ = PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_OVERFLY_RIPPLE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[cfg(windows)]
unsafe fn paint_cursor_ring_bitmap(hwnd: HWND) {
    let sz = CURSOR_RING_SIZE as u32;
    let Some(mut pixmap) = Pixmap::new(sz, sz) else {
        return;
    };
    let c = sz as f32 * 0.5;
    // Soft translucent amber glow
    if let Some(outer) = PathBuilder::from_circle(c, c, 24.0) {
        pixmap.fill_path(
            &outer,
            &make_paint(245, 158, 11, 46),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    // Crisp halo + amber ring
    if let Some(ring) = PathBuilder::from_circle(c, c, 17.5) {
        stroke_with_halo(&mut pixmap, &ring, (245, 158, 11), 2.8);
    }
    // Inner bright amber dot
    if let Some(dot) = PathBuilder::from_circle(c, c, 3.0) {
        pixmap.fill_path(
            &dot,
            &make_paint(254, 243, 199, 235),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = CURSOR_RING_SIZE;
    bmi.bmiHeader.biHeight = -CURSOR_RING_SIZE;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
    if let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
        if !bits_ptr.is_null() {
            let src = pixmap.data();
            let dst = core::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len());
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
            let old = SelectObject(mem_dc, dib);
            let dst_pt = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: CURSOR_RING_SIZE,
                cy: CURSOR_RING_SIZE,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                Some(&dst_pt),
                Some(&size),
                mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old);
        }
        let _ = DeleteObject(dib);
    }
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
}

#[cfg(windows)]
unsafe fn sync_cursor_beacon() {
    let raw = CURSOR_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let ch = HWND(raw as *mut core::ffi::c_void);
    let pos = *CURSOR_POS.lock();
    match pos {
        Some((x, y)) => {
            let half = CURSOR_RING_SIZE / 2;
            let _ = SetWindowPos(
                ch,
                HWND_TOPMOST,
                x - half,
                y - half,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        None => {
            let _ = ShowWindow(ch, SW_HIDE);
        }
    }
}

#[cfg(windows)]
unsafe fn tick_click_ripple(owner_hwnd: HWND) {
    let raw = RIPPLE_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        let _ = KillTimer(owner_hwnd, RIPPLE_TIMER_ID);
        return;
    }
    let rh = HWND(raw as *mut core::ffi::c_void);
    let state = *RIPPLE_STATE.lock();
    let Some(ripple) = state else {
        let _ = KillTimer(owner_hwnd, RIPPLE_TIMER_ID);
        let _ = ShowWindow(rh, SW_HIDE);
        return;
    };

    let elapsed_ms = ripple.started.elapsed().as_secs_f32() * 1000.0;
    let t = (elapsed_ms / RIPPLE_DURATION_MS).clamp(0.0, 1.0);
    if t >= 1.0 {
        *RIPPLE_STATE.lock() = None;
        let _ = KillTimer(owner_hwnd, RIPPLE_TIMER_ID);
        let _ = ShowWindow(rh, SW_HIDE);
        return;
    }

    // Ease-out cubic expansion from 10px -> 42px with fading luminous stroke + inner pulse
    let ease = 1.0 - (1.0 - t).powi(3);
    let alpha_outer = ((1.0 - t) * 240.0).round().clamp(0.0, 255.0) as u8;
    let alpha_fill = ((1.0 - t).powi(2) * 72.0).round().clamp(0.0, 255.0) as u8;
    let outer_r = 10.0 + 32.0 * ease;
    let inner_r = 5.0 + 14.0 * ease;

    let sz = RIPPLE_SIZE as u32;
    let Some(mut pixmap) = Pixmap::new(sz, sz) else {
        return;
    };
    let c = sz as f32 * 0.5;
    if let Some(fill_circle) = PathBuilder::from_circle(c, c, outer_r) {
        if alpha_fill > 2 {
            pixmap.fill_path(
                &fill_circle,
                &make_paint(ripple.rgb.0, ripple.rgb.1, ripple.rgb.2, alpha_fill),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let ring_stroke = Stroke {
            width: 3.2 * (1.0 - t * 0.45),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(
            &fill_circle,
            &make_paint(ripple.rgb.0, ripple.rgb.1, ripple.rgb.2, alpha_outer),
            &ring_stroke,
            Transform::identity(),
            None,
        );
    }
    if let Some(inner_circle) = PathBuilder::from_circle(c, c, inner_r) {
        let inner_alpha = ((1.0 - t).powi(2) * 210.0).round().clamp(0.0, 255.0) as u8;
        if inner_alpha > 4 {
            let inner_stroke = Stroke {
                width: 1.8,
                ..Default::default()
            };
            pixmap.stroke_path(
                &inner_circle,
                &make_paint(255, 251, 235, inner_alpha),
                &inner_stroke,
                Transform::identity(),
                None,
            );
        }
    }

    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = RIPPLE_SIZE;
    bmi.bmiHeader.biHeight = -RIPPLE_SIZE;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
    if let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
        if !bits_ptr.is_null() {
            let src = pixmap.data();
            let dst = core::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len());
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
            let old = SelectObject(mem_dc, dib);
            let half = RIPPLE_SIZE / 2;
            let dst_pt = POINT {
                x: ripple.x - half,
                y: ripple.y - half,
            };
            let size = SIZE {
                cx: RIPPLE_SIZE,
                cy: RIPPLE_SIZE,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = ShowWindow(rh, SW_SHOWNOACTIVATE);
            let _ = UpdateLayeredWindow(
                rh,
                screen_dc,
                Some(&dst_pt),
                Some(&size),
                mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old);
        }
        let _ = DeleteObject(dib);
    }
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
}

#[cfg(windows)]
unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_OVERFLY_REDRAW {
        render_overlay(hwnd);
        return LRESULT(0);
    }
    if msg == WM_OVERFLY_CURSOR {
        sync_cursor_beacon();
        return LRESULT(0);
    }
    if msg == WM_OVERFLY_RIPPLE {
        tick_click_ripple(hwnd);
        let _ = SetTimer(hwnd, RIPPLE_TIMER_ID, 16, None);
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == RIPPLE_TIMER_ID {
        tick_click_ripple(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DISPLAYCHANGE || msg == WM_DPICHANGED {
        let vrect = virtual_screen_rect();
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            vrect.x,
            vrect.y,
            vrect.width,
            vrect.height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        render_overlay(hwnd);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn parse_hex_rgb(hex: Option<&str>, fallback: (u8, u8, u8)) -> (u8, u8, u8) {
    let Some(s) = hex else { return fallback };
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 {
        return fallback;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok();
    let g = u8::from_str_radix(&h[2..4], 16).ok();
    let b = u8::from_str_radix(&h[4..6], 16).ok();
    match (r, g, b) {
        (Some(r), Some(g), Some(b)) => (r, g, b),
        _ => fallback,
    }
}

fn make_paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p.anti_alias = true;
    p
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.5 || h <= 0.5 {
        return None;
    }
    let r = radius.min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

fn arrow_path(x1: f32, y1: f32, x2: f32, y2: f32) -> Option<Path> {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = dx.hypot(dy);
    if len < 2.0 {
        return PathBuilder::from_circle(x1, y1, 4.0);
    }
    let ux = dx / len;
    let uy = dy / len;
    let head = (len * 0.35).clamp(12.0, 22.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    for side in [-0.52_f32, 0.52_f32] {
        pb.move_to(x2, y2);
        pb.line_to(x2 - head * (ux + side * uy), y2 - head * (uy - side * ux));
    }
    pb.finish()
}

fn stroke_with_halo(pixmap: &mut Pixmap, path: &Path, rgb: (u8, u8, u8), width: f32) {
    let halo = Stroke {
        width: width + 3.2,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(
        path,
        &make_paint(12, 16, 22, 210),
        &halo,
        Transform::identity(),
        None,
    );
    let accent = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(
        path,
        &make_paint(rgb.0, rgb.1, rgb.2, 245),
        &accent,
        Transform::identity(),
        None,
    );
}

fn measure_text(text: &str, px: f32) -> (i32, i32) {
    if let Some(font) = UI_FONT.as_ref() {
        let mut w = 0.0_f32;
        for ch in text.chars() {
            let m = font.metrics(ch, px);
            w += m.advance_width;
        }
        (w.ceil() as i32, (px * 1.25).ceil() as i32)
    } else {
        ((text.chars().count() as i32) * 8, 16)
    }
}

/// Composites anti-aliased Segoe UI text (premultiplied RGBA) directly into a tiny-skia Pixmap.
fn draw_text_pixmap(pixmap: &mut Pixmap, x: i32, y: i32, text: &str, px: f32, rgb: (u8, u8, u8)) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let dst = pixmap.data_mut();

    let Some(font) = UI_FONT.as_ref() else {
        return;
    };

    let ascent = font
        .horizontal_line_metrics(px)
        .map(|m| m.ascent)
        .unwrap_or(px * 0.8);
    let baseline = y as f32 + ascent;
    let mut cursor_x = x as f32;

    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let gx0 = (cursor_x + metrics.xmin as f32).round() as i32;
        let gy0 = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;

        for row in 0..metrics.height {
            let dy = gy0 + row as i32;
            if dy < 0 || dy >= ph {
                continue;
            }
            for col in 0..metrics.width {
                let dx = gx0 + col as i32;
                if dx < 0 || dx >= pw {
                    continue;
                }
                let cov = bitmap[row * metrics.width + col];
                if cov == 0 {
                    continue;
                }
                let a = cov as u32;
                let inv_a = 255 - a;
                let idx = ((dy as usize) * (pw as usize) + (dx as usize)) * 4;
                // Premultiplied RGBA source-over blend
                let sr = (rgb.0 as u32 * a + 127) / 255;
                let sg = (rgb.1 as u32 * a + 127) / 255;
                let sb = (rgb.2 as u32 * a + 127) / 255;
                dst[idx] = (sr + (dst[idx] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 1] = (sg + (dst[idx + 1] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 2] = (sb + (dst[idx + 2] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 3] = (a + (dst[idx + 3] as u32 * inv_a + 127) / 255).min(255) as u8;
            }
        }
        cursor_x += metrics.advance_width;
    }
}

fn draw_label_pill(
    pixmap: &mut Pixmap,
    x: i32,
    y: i32,
    text: &str,
    accent: (u8, u8, u8),
    font_px: f32,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let clean: String = trimmed.chars().take(64).collect();
    let (tw, th) = measure_text(&clean, font_px);
    let pad_x = 10;
    let pad_y = 5;
    let pill_w = tw + pad_x * 2;
    let pill_h = th + pad_y * 2;
    let max_x = (pixmap.width() as i32 - pill_w - 6).max(4);
    let max_y = (pixmap.height() as i32 - pill_h - 6).max(4);
    let px = x.clamp(4, max_x);
    let py = y.clamp(4, max_y);

    if let Some(bg) = rounded_rect_path(px as f32, py as f32, pill_w as f32, pill_h as f32, 8.0) {
        pixmap.fill_path(
            &bg,
            &make_paint(15, 20, 28, 240),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
        let border = Stroke {
            width: 1.8,
            ..Default::default()
        };
        pixmap.stroke_path(
            &bg,
            &make_paint(accent.0, accent.1, accent.2, 235),
            &border,
            Transform::identity(),
            None,
        );
        draw_text_pixmap(pixmap, px + pad_x, py + pad_y, &clean, font_px, (244, 247, 250));
    }
}

#[cfg(windows)]
unsafe fn render_overlay(hwnd: HWND) {
    let payload = OVERLAY_STATE.lock().clone();
    if payload.shapes.is_empty() && payload.banner.is_none() {
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    }

    let vrect = virtual_screen_rect();
    let width = vrect.width.max(1) as u32;
    let height = vrect.height.max(1) as u32;
    let Some(mut pixmap) = Pixmap::new(width, height) else {
        return;
    };

    // Render all anti-aliased vector shapes
    for shape in &payload.shapes {
        match shape {
            OverlayShape::Box {
                x,
                y,
                width: bw,
                height: bh,
                label,
                color,
            } => {
                let rgb = parse_hex_rgb(color.as_deref(), payload.banner_color);
                let lx = (*x - vrect.x) as f32;
                let ly = (*y - vrect.y) as f32;
                let w = (*bw).max(8) as f32;
                let h = (*bh).max(8) as f32;

                if let Some(path) = rounded_rect_path(lx, ly, w, h, 7.0) {
                    // Never tint large window/screen frames — keep the screen 100% crystal transparent
                    // and only draw a crisp perimeter outline (subtle tint only on small button boxes).
                    let is_frame_outline = w >= 480.0 && h >= 320.0;
                    if !is_frame_outline {
                        pixmap.fill_path(
                            &path,
                            &make_paint(rgb.0, rgb.1, rgb.2, 18),
                            FillRule::Winding,
                            Transform::identity(),
                            None,
                        );
                    }
                    stroke_with_halo(&mut pixmap, &path, rgb, if is_frame_outline { 2.4 } else { 3.0 });
                }
                if let Some(lbl) = label {
                    let ly_pill = if ly > 36.0 { (ly as i32) - 34 } else { (ly as i32) + 8 };
                    draw_label_pill(&mut pixmap, lx as i32, ly_pill, lbl, rgb, 14.0);
                }
            }
            OverlayShape::Circle {
                x,
                y,
                radius,
                label,
                color,
            } => {
                let rgb = parse_hex_rgb(color.as_deref(), payload.banner_color);
                let cx = (*x - vrect.x) as f32;
                let cy = (*y - vrect.y) as f32;
                let r = radius.clamp(8.0, 220.0);

                if let Some(glow) = PathBuilder::from_circle(cx, cy, r + 4.0) {
                    pixmap.fill_path(
                        &glow,
                        &make_paint(rgb.0, rgb.1, rgb.2, 42),
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
                if let Some(ring) = PathBuilder::from_circle(cx, cy, r) {
                    stroke_with_halo(&mut pixmap, &ring, rgb, 3.0);
                }
                if let Some(dot) = PathBuilder::from_circle(cx, cy, 3.5) {
                    pixmap.fill_path(
                        &dot,
                        &make_paint(rgb.0, rgb.1, rgb.2, 245),
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
                if let Some(lbl) = label {
                    draw_label_pill(
                        &mut pixmap,
                        (cx - 40.0) as i32,
                        (cy - r - 36.0) as i32,
                        lbl,
                        rgb,
                        14.0,
                    );
                }
            }
            OverlayShape::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
                color,
            } => {
                let rgb = parse_hex_rgb(color.as_deref(), payload.banner_color);
                let x1 = (*from_x - vrect.x) as f32;
                let y1 = (*from_y - vrect.y) as f32;
                let x2 = (*to_x - vrect.x) as f32;
                let y2 = (*to_y - vrect.y) as f32;
                if let Some(path) = arrow_path(x1, y1, x2, y2) {
                    stroke_with_halo(&mut pixmap, &path, rgb, 3.5);
                }
                if let Some(lbl) = label {
                    let mx = ((x1 + x2) * 0.5) as i32;
                    let my = ((y1 + y2) * 0.5) as i32 - 32;
                    draw_label_pill(&mut pixmap, mx, my, lbl, rgb, 14.0);
                }
            }
            OverlayShape::Label { x, y, text, color } => {
                let rgb = parse_hex_rgb(color.as_deref(), payload.banner_color);
                let lx = *x - vrect.x;
                let ly = *y - vrect.y;
                draw_label_pill(&mut pixmap, lx, ly, text, rgb, 15.0);
            }
        }
    }

    // Optional top-center status badge (positioned at top so it NEVER overlaps bottom-center Overfly bar!)
    if let Some(banner) = &payload.banner {
        if !banner.trim().is_empty() {
            let (tw, _) = measure_text(banner, 14.0);
            let bx = ((width as i32) - (tw + 20)) / 2;
            let by = 16;
            draw_label_pill(&mut pixmap, bx, by, banner, payload.banner_color, 14.0);
        }
    }

    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = width as i32;
    bmi.bmiHeader.biHeight = -(height as i32);
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
    let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        return;
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        return;
    }

    // Convert tiny-skia premultiplied RGBA -> Win32 premultiplied BGRA
    let src = pixmap.data();
    let dst = core::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len());
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }

    let old = SelectObject(mem_dc, dib);
    let dst_pt = POINT {
        x: vrect.x,
        y: vrect.y,
    };
    let size = SIZE {
        cx: width as i32,
        cy: height as i32,
    };
    let src_pt = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    let _ = SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        vrect.x,
        vrect.y,
        width as i32,
        height as i32,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = UpdateLayeredWindow(
        hwnd,
        screen_dc,
        Some(&dst_pt),
        Some(&size),
        mem_dc,
        Some(&src_pt),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );

    SelectObject(mem_dc, old);
    let _ = DeleteObject(dib);
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
}
