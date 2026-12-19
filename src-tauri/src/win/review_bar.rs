//! DPI-scaled, non-activating (`WS_EX_NOACTIVATE` + `MA_NOACTIVATE`), capture-excluded
//! (`WDA_EXCLUDEFROMCAPTURE`) Win32 native inline Review Bar (`Confirm` / `Cancel` / `Stop`).
//!
//! Security guarantees:
//! - Never steals keyboard/window focus from the user's target app.
//! - Ignores synthetic `SendInput` clicks (`GetMessageExtraInfo() == OVERFLY_INPUT_MARKER`),
//!   making it impossible for an LLM or MCP caller to click `Confirm` on its own.
//! - Runs a full-desktop RGBA drift recheck (`abs_diff <= 8` per channel) + foreground HWND check
//!   upon physical confirmation so popups or shifted buttons cancel the action safely.

use crate::core::owner::{ControlOwner, SessionState};
use crate::win::dpi::{primary_screen_rect, PhysicalPixelsGuard};
use crate::win::input::OVERFLY_INPUT_MARKER;
use crate::win::overlay::WDA_EXCLUDEFROMCAPTURE;
use crate::win::verify::{
    capture_confirm_snapshot, check_confirm_drift, MAX_CONFIRM_CHANNEL_DRIFT,
};
use fontdue::{Font, FontSettings};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

#[cfg(windows)]
use ::windows::core::PCWSTR;
#[cfg(windows)]
use ::windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
#[cfg(windows)]
use ::windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, MonitorFromPoint,
    ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS, MONITOR_DEFAULTTONEAREST,
};
#[cfg(windows)]
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use ::windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageExtraInfo, GetMessageW,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassW, SetCursor, SetTimer,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, MSG, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeReviewRequest {
    pub summary: String,
    pub reason: String,
    pub args_preview: Option<String>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeReviewResult {
    pub review_id: String,
    pub approved: bool,
    /// "approved" | "cancelled" | "stopped" | "timed_out" | "drifted"
    pub outcome: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewButton {
    Confirm,
    Cancel,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawDecision {
    Confirm,
    Cancel,
    Stop,
    TimedOut,
}

#[derive(Debug, Clone, Copy)]
struct RectI {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl RectI {
    fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy)]
struct BarLayout {
    width: i32,
    height: i32,
    scale: f32,
    confirm: RectI,
    cancel: RectI,
    stop: RectI,
}

fn compute_bar_layout(scale: f32) -> BarLayout {
    let s = scale.clamp(1.0, 3.0);
    let w = (690.0 * s).round() as i32;
    let h = (82.0 * s).round() as i32;
    let pad = (14.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let btn_h = (36.0 * s).round() as i32;
    let btn_y = (h - btn_h) / 2;

    let stop_w = (68.0 * s).round() as i32;
    let cancel_w = (76.0 * s).round() as i32;
    let confirm_w = (92.0 * s).round() as i32;

    let stop_x = w - pad - stop_w;
    let cancel_x = stop_x - gap - cancel_w;
    let confirm_x = cancel_x - gap - confirm_w;

    BarLayout {
        width: w,
        height: h,
        scale: s,
        confirm: RectI {
            x: confirm_x,
            y: btn_y,
            w: confirm_w,
            h: btn_h,
        },
        cancel: RectI {
            x: cancel_x,
            y: btn_y,
            w: cancel_w,
            h: btn_h,
        },
        stop: RectI {
            x: stop_x,
            y: btn_y,
            w: stop_w,
            h: btn_h,
        },
    }
}

fn hit_test_button(layout: &BarLayout, x: i32, y: i32) -> Option<ReviewButton> {
    if layout.confirm.contains(x, y) {
        Some(ReviewButton::Confirm)
    } else if layout.cancel.contains(x, y) {
        Some(ReviewButton::Cancel)
    } else if layout.stop.contains(x, y) {
        Some(ReviewButton::Stop)
    } else {
        None
    }
}

struct ActiveReview {
    summary: String,
    reason: String,
    deadline: Instant,
    hovered: Option<ReviewButton>,
    layout: BarLayout,
    reply: Option<mpsc::Sender<RawDecision>>,
}

static REVIEW_STATE: Lazy<Mutex<Option<ActiveReview>>> = Lazy::new(|| Mutex::new(None));
static REVIEW_HWND: AtomicIsize = AtomicIsize::new(0);
static REVIEW_SEQ: AtomicU64 = AtomicU64::new(1);

static BAR_FONT: Lazy<Option<Font>> = Lazy::new(|| {
    for path in [
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                return Some(font);
            }
        }
    }
    None
});

#[cfg(windows)]
const WM_REVIEW_UPDATE: u32 = WM_APP + 57;
#[cfg(windows)]
const TIMER_COUNTDOWN_ID: usize = 1;

#[cfg(windows)]
fn primary_monitor_scale() -> f32 {
    unsafe {
        let _dpi = PhysicalPixelsGuard::enter();
        let mon = MonitorFromPoint(POINT { x: 10, y: 10 }, MONITOR_DEFAULTTONEAREST);
        let mut dx: u32 = 96;
        let mut dy: u32 = 96;
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            (dx as f32 / 96.0).clamp(1.0, 3.0)
        } else {
            1.0
        }
    }
}

pub fn ensure_review_bar_thread() {
    if REVIEW_HWND.load(Ordering::SeqCst) != 0 {
        return;
    }
    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("overfly-review-bar".into())
            .spawn(|| unsafe {
                let _dpi = PhysicalPixelsGuard::enter();
                let class_name: Vec<u16> = "OverflyReviewBarClass\0".encode_utf16().collect();
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(review_wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let hwnd = match CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    hinstance,
                    None,
                ) {
                    Ok(h) => h,
                    Err(_) => return,
                };

                if crate::win::overlay::should_exclude_from_capture() {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
                REVIEW_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .ok();
    }
}

/// Immediately cancels any active native review bar (e.g. when `Esc` or `Stop` fires).
pub fn cancel_active_review(as_stop: bool) {
    let tx = {
        let mut g = REVIEW_STATE.lock();
        g.take().and_then(|mut r| r.reply.take())
    };
    if let Some(sender) = tx {
        let _ = sender.send(if as_stop {
            RawDecision::Stop
        } else {
            RawDecision::Cancel
        });
    }
    post_redraw();
}

fn post_redraw() {
    #[cfg(windows)]
    unsafe {
        let raw = REVIEW_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            let _ = PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_REVIEW_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Displays the non-activating native Win32 inline Review Bar and blocks until the user
/// physically clicks `Confirm`/`Cancel`/`Stop`, presses `Esc`, or the countdown expires.
/// Performs full-desktop RGBA drift recheck (`abs_diff <= 8`) upon `Confirm`.
pub fn request_review_blocking(req: NativeReviewRequest) -> NativeReviewResult {
    ensure_review_bar_thread();
    let seq = REVIEW_SEQ.fetch_add(1, Ordering::SeqCst);
    let review_id = format!("rev-{seq}");
    let timeout_secs = req.timeout_secs.unwrap_or(12).clamp(4, 45);

    // Wait briefly for window handle on very first invocation
    for _ in 0..15 {
        if REVIEW_HWND.load(Ordering::SeqCst) != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let owner = ControlOwner::global();
    owner.enter_review(review_id.clone());

    // Capture full-desktop RGBA baseline BEFORE presenting Confirm
    let baseline = capture_confirm_snapshot();

    #[cfg(windows)]
    let scale = primary_monitor_scale();
    #[cfg(not(windows))]
    let scale = 1.0_f32;

    let (tx, rx) = mpsc::channel();
    {
        let mut g = REVIEW_STATE.lock();
        if let Some(mut prev) = g.take() {
            if let Some(old_tx) = prev.reply.take() {
                let _ = old_tx.send(RawDecision::Cancel);
            }
        }
        *g = Some(ActiveReview {
            summary: req.summary,
            reason: req.reason,
            deadline: Instant::now() + Duration::from_secs(timeout_secs),
            hovered: None,
            layout: compute_bar_layout(scale),
            reply: Some(tx),
        });
    }
    post_redraw();

    let decision = rx
        .recv_timeout(Duration::from_secs(timeout_secs + 1))
        .unwrap_or(RawDecision::TimedOut);

    // Ensure bar is hidden immediately
    {
        let mut g = REVIEW_STATE.lock();
        *g = None;
    }
    post_redraw();

    match decision {
        RawDecision::Confirm => {
            owner.exit_review(&review_id);
            let after = capture_confirm_snapshot();
            let drift = check_confirm_drift(&baseline, &after, MAX_CONFIRM_CHANNEL_DRIFT);
            if drift.drifted {
                return NativeReviewResult {
                    review_id,
                    approved: false,
                    outcome: "drifted".into(),
                    reason: drift
                        .reason
                        .or_else(|| Some("Screen changed before confirmation — action cancelled".into())),
                };
            }
            NativeReviewResult {
                review_id,
                approved: true,
                outcome: "approved".into(),
                reason: None,
            }
        }
        RawDecision::Stop => {
            owner.interrupt(SessionState::Stopped, "Emergency stop clicked on review bar");
            NativeReviewResult {
                review_id,
                approved: false,
                outcome: "stopped".into(),
                reason: Some("Stopped by user from inline review bar".into()),
            }
        }
        RawDecision::Cancel => {
            owner.exit_review(&review_id);
            NativeReviewResult {
                review_id,
                approved: false,
                outcome: "cancelled".into(),
                reason: Some("Cancelled by user".into()),
            }
        }
        RawDecision::TimedOut => {
            owner.exit_review(&review_id);
            NativeReviewResult {
                review_id,
                approved: false,
                outcome: "timed_out".into(),
                reason: Some(format!("Confirmation auto-cancelled after {timeout_secs}s")),
            }
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn review_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_REVIEW_UPDATE => {
            render_review_bar(hwnd);
            return LRESULT(0);
        }
        WM_TIMER => {
            let expired = {
                let mut g = REVIEW_STATE.lock();
                if let Some(active) = g.as_mut() {
                    if Instant::now() >= active.deadline {
                        if let Some(tx) = active.reply.take() {
                            let _ = tx.send(RawDecision::TimedOut);
                        }
                        *g = None;
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            };
            render_review_bar(hwnd);
            if expired {
                let _ = KillTimer(hwnd, TIMER_COUNTDOWN_ID);
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let changed = {
                let mut g = REVIEW_STATE.lock();
                if let Some(active) = g.as_mut() {
                    let next = hit_test_button(&active.layout, x, y);
                    if next != active.hovered {
                        active.hovered = next;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if changed {
                render_review_bar(hwnd);
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            let over_btn = REVIEW_STATE
                .lock()
                .as_ref()
                .and_then(|a| a.hovered)
                .is_some();
            let cursor_id = if over_btn { IDC_HAND } else { IDC_ARROW };
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(cur);
                return LRESULT(1);
            }
        }
        WM_LBUTTONDOWN => {
            // Security invariant: NEVER accept synthetic SendInput clicks on the Review Bar!
            if GetMessageExtraInfo().0 as usize == OVERFLY_INPUT_MARKER {
                return LRESULT(0);
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let resolved = {
                let mut g = REVIEW_STATE.lock();
                if let Some(active) = g.as_mut() {
                    match hit_test_button(&active.layout, x, y) {
                        Some(ReviewButton::Confirm) => {
                            let expired = Instant::now() >= active.deadline;
                            let tx = active.reply.take();
                            *g = None;
                            tx.map(|s| {
                                (
                                    s,
                                    if expired {
                                        RawDecision::Cancel
                                    } else {
                                        RawDecision::Confirm
                                    },
                                )
                            })
                        }
                        Some(ReviewButton::Cancel) => {
                            let tx = active.reply.take();
                            *g = None;
                            tx.map(|s| (s, RawDecision::Cancel))
                        }
                        Some(ReviewButton::Stop) => {
                            let tx = active.reply.take();
                            *g = None;
                            tx.map(|s| (s, RawDecision::Stop))
                        }
                        None => None,
                    }
                } else {
                    None
                }
            };
            if let Some((tx, dec)) = resolved {
                let _ = KillTimer(hwnd, TIMER_COUNTDOWN_ID);
                let _ = tx.send(dec);
                render_review_bar(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn make_paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p.anti_alias = true;
    p
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 1.0 || h <= 1.0 {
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

fn measure_text(text: &str, px: f32) -> (i32, i32) {
    if let Some(font) = BAR_FONT.as_ref() {
        let mut w = 0.0_f32;
        for ch in text.chars() {
            w += font.metrics(ch, px).advance_width;
        }
        (w.ceil() as i32, (px * 1.2).ceil() as i32)
    } else {
        ((text.chars().count() as i32) * 8, 16)
    }
}

fn truncate_to_width(text: &str, px: f32, max_w: i32) -> String {
    if max_w <= 16 {
        return String::new();
    }
    let (w, _) = measure_text(text, px);
    if w <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let candidate = format!("{out}{ch}…");
        if measure_text(&candidate, px).0 > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn draw_text(pixmap: &mut Pixmap, x: i32, y: i32, text: &str, px: f32, rgb: (u8, u8, u8)) {
    let Some(font) = BAR_FONT.as_ref() else {
        return;
    };
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let dst = pixmap.data_mut();
    let ascent = font
        .horizontal_line_metrics(px)
        .map(|m| m.ascent)
        .unwrap_or(px * 0.8);
    let baseline = y as f32 + ascent;
    let mut cx = x as f32;

    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let gx0 = (cx + metrics.xmin as f32).round() as i32;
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
                let sr = (rgb.0 as u32 * a + 127) / 255;
                let sg = (rgb.1 as u32 * a + 127) / 255;
                let sb = (rgb.2 as u32 * a + 127) / 255;
                dst[idx] = (sr + (dst[idx] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 1] = (sg + (dst[idx + 1] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 2] = (sb + (dst[idx + 2] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 3] = (a + (dst[idx + 3] as u32 * inv_a + 127) / 255).min(255) as u8;
            }
        }
        cx += metrics.advance_width;
    }
}

fn draw_button(
    pixmap: &mut Pixmap,
    rect: RectI,
    label: &str,
    bg: (u8, u8, u8),
    fg: (u8, u8, u8),
    border: (u8, u8, u8),
    font_px: f32,
    radius: f32,
) {
    if let Some(path) = rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, radius) {
        pixmap.fill_path(&path, &make_paint(bg.0, bg.1, bg.2, 250), FillRule::Winding, Transform::identity(), None);
        let stroke = Stroke {
            width: 1.4,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &make_paint(border.0, border.1, border.2, 220), &stroke, Transform::identity(), None);
    }
    let (tw, th) = measure_text(label, font_px);
    let tx = rect.x + (rect.w - tw) / 2;
    let ty = rect.y + (rect.h - th) / 2;
    draw_text(pixmap, tx, ty, label, font_px, fg);
}

#[cfg(windows)]
unsafe fn render_review_bar(hwnd: HWND) {
    let snapshot = {
        let g = REVIEW_STATE.lock();
        g.as_ref().map(|a| {
            let rem = a
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs();
            (a.summary.clone(), a.reason.clone(), rem, a.hovered, a.layout)
        })
    };

    let Some((summary, reason, rem_secs, hovered, layout)) = snapshot else {
        let _ = KillTimer(hwnd, TIMER_COUNTDOWN_ID);
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    };

    let _ = SetTimer(hwnd, TIMER_COUNTDOWN_ID, 250, None);
    let s = layout.scale;
    let w = layout.width as u32;
    let h = layout.height as u32;
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return;
    };

    // Card shell
    if let Some(bg) = rounded_rect(1.5, 1.5, w as f32 - 3.0, h as f32 - 3.0, 13.0 * s) {
        pixmap.fill_path(&bg, &make_paint(16, 22, 31, 248), FillRule::Winding, Transform::identity(), None);
        let border = Stroke {
            width: 2.0 * s,
            ..Default::default()
        };
        pixmap.stroke_path(&bg, &make_paint(245, 158, 11, 235), &border, Transform::identity(), None);
    }

    // Amber beacon dot
    let dot_x = 20.0 * s;
    let dot_y = 26.0 * s;
    if let Some(halo) = PathBuilder::from_circle(dot_x, dot_y, 9.0 * s) {
        pixmap.fill_path(&halo, &make_paint(245, 158, 11, 65), FillRule::Winding, Transform::identity(), None);
    }
    if let Some(dot) = PathBuilder::from_circle(dot_x, dot_y, 4.5 * s) {
        pixmap.fill_path(&dot, &make_paint(245, 158, 11, 255), FillRule::Winding, Transform::identity(), None);
    }

    let text_x = (36.0 * s).round() as i32;
    let max_text_w = (layout.confirm.x - text_x - (14.0 * s).round() as i32).max(60);
    let title_px = 14.5 * s;
    let sub_px = 12.2 * s;
    let btn_px = 13.0 * s;

    let heading = format!("Confirm action?  ·  Auto-cancels in {}s", rem_secs.max(1));
    let clean_head = truncate_to_width(&heading, title_px, max_text_w);
    draw_text(&mut pixmap, text_x, (14.0 * s).round() as i32, &clean_head, title_px, (248, 250, 252));

    let detail_raw = if reason.trim().is_empty() {
        summary
    } else {
        format!("{summary} — {reason}")
    };
    let clean_detail = truncate_to_width(&detail_raw, sub_px, max_text_w);
    draw_text(&mut pixmap, text_x, (40.0 * s).round() as i32, &clean_detail, sub_px, (186, 200, 218));

    // Buttons with crisp hover highlights
    draw_button(
        &mut pixmap,
        layout.confirm,
        "Confirm",
        if hovered == Some(ReviewButton::Confirm) { (96, 212, 252) } else { (56, 189, 248) },
        (7, 17, 26),
        (125, 211, 252),
        btn_px,
        8.0 * s,
    );
    draw_button(
        &mut pixmap,
        layout.cancel,
        "Cancel",
        if hovered == Some(ReviewButton::Cancel) { (45, 58, 76) } else { (31, 41, 55) },
        (241, 245, 249),
        (100, 116, 139),
        btn_px,
        8.0 * s,
    );
    draw_button(
        &mut pixmap,
        layout.stop,
        "Stop",
        if hovered == Some(ReviewButton::Stop) { (239, 68, 68) } else { (200, 38, 38) },
        (255, 255, 255),
        (248, 113, 113),
        btn_px,
        8.0 * s,
    );

    // Upload premultiplied BGRA via UpdateLayeredWindow docked cleanly below Overfly's pill
    let screen = primary_screen_rect();
    let dst_x = screen.x + ((screen.width - layout.width) / 2).max(8);
    let dst_y = screen.y + (84.0 * s).round() as i32;

    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = layout.width;
    bmi.bmiHeader.biHeight = -layout.height;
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

    let src = pixmap.data();
    let dst = core::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len());
    for (d, px) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        d[0] = px[2];
        d[1] = px[1];
        d[2] = px[0];
        d[3] = px[3];
    }

    let old = SelectObject(mem_dc, dib);
    let dst_pt = POINT { x: dst_x, y: dst_y };
    let size = SIZE {
        cx: layout.width,
        cy: layout.height,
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
        dst_x,
        dst_y,
        layout.width,
        layout.height,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_scaled_review_bar_hit_testing_is_exact() {
        let layout_1x = compute_bar_layout(1.0);
        let layout_2x = compute_bar_layout(2.0);
        assert_eq!(layout_2x.width, layout_1x.width * 2);
        assert_eq!(layout_2x.height, layout_1x.height * 2);

        assert_eq!(
            hit_test_button(
                &layout_2x,
                layout_2x.confirm.x + 10,
                layout_2x.confirm.y + 10
            ),
            Some(ReviewButton::Confirm)
        );
        assert_eq!(
            hit_test_button(
                &layout_2x,
                layout_2x.cancel.x + 10,
                layout_2x.cancel.y + 10
            ),
            Some(ReviewButton::Cancel)
        );
        assert_eq!(
            hit_test_button(&layout_2x, layout_2x.stop.x + 10, layout_2x.stop.y + 10),
            Some(ReviewButton::Stop)
        );
        assert_eq!(hit_test_button(&layout_2x, 4, 4), None);
    }
}
