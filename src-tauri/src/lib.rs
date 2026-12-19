#![recursion_limit = "256"]

pub mod cdp;
pub mod cli;
pub mod core;
pub mod ext_bridge;
pub mod mcp;
pub mod os;
pub mod runner;
pub mod terminal;
pub mod win;

use base64::Engine;
use core::owner::{ControlOwner, SessionSnapshot, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::Arc;
use tauri::{Emitter, Manager};
use win::review_bar::{NativeReviewRequest, NativeReviewResult};
use win::safety::{SafetyController, SafetyEvent};
use win::{
    ActionBaseline, ActionVerification, CapturedFrame, MouseButton, ObservedTarget, OverlayBox,
    OverlayShape, PointElementInfo, SafetyState, UiTreeSnapshot, WindowInfo, WindowRect,
};

#[derive(Debug, Deserialize)]
pub struct ProxyHttpRequest {
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProxyMultipartRequest {
    pub url: String,
    pub headers: HashMap<String, String>,
    pub fields: HashMap<String, String>,
    pub file_field: String,
    pub file_name: String,
    pub file_mime: String,
    pub file_base64: String,
}

#[derive(Debug, Serialize)]
pub struct ProxyHttpResponse {
    pub status: u16,
    pub body: String,
}

#[tauri::command]
fn list_windows() -> Result<Vec<WindowInfo>, String> {
    win::windows::list_windows().map_err(Into::into)
}

#[tauri::command]
fn get_foreground_window() -> Option<WindowInfo> {
    win::windows::get_foreground_window()
}

#[tauri::command]
fn open_url(
    url: String,
    browser: Option<String>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    win::windows::open_url_with_browser(&url, browser.as_deref()).map_err(Into::into)
}

#[tauri::command]
fn activate_window(hwnd: isize, expected_generation: Option<u64>) -> Result<WindowInfo, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    win::windows::activate_window(hwnd).map_err(Into::into)
}

#[tauri::command]
fn restore_target_focus() -> Option<WindowInfo> {
    win::windows::restore_last_external_foreground()
}

#[tauri::command]
fn launch_app(executable: String, expected_generation: Option<u64>) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    win::windows::launch_app(&executable).map_err(Into::into)
}

#[tauri::command]
fn open_folder(folder: String, expected_generation: Option<u64>) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    win::windows::open_folder(&folder).map_err(Into::into)
}

#[tauri::command]
async fn window_control(
    hwnd: isize,
    action: String,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        win::windows::window_control(hwnd, &action)
    })
    .await
    .map_err(|e| format!("Window control task panicked: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
fn list_installed_apps(refresh: Option<bool>) -> Vec<win::apps::InstalledApp> {
    win::apps::list_installed_apps_with_refresh(refresh.unwrap_or(false))
}

#[tauri::command]
async fn capture_window(
    hwnd: isize,
    max_width: Option<u32>,
    jpeg_quality: Option<u8>,
) -> Result<CapturedFrame, String> {
    tokio::task::spawn_blocking(move || {
        win::capture::capture_window(hwnd, max_width.unwrap_or(1280), jpeg_quality.unwrap_or(76))
    })
    .await
    .map_err(|e| format!("Capture task panicked: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn capture_desktop(
    max_width: Option<u32>,
    jpeg_quality: Option<u8>,
) -> Result<CapturedFrame, String> {
    tokio::task::spawn_blocking(move || {
        win::capture::capture_desktop(max_width.unwrap_or(1280), jpeg_quality.unwrap_or(74))
    })
    .await
    .map_err(|e| format!("Desktop capture panicked: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn capture_zoom_crop(
    x: i32,
    y: i32,
    radius_px: Option<i32>,
    out_size: Option<u32>,
    jpeg_quality: Option<u8>,
) -> Result<CapturedFrame, String> {
    tokio::task::spawn_blocking(move || {
        win::capture::capture_zoom_crop(
            x,
            y,
            radius_px.unwrap_or(220),
            out_size.unwrap_or(768),
            jpeg_quality.unwrap_or(86),
        )
    })
    .await
    .map_err(|e| format!("Zoom crop task panicked: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn get_ui_tree(
    hwnd: isize,
    max_elements: Option<usize>,
    disable_diff: Option<bool>,
) -> Result<UiTreeSnapshot, String> {
    tokio::task::spawn_blocking(move || {
        win::uia::get_ui_tree(hwnd, max_elements.unwrap_or(160), disable_diff.unwrap_or(false))
    })
    .await
    .map_err(|e| format!("UIA task panicked: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
fn list_monitors() -> Vec<win::dpi::MonitorInfo> {
    win::dpi::enumerate_monitors()
}

#[tauri::command]
async fn observe_target(
    hwnd: Option<isize>,
    annotate_som: Option<bool>,
    max_width: Option<u32>,
    jpeg_quality: Option<u8>,
) -> Result<ObservedTarget, String> {
    tokio::task::spawn_blocking(move || -> Result<ObservedTarget, win::OverflyError> {
        let mw = max_width.unwrap_or(1280);
        let q = jpeg_quality.unwrap_or(76);
        let (raw, active_window) = if let Some(h) = hwnd {
            let info = win::windows::assert_window_allowed(h)?;
            let raw = win::capture::capture_window_with_rgb(h, mw, q)?;
            (raw, Some(info))
        } else {
            let fg = win::windows::get_foreground_window().filter(|w| w.blocked_reason.is_none());
            let raw = win::capture::capture_desktop_with_rgb(mw, q)?;
            (raw, fg)
        };
        let frame = raw.frame;

        let ui_tree = if let Some(ref win_info) = active_window {
            win::uia::get_ui_tree(win_info.hwnd, 150, false).ok()
        } else {
            None
        };

        let (som_data_url, som_count) = if annotate_som.unwrap_or(true) {
            if let Some(ref tree) = ui_tree {
                let res = if !raw.rgb.is_empty() {
                    win::som::render_som_from_rgb(
                        &raw.rgb,
                        frame.width,
                        frame.height,
                        &frame,
                        &tree.elements,
                        q,
                    )
                } else {
                    win::som::render_som_frame(&frame, &tree.elements, q)
                };
                match res {
                    Ok((url, count)) if count > 0 => (Some(url), count),
                    _ => (None, 0),
                }
            } else {
                (None, 0)
            }
        } else {
            (None, 0)
        };

        let _ = ControlOwner::global().bump_observation();
        Ok(ObservedTarget {
            frame,
            som_data_url,
            som_count,
            active_window,
            ui_tree,
        })
    })
    .await
    .map_err(|e| format!("Observe target task panicked: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn locate_element(hwnd: isize, element_index: usize) -> Result<WindowRect, String> {
    tokio::task::spawn_blocking(move || win::uia::locate_cached_element(hwnd, element_index))
        .await
        .map_err(|e| format!("Locate element task panicked: {e}"))?
        .map_err(Into::into)
}

#[tauri::command]
async fn inspect_point_element(x: i32, y: i32) -> Result<PointElementInfo, String> {
    tokio::task::spawn_blocking(move || win::uia::inspect_point_element(x, y))
        .await
        .map_err(|e| format!("Inspect point task panicked: {e}"))?
        .map_err(Into::into)
}

#[tauri::command]
async fn capture_action_baseline(roi_x: i32, roi_y: i32) -> Result<ActionBaseline, String> {
    tokio::task::spawn_blocking(move || win::verify::capture_action_baseline(roi_x, roi_y))
        .await
        .map_err(|e| format!("Capture baseline task panicked: {e}"))
}

#[tauri::command]
async fn settle_and_verify(
    baseline: ActionBaseline,
    max_wait_ms: Option<u64>,
) -> Result<ActionVerification, String> {
    tokio::task::spawn_blocking(move || {
        win::verify::settle_and_verify(&baseline, max_wait_ms.unwrap_or(420))
    })
    .await
    .map_err(|e| format!("Settle verify task panicked: {e}"))
}

#[tauri::command]
async fn click_point(
    hwnd: Option<isize>,
    x: i32,
    y: i32,
    relative_to_window: Option<bool>,
    button: Option<MouseButton>,
    click_count: Option<u8>,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        let (sx, sy) = if let Some(h) = hwnd {
            let info = win::windows::activate_window(h)?;
            if relative_to_window.unwrap_or(true) {
                (info.rect.x + x, info.rect.y + y)
            } else {
                (x, y)
            }
        } else {
            (x, y)
        };
        let _ = win::windows::check_point_accessible(hwnd, sx, sy)?;
        win::input::click_point(sx, sy, button.unwrap_or(MouseButton::Left), click_count.unwrap_or(1))
    })
    .await
    .map_err(|e| format!("Click task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn click_element(
    hwnd: isize,
    element_index: usize,
    button: Option<MouseButton>,
    click_count: Option<u8>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || -> Result<String, win::OverflyError> {
        ControlOwner::global().assert_generation(expected_generation)?;
        let _ = win::windows::activate_window(hwnd)?;
        if let Ok(rect) = win::uia::locate_cached_element(hwnd, element_index) {
            let gx = rect.x + rect.width / 2;
            let gy = rect.y + rect.height / 2;
            let _ = win::windows::check_point_accessible(Some(hwnd), gx, gy)?;
            let _ = win::input::move_mouse(gx, gy);
        }
        let (cx, cy, invoked) = win::uia::invoke_or_locate_element(hwnd, element_index)?;
        if invoked && matches!(button.unwrap_or(MouseButton::Left), MouseButton::Left) && click_count.unwrap_or(1) == 1 {
            win::overlay::trigger_click_ripple(cx, cy, (245, 158, 11));
            return Ok(format!("Invoked element [{element_index}] via UI Automation at ({cx}, {cy})"));
        }
        let _ = win::windows::check_point_accessible(Some(hwnd), cx, cy)?;
        win::input::click_point(cx, cy, button.unwrap_or(MouseButton::Left), click_count.unwrap_or(1))?;
        Ok(format!("Clicked element [{element_index}] at ({cx}, {cy})"))
    })
    .await
    .map_err(|e| format!("Element click task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn set_element_value(
    hwnd: isize,
    element_index: usize,
    value: String,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        let _ = win::windows::activate_window(hwnd)?;
        win::uia::set_element_value(hwnd, element_index, value)
    })
    .await
    .map_err(|e| format!("Set value task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn move_mouse(
    hwnd: Option<isize>,
    x: i32,
    y: i32,
    relative_to_window: Option<bool>,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        let (sx, sy) = if let Some(h) = hwnd {
            let info = win::windows::assert_window_allowed(h)?;
            if relative_to_window.unwrap_or(true) {
                (info.rect.x + x, info.rect.y + y)
            } else {
                (x, y)
            }
        } else {
            (x, y)
        };
        win::input::move_mouse(sx, sy)
    })
    .await
    .map_err(|e| format!("Move task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn scroll_at(
    hwnd: Option<isize>,
    x: i32,
    y: i32,
    delta_x: i32,
    delta_y: i32,
    relative_to_window: Option<bool>,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        let (sx, sy) = if let Some(h) = hwnd {
            let info = win::windows::activate_window(h)?;
            if relative_to_window.unwrap_or(true) {
                (info.rect.x + x, info.rect.y + y)
            } else {
                (x, y)
            }
        } else {
            (x, y)
        };
        let _ = win::windows::check_point_accessible(hwnd, sx, sy)?;
        win::input::scroll_at(sx, sy, delta_x, delta_y)
    })
    .await
    .map_err(|e| format!("Scroll task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn drag_points(
    hwnd: Option<isize>,
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    relative_to_window: Option<bool>,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        let (fx, fy, tx, ty) = if let Some(h) = hwnd {
            let info = win::windows::activate_window(h)?;
            if relative_to_window.unwrap_or(true) {
                (info.rect.x + from_x, info.rect.y + from_y, info.rect.x + to_x, info.rect.y + to_y)
            } else {
                (from_x, from_y, to_x, to_y)
            }
        } else {
            (from_x, from_y, to_x, to_y)
        };
        let _ = win::windows::check_point_accessible(hwnd, fx, fy)?;
        let _ = win::windows::check_point_accessible(hwnd, tx, ty)?;
        win::input::drag_points(fx, fy, tx, ty, 12)
    })
    .await
    .map_err(|e| format!("Drag task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn type_text(
    hwnd: Option<isize>,
    text: String,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        if let Some(h) = hwnd {
            let _ = win::windows::activate_window(h)?;
        }
        win::input::type_text(&text)
    })
    .await
    .map_err(|e| format!("Type task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn press_key(
    hwnd: Option<isize>,
    key: String,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        if let Some(h) = hwnd {
            let _ = win::windows::activate_window(h)?;
        }
        win::input::press_key_chord(&key)
    })
    .await
    .map_err(|e| format!("Key press task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn paste_text(
    hwnd: Option<isize>,
    text: String,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        if let Some(h) = hwnd {
            let _ = win::windows::activate_window(h)?;
        }
        win::input::paste_text(&text)
    })
    .await
    .map_err(|e| format!("Paste task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
async fn paste_rich(
    hwnd: Option<isize>,
    text: String,
    format: Option<String>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global().assert_generation(expected_generation)?;
        if let Some(h) = hwnd {
            let _ = win::windows::activate_window(h)?;
        }
        win::clipboard::paste_rich(&text, format.as_deref().unwrap_or("text"))
    })
    .await
    .map_err(|e| format!("Rich paste task failed: {e}"))?
    .map_err(Into::into)
}

#[tauri::command]
fn set_overlay(
    boxes: Vec<OverlayBox>,
    banner: Option<String>,
    mode: Option<String>,
) -> Result<(), String> {
    win::overlay::set_overlay(boxes, banner, mode.as_deref()).map_err(Into::into)
}

#[tauri::command]
fn set_overlay_shapes(
    shapes: Vec<OverlayShape>,
    banner: Option<String>,
    mode: Option<String>,
) -> Result<(), String> {
    let _ = ControlOwner::global().bump_scene();
    win::overlay::set_overlay_shapes(shapes, banner, mode.as_deref()).map_err(Into::into)
}

#[tauri::command]
fn clear_overlay() -> Result<(), String> {
    let _ = ControlOwner::global().bump_scene();
    win::overlay::clear_overlay().map_err(Into::into)
}

#[tauri::command]
fn begin_session_turn(mode: String) -> SessionSnapshot {
    ControlOwner::global().begin_turn(&mode)
}

#[tauri::command]
fn end_session_turn(generation_id: u64) -> SessionSnapshot {
    ControlOwner::global().end_turn(generation_id)
}

#[tauri::command]
fn interrupt_session(reason: Option<String>) -> SessionSnapshot {
    ControlOwner::global().interrupt(
        SessionState::Stopped,
        reason.unwrap_or_else(|| "Stop requested by user".into()),
    )
}

#[tauri::command]
fn get_session_snapshot() -> SessionSnapshot {
    ControlOwner::global().snapshot()
}

#[tauri::command]
async fn request_native_review(req: NativeReviewRequest) -> Result<NativeReviewResult, String> {
    tokio::task::spawn_blocking(move || win::review_bar::request_review_blocking(req))
        .await
        .map_err(|e| format!("Native review task panicked: {e}"))
}

#[tauri::command]
async fn show_bar_menu(app: tauri::AppHandle, theme: Option<String>) -> Result<Option<String>, String> {
    let Some(w) = app.get_webview_window("main") else {
        return Err("Main window not found".into());
    };
    #[cfg(windows)]
    let anchor_hwnd = w.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    #[cfg(not(windows))]
    let anchor_hwnd = 0isize;
    let theme_str = theme.unwrap_or_else(|| "raycast".into());
    tokio::task::spawn_blocking(move || win::popup_menu::show_menu_blocking(anchor_hwnd, &theme_str))
        .await
        .map_err(|e| format!("Popup menu task panicked: {e}"))
}

#[tauri::command]
fn set_turn_active(active: bool) -> SafetyState {
    let ctrl = SafetyController::global();
    ctrl.set_turn_active(active);
    ctrl.state()
}

#[cfg(windows)]
fn exclude_webview_from_capture(w: &tauri::WebviewWindow) {
    if !win::overlay::should_exclude_from_capture() {
        return;
    }
    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::UI::WindowsAndMessaging::SetWindowDisplayAffinity;
    if let Ok(raw) = w.hwnd() {
        unsafe {
            let _ = SetWindowDisplayAffinity(
                HWND(raw.0 as *mut std::ffi::c_void),
                win::overlay::WDA_EXCLUDEFROMCAPTURE,
            );
        }
    }
}

#[cfg(not(windows))]
fn exclude_webview_from_capture(_w: &tauri::WebviewWindow) {}

fn work_area_bounds(w: &tauri::WebviewWindow) -> (f64, f64, f64, f64) {
    let mon = w
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| w.primary_monitor().ok().flatten());
    if let Some(m) = mon {
        let wa = m.work_area();
        return (
            wa.position.x as f64,
            wa.position.y as f64,
            wa.size.width as f64,
            wa.size.height as f64,
        );
    }
    (0.0, 0.0, 1920.0, 1040.0)
}

static IN_HUD_MODE: AtomicBool = AtomicBool::new(true);
static IN_DIALOG_MODE: AtomicBool = AtomicBool::new(false);
static USER_MOVED: AtomicBool = AtomicBool::new(false);
static ANCHOR_X: AtomicI32 = AtomicI32::new(0);
static ANCHOR_Y: AtomicI32 = AtomicI32::new(0);
static LAST_SET_X: AtomicI32 = AtomicI32::new(i32::MIN);
static LAST_SET_Y: AtomicI32 = AtomicI32::new(i32::MIN);
static LAST_DOCK_CODE: AtomicU8 = AtomicU8::new(2);

fn compute_dock_rect(
    w: &tauri::WebviewWindow,
    logical_w: f64,
    logical_h: f64,
    dock: &str,
) -> (i32, i32, i32, i32) {
    let scale = w.scale_factor().unwrap_or(1.0);
    let (wa_x, wa_y, wa_w, wa_h) = work_area_bounds(w);
    let phys_w = (logical_w * scale).round().min((wa_w - 16.0).max(48.0));
    let phys_h = (logical_h * scale).round().min((wa_h - 16.0).max(44.0));

    let (x, y) = match dock {
        "bottom_center" => {
            let margin_bottom = 16.0 * scale;
            (
                (wa_x + (wa_w - phys_w) * 0.5).max(wa_x + 8.0),
                (wa_y + wa_h - phys_h - margin_bottom).max(wa_y + 8.0),
            )
        }
        "bottom_right" => {
            let margin_x = 18.0 * scale;
            let margin_y = 14.0 * scale;
            (
                (wa_x + wa_w - phys_w - margin_x).max(wa_x + 8.0),
                (wa_y + wa_h - phys_h - margin_y).max(wa_y + 8.0),
            )
        }
        "center" => (
            (wa_x + (wa_w - phys_w) * 0.5).max(wa_x + 8.0),
            (wa_y + (wa_h - phys_h) * 0.5).max(wa_y + 8.0),
        ),
        _ => {
            let margin_top = 12.0 * scale;
            (
                (wa_x + (wa_w - phys_w) * 0.5).max(wa_x + 8.0),
                wa_y + margin_top,
            )
        }
    };
    (x.round() as i32, y.round() as i32, phys_w as i32, phys_h as i32)
}

fn clamp_to_work_area(
    w: &tauri::WebviewWindow,
    desired_x: i32,
    desired_y: i32,
    logical_w: f64,
    logical_h: f64,
) -> (i32, i32, i32, i32) {
    let scale = w.scale_factor().unwrap_or(1.0);
    let (wa_x, wa_y, wa_w, wa_h) = work_area_bounds(w);
    let phys_w = (logical_w * scale).round().min((wa_w - 12.0).max(48.0));
    let phys_h = (logical_h * scale).round().min((wa_h - 12.0).max(44.0));
    let min_x = wa_x + 6.0;
    let max_x = (wa_x + wa_w - phys_w - 6.0).max(min_x);
    let min_y = wa_y + 6.0;
    let max_y = (wa_y + wa_h - phys_h - 6.0).max(min_y);
    let x = (desired_x as f64).clamp(min_x, max_x).round() as i32;
    let y = (desired_y as f64).clamp(min_y, max_y).round() as i32;
    (x, y, phys_w as i32, phys_h as i32)
}

fn apply_window_rect(w: &tauri::WebviewWindow, x: i32, y: i32, phys_w: i32, phys_h: i32) {
    LAST_SET_X.store(x, Ordering::Relaxed);
    LAST_SET_Y.store(y, Ordering::Relaxed);
    if !move_resize_noactivate(w, x, y, phys_w, phys_h) {
        let _ = w.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
            phys_w.max(48) as u32,
            phys_h.max(44) as u32,
        )));
        let _ = w.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(x, y)));
    }
}

fn position_at_dock(w: &tauri::WebviewWindow, logical_w: f64, logical_h: f64, dock: &str) {
    let (x, y, phys_w, phys_h) = compute_dock_rect(w, logical_w, logical_h, dock);
    apply_window_rect(w, x, y, phys_w, phys_h);
}

#[cfg(windows)]
fn move_resize_noactivate(
    w: &tauri::WebviewWindow,
    x: i32,
    y: i32,
    phys_w: i32,
    phys_h: i32,
) -> bool {
    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOZORDER,
    };
    if let Ok(raw) = w.hwnd() {
        unsafe {
            return SetWindowPos(
                HWND(raw.0 as *mut std::ffi::c_void),
                HWND_TOPMOST,
                x,
                y,
                phys_w,
                phys_h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .is_ok();
        }
    }
    false
}

#[cfg(not(windows))]
fn move_resize_noactivate(
    _w: &tauri::WebviewWindow,
    _x: i32,
    _y: i32,
    _phys_w: i32,
    _phys_h: i32,
) -> bool {
    false
}

/// Positions and resizes the HUD window while preserving any manual drag position.
/// Returns `true` when the pill bar is anchored to the bottom of its HWND (menu/ticker opens upward).
#[tauri::command]
fn set_hud_layout(
    app: tauri::AppHandle,
    layout: String,
    dock: Option<String>,
) -> Result<bool, String> {
    let Some(w) = app.get_webview_window("main") else {
        return Err("Main window not found".into());
    };
    let dock_str = dock.as_deref().unwrap_or("bottom_center");
    let dock_code: u8 = match dock_str {
        "bottom_center" => 2,
        "top_center" => 1,
        _ => 0,
    };
    let prev_dock = LAST_DOCK_CODE.swap(dock_code, Ordering::Relaxed);
    if prev_dock != dock_code {
        // User explicitly switched dock position in Settings — snap cleanly to new dock.
        USER_MOVED.store(false, Ordering::Relaxed);
    }

    let was_hud = IN_HUD_MODE.load(Ordering::Relaxed);
    let user_moved = USER_MOVED.load(Ordering::Relaxed);
    let anchor_x = ANCHOR_X.load(Ordering::Relaxed);
    let anchor_y = ANCHOR_Y.load(Ordering::Relaxed);
    let scale = w.scale_factor().unwrap_or(1.0);
    let (_, wa_y, _, wa_h) = work_area_bounds(&w);
    let mut opens_up = dock_str == "bottom_right" || dock_str == "bottom_center";

    match layout.as_str() {
        "puck" => {
            if !was_hud {
                let _ = w.set_shadow(false);
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
            }
            if user_moved {
                let (x, y, pw, ph) = clamp_to_work_area(&w, anchor_x, anchor_y, 70.0, 70.0);
                apply_window_rect(&w, x, y, pw, ph);
            } else {
                position_at_dock(&w, 70.0, 70.0, dock_str);
            }
            IN_HUD_MODE.store(true, Ordering::Relaxed);
            IN_DIALOG_MODE.store(false, Ordering::Relaxed);
        }
        "puck_active" => {
            if !was_hud {
                let _ = w.set_shadow(false);
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
            }
            if user_moved {
                let (x, y, pw, ph) = clamp_to_work_area(&w, anchor_x, anchor_y, 326.0, 52.0);
                apply_window_rect(&w, x, y, pw, ph);
            } else {
                position_at_dock(&w, 326.0, 52.0, dock_str);
            }
            IN_HUD_MODE.store(true, Ordering::Relaxed);
            IN_DIALOG_MODE.store(false, Ordering::Relaxed);
        }
        "pill" => {
            if !was_hud {
                let _ = w.set_shadow(false);
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
            }
            let (x, y, pw, ph) = if user_moved {
                clamp_to_work_area(&w, anchor_x, anchor_y, 540.0, 52.0)
            } else {
                compute_dock_rect(&w, 540.0, 52.0, dock_str)
            };
            opens_up = (y as f64) + (184.0 * scale) > (wa_y + wa_h - 6.0);
            apply_window_rect(&w, x, y, pw, ph);
            IN_HUD_MODE.store(true, Ordering::Relaxed);
            IN_DIALOG_MODE.store(false, Ordering::Relaxed);
        }
        "pill_ticker" => {
            if !was_hud {
                let _ = w.set_shadow(false);
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
            }
            let (bar_x, bar_y, _, bar_h) = if user_moved {
                clamp_to_work_area(&w, anchor_x, anchor_y, 540.0, 52.0)
            } else {
                compute_dock_rect(&w, 540.0, 52.0, dock_str)
            };
            let ticker_h = (128.0 * scale).round() as i32;
            opens_up = (bar_y as f64) + (ticker_h as f64) > (wa_y + wa_h - 6.0);
            let target_y = if opens_up {
                bar_y + bar_h - ticker_h
            } else {
                bar_y
            };
            let (x, y, pw, ph) = clamp_to_work_area(&w, bar_x, target_y, 540.0, 128.0);
            apply_window_rect(&w, x, y, pw, ph);
            IN_HUD_MODE.store(true, Ordering::Relaxed);
            IN_DIALOG_MODE.store(false, Ordering::Relaxed);
        }
        "pill_menu" => {
            if !was_hud {
                let _ = w.set_shadow(false);
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
            }
            let (bar_x, bar_y, _, bar_h) = if user_moved {
                clamp_to_work_area(&w, anchor_x, anchor_y, 540.0, 52.0)
            } else {
                compute_dock_rect(&w, 540.0, 52.0, dock_str)
            };
            let menu_h = (184.0 * scale).round() as i32;
            opens_up = (bar_y as f64) + (menu_h as f64) > (wa_y + wa_h - 6.0);
            let target_y = if opens_up {
                bar_y + bar_h - menu_h
            } else {
                bar_y
            };
            let (x, y, pw, ph) = clamp_to_work_area(&w, bar_x, target_y, 540.0, 184.0);
            apply_window_rect(&w, x, y, pw, ph);
            IN_HUD_MODE.store(true, Ordering::Relaxed);
            IN_DIALOG_MODE.store(false, Ordering::Relaxed);
        }
        "pill_dialog" => {
            if !was_hud {
                let _ = w.set_shadow(false);
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
            }
            IN_DIALOG_MODE.store(true, Ordering::Relaxed);
            position_at_dock(&w, 640.0, 520.0, "center");
            IN_HUD_MODE.store(true, Ordering::Relaxed);
        }
        "studio" => {
            IN_HUD_MODE.store(false, Ordering::Relaxed);
            IN_DIALOG_MODE.store(false, Ordering::Relaxed);
            let _ = w.set_shadow(true);
            let _ = w.set_decorations(true);
            let _ = w.set_always_on_top(false);
            let _ = w.set_size(tauri::Size::Logical(tauri::LogicalSize::new(1140.0, 740.0)));
            let _ = w.center();
        }
        other => {
            return Err(format!("Unknown HUD layout '{other}'"));
        }
    }
    if !was_hud {
        exclude_webview_from_capture(&w);
    }
    Ok(opens_up)
}

#[tauri::command]
fn reset_safety_stop() -> SafetyState {
    let _ = ControlOwner::global().resume();
    SafetyController::global().state()
}

#[tauri::command]
fn get_safety_state() -> SafetyState {
    SafetyController::global().state()
}

#[tauri::command]
fn set_allow_terminals(allow: bool) -> bool {
    let ctrl = SafetyController::global();
    ctrl.set_allow_terminals(allow);
    ctrl.allow_terminals()
}

#[tauri::command]
async fn voice_probe_devices() -> Result<win::audio::AudioDeviceProbe, String> {
    tokio::task::spawn_blocking(win::audio::probe_audio_devices)
        .await
        .map_err(|e| format!("Audio probe panicked: {e}"))
}

#[tauri::command]
async fn voice_start_utterance(live_local_stt: Option<bool>) -> Result<(), String> {
    let live = live_local_stt.unwrap_or(false);
    tokio::task::spawn_blocking(move || win::audio::start_utterance_capture(live))
        .await
        .map_err(|e| format!("Voice start task panicked: {e}"))?
}

#[tauri::command]
async fn voice_start_continuous(live_local_stt: Option<bool>) -> Result<(), String> {
    let live = live_local_stt.unwrap_or(false);
    tokio::task::spawn_blocking(move || win::audio::start_continuous_utterance_capture(live))
        .await
        .map_err(|e| format!("Continuous voice task panicked: {e}"))?
}

#[tauri::command]
fn voice_set_tts_speaking(speaking: bool) {
    win::audio::set_tts_speaking(speaking);
}

#[tauri::command]
fn voice_allows_activity() -> bool {
    win::audio::allows_voice_activity()
}

#[tauri::command]
fn voice_stop_utterance() {
    win::audio::stop_utterance_capture();
}

#[tauri::command]
fn voice_cancel() {
    win::audio::cancel_utterance_capture();
}

#[tauri::command]
async fn voice_live_start() -> Result<(), String> {
    tokio::task::spawn_blocking(win::audio::start_live_stream)
        .await
        .map_err(|e| format!("Live mic start task panicked: {e}"))?
}

#[tauri::command]
async fn voice_live_play_pcm24k(base64_pcm: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || win::audio::play_live_pcm24k(&base64_pcm))
        .await
        .map_err(|e| format!("Live playback task panicked: {e}"))?
}

#[tauri::command]
fn voice_live_interrupt_playback() {
    win::audio::interrupt_playback();
}

#[tauri::command]
fn voice_live_stop() {
    win::audio::stop_live_stream();
}

#[tauri::command]
async fn voice_transcribe_local_wav(
    wav_base64: String,
) -> Result<win::audio::LocalTranscriptResult, String> {
    tokio::task::spawn_blocking(move || win::audio::transcribe_wav_local_windows(&wav_base64))
        .await
        .map_err(|e| format!("Local speech recognition task panicked: {e}"))?
}

#[tauri::command]
async fn voice_warmup_local_stt() -> Result<String, String> {
    tokio::task::spawn_blocking(win::audio::warmup_local_stt)
        .await
        .map_err(|e| format!("Local STT warmup panicked: {e}"))
}

#[tauri::command]
fn get_platform_info() -> os::PlatformInfo {
    os::platform_info()
}

#[tauri::command]
fn secrets_load() -> Result<HashMap<String, String>, String> {
    core::secrets::load_secrets()
}

#[tauri::command]
fn secrets_save(secrets: HashMap<String, String>) -> Result<String, String> {
    core::secrets::save_secrets(secrets)
}

#[tauri::command]
fn load_overfly_config() -> core::config::OverflyTomlConfig {
    core::config::load_overfly_toml()
}

#[tauri::command]
async fn cdp_probe() -> cdp::CdpStatus {
    cdp::probe_cdp().await
}

#[tauri::command]
async fn cdp_list_tabs() -> Result<Vec<cdp::CdpTab>, String> {
    cdp::list_tabs().await
}

#[tauri::command]
async fn cdp_switch_tab(
    tab_id: String,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    cdp::switch_tab(&tab_id).await
}

#[tauri::command]
async fn cdp_new_tab(
    url: String,
    expected_generation: Option<u64>,
) -> Result<cdp::CdpTab, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    cdp::new_tab(&url).await
}

#[tauri::command]
async fn cdp_inspect_page(tab_id: Option<String>) -> Result<cdp::CdpPageSnapshot, String> {
    cdp::inspect_page(tab_id.as_deref()).await
}

#[tauri::command]
async fn cdp_click(
    index: usize,
    tab_id: Option<String>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    cdp::click_element(index, tab_id.as_deref()).await
}

#[tauri::command]
async fn cdp_type(
    index: usize,
    text: String,
    submit: Option<bool>,
    clear: Option<bool>,
    tab_id: Option<String>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    cdp::type_into_element(
        index,
        &text,
        submit.unwrap_or(false),
        clear.unwrap_or(true),
        tab_id.as_deref(),
    )
    .await
}

#[tauri::command]
async fn cdp_navigate(
    url: String,
    tab_id: Option<String>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    ControlOwner::global()
        .assert_generation(expected_generation)
        .map_err(String::from)?;
    cdp::navigate(&url, tab_id.as_deref()).await
}

#[tauri::command]
async fn cdp_read_text(tab_id: Option<String>) -> Result<String, String> {
    cdp::read_page_text(tab_id.as_deref()).await
}

#[tauri::command]
async fn cdp_launch_browser(
    browser: Option<String>,
    start_url: Option<String>,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        cdp::launch_browser_with_cdp(browser.as_deref(), start_url.as_deref())
    })
    .await
    .map_err(|e| format!("CDP browser launch panicked: {e}"))?
}

#[tauri::command]
async fn terminal_probe_clis() -> Result<Vec<terminal::CodingCliInfo>, String> {
    tokio::task::spawn_blocking(terminal::probe_coding_clis)
        .await
        .map_err(|e| format!("CLI probe panicked: {e}"))
}

#[tauri::command]
async fn terminal_run_command(
    command: String,
    cwd: Option<String>,
    timeout_secs: Option<u64>,
    expected_generation: Option<u64>,
) -> Result<terminal::TerminalCommandResult, String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global()
            .assert_generation(expected_generation)
            .map_err(String::from)?;
        terminal::run_terminal_command(&command, cwd.as_deref(), timeout_secs.unwrap_or(30))
    })
    .await
    .map_err(|e| format!("Terminal command panicked: {e}"))?
}

#[tauri::command]
async fn terminal_launch_coding_cli(
    tool: String,
    prompt: String,
    cwd: Option<String>,
    visible_terminal: Option<bool>,
    expected_generation: Option<u64>,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        ControlOwner::global()
            .assert_generation(expected_generation)
            .map_err(String::from)?;
        terminal::launch_coding_cli(
            &tool,
            &prompt,
            cwd.as_deref(),
            visible_terminal.unwrap_or(true),
        )
    })
    .await
    .map_err(|e| format!("Coding CLI launch panicked: {e}"))?
}

pub const MAX_PROXY_RESPONSE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB
pub const MAX_PROXY_STREAM_BYTES: usize = 16 * 1024 * 1024; // 16 MiB
pub const MAX_PROXY_MULTIPART_BYTES: usize = 25 * 1024 * 1024; // 25 MiB decoded upload
pub const MAX_PROXY_REDIRECTS: usize = 5;

const BLOCKED_METADATA_HOSTS: &[&str] = &[
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "instance-data.ec2.internal",
    "metadata.azure.internal",
    "metadata.tencentyun.com",
    "metadata.alibaba.internal",
];

const SENSITIVE_REDIRECT_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "cookie",
    "proxy-authorization",
];

fn validate_proxy_ipv4(ip: std::net::Ipv4Addr) -> Result<(), String> {
    if ip.is_loopback() {
        return Ok(());
    }
    if ip.is_unspecified() || ip.octets()[0] == 0 {
        return Err(format!("Blocked unspecified IPv4 address ({ip})"));
    }
    if ip.is_link_local() {
        return Err(format!(
            "Blocked link-local / cloud metadata IPv4 address ({ip})"
        ));
    }
    if ip.is_broadcast() || ip.is_multicast() {
        return Err(format!("Blocked broadcast/multicast IPv4 address ({ip})"));
    }
    Ok(())
}

fn validate_proxy_ipv6(ip: std::net::Ipv6Addr) -> Result<(), String> {
    if ip.is_loopback() {
        return Ok(());
    }
    if ip.is_unspecified() {
        return Err("Blocked unspecified IPv6 address (::)".into());
    }
    let seg0 = ip.segments()[0];
    if (seg0 & 0xffc0) == 0xfe80 {
        return Err(format!("Blocked link-local IPv6 address ({ip})"));
    }
    if ip.is_multicast() {
        return Err(format!("Blocked multicast IPv6 address ({ip})"));
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        validate_proxy_ipv4(v4)?;
    }
    Ok(())
}

fn validate_proxy_ip(ip: std::net::IpAddr) -> Result<(), String> {
    match ip {
        std::net::IpAddr::V4(v4) => validate_proxy_ipv4(v4),
        std::net::IpAddr::V6(v6) => validate_proxy_ipv6(v6),
    }
}

fn parse_url_host_ip(host_str: &str) -> Option<std::net::IpAddr> {
    let trimmed = host_str.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        trimmed[1..trimmed.len() - 1].parse::<std::net::IpAddr>().ok()
    } else {
        trimmed.parse::<std::net::IpAddr>().ok()
    }
}

/// Strictly validates provider proxy URLs: allows only `http://` and `https://`, rejects embedded
/// credentials, and blocks cloud metadata / link-local / unspecified IP ranges (`169.254.0.0/16`,
/// `169.254.169.254`, `fe80::/10`, `0.0.0.0`, `::`, IPv4-mapped metadata IPs, metadata domains).
pub fn validate_proxy_url(raw_url: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err("Invalid proxy URL: empty or contains control characters".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("Invalid proxy URL: {}", sanitize_proxy_error(&e.to_string())))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "Blocked proxy URL scheme '{other}': only http:// and https:// are allowed"
            ));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Blocked proxy URL with embedded credentials".into());
    }
    let Some(host_str) = url.host_str() else {
        return Err("Invalid proxy URL: missing host".into());
    };
    if let Some(ip) = parse_url_host_ip(host_str) {
        validate_proxy_ip(ip)?;
    } else {
        let norm = host_str.trim_end_matches('.').to_ascii_lowercase();
        if norm.is_empty() {
            return Err("Invalid proxy URL: empty domain".into());
        }
        if BLOCKED_METADATA_HOSTS
            .iter()
            .any(|blocked| norm == *blocked || norm.ends_with(&format!(".{blocked}")))
        {
            return Err(format!("Blocked cloud metadata hostname '{host_str}'"));
        }
    }
    Ok(url)
}

/// Strips authentication headers whenever a redirect crosses origin boundaries
/// (different scheme, host, or port).
pub fn strip_sensitive_headers_on_cross_origin(
    from: &reqwest::Url,
    to: &reqwest::Url,
    headers: &mut HashMap<String, String>,
) {
    let same_origin = from.scheme() == to.scheme()
        && from.host_str().map(|s| s.to_ascii_lowercase())
            == to.host_str().map(|s| s.to_ascii_lowercase())
        && from.port_or_known_default() == to.port_or_known_default();
    if !same_origin {
        headers.retain(|k, _| {
            let lower = k.trim().to_ascii_lowercase();
            !SENSITIVE_REDIRECT_HEADERS.contains(&lower.as_str())
        });
    }
}

/// Best-effort redaction of `?key=...` / `&key=...` tokens in proxy error messages.
pub fn sanitize_proxy_error(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(pos) = rest.find("key=") {
        let prev_ok = pos == 0
            || matches!(
                rest.as_bytes()[pos - 1],
                b'?' | b'&' | b' ' | b'"' | b'\'' | b'('
            );
        if !prev_ok {
            out.push_str(&rest[..pos + 4]);
            rest = &rest[pos + 4..];
            continue;
        }
        out.push_str(&rest[..pos + 4]);
        out.push_str("[REDACTED]");
        let after = &rest[pos + 4..];
        let end = after
            .find(|c: char| matches!(c, '&' | ' ' | '"' | '\'' | ')' | '\r' | '\n'))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn is_loopback_parsed_url(url: &reqwest::Url) -> bool {
    let Some(host_str) = url.host_str() else {
        return false;
    };
    if host_str.eq_ignore_ascii_case("localhost") {
        return true;
    }
    parse_url_host_ip(host_str).is_some_and(|ip| ip.is_loopback())
}

async fn validate_resolved_dns_if_direct(url: &reqwest::Url) -> Result<(), String> {
    if std::env::var_os("HTTPS_PROXY").is_some()
        || std::env::var_os("HTTP_PROXY").is_some()
        || std::env::var_os("https_proxy").is_some()
        || std::env::var_os("http_proxy").is_some()
    {
        return Ok(());
    }
    if let Some(host_str) = url.host_str() {
        if host_str.eq_ignore_ascii_case("localhost") || parse_url_host_ip(host_str).is_some() {
            return Ok(());
        }
        let port = url.port_or_known_default().unwrap_or(443);
        if let Ok(Ok(addrs)) = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            tokio::net::lookup_host((host_str, port)),
        )
        .await
        {
            for addr in addrs {
                validate_proxy_ip(addr.ip()).map_err(|reason| {
                    format!("DNS resolution for '{host_str}' failed SSRF check: {reason}")
                })?;
            }
        }
    }
    Ok(())
}

fn build_provider_http_client(
    url: &reqwest::Url,
    timeout_secs: u64,
) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::none());
    if is_loopback_parsed_url(url) {
        // Never hijack local Ollama / LM Studio / whisper.cpp requests through system HTTP_PROXY!
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("HTTP client error: {e}"))
}

async fn send_proxy_request_with_safe_redirects(
    initial_url: reqwest::Url,
    mut method: reqwest::Method,
    mut headers: HashMap<String, String>,
    mut body: Option<String>,
    timeout_secs: u64,
) -> Result<reqwest::Response, String> {
    let mut current_url = initial_url;
    for hop in 0..=MAX_PROXY_REDIRECTS {
        validate_resolved_dns_if_direct(&current_url).await?;
        let client = build_provider_http_client(&current_url, timeout_secs)?;
        let mut builder = client.request(method.clone(), current_url.clone());
        for (k, v) in &headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        if let Some(ref payload) = body {
            builder = builder.body(payload.clone());
        }
        let resp = builder
            .send()
            .await
            .map_err(|e| format!("Provider request failed: {}", sanitize_proxy_error(&e.to_string())))?;

        let status = resp.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
                if hop == MAX_PROXY_REDIRECTS {
                    return Err(format!(
                        "Provider request exceeded maximum redirect hops ({MAX_PROXY_REDIRECTS})"
                    ));
                }
                let loc_str = loc
                    .to_str()
                    .map_err(|_| "Redirect Location header is not valid UTF-8".to_string())?;
                let next_raw = current_url
                    .join(loc_str)
                    .map_err(|e| format!("Invalid redirect Location: {e}"))?;
                let next_url = validate_proxy_url(next_raw.as_str())?;
                strip_sensitive_headers_on_cross_origin(&current_url, &next_url, &mut headers);
                if status.as_u16() == 303
                    || ((status.as_u16() == 301 || status.as_u16() == 302)
                        && method == reqwest::Method::POST)
                {
                    method = reqwest::Method::GET;
                    body = None;
                }
                current_url = next_url;
                continue;
            }
        }
        return Ok(resp);
    }
    Err("Provider redirect loop terminated unexpectedly".into())
}

async fn read_response_text_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "Provider response Content-Length ({len} bytes) exceeds safety cap ({max_bytes} bytes)"
            ));
        }
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed reading provider response: {}", sanitize_proxy_error(&e.to_string())))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "Provider response exceeded safety cap ({max_bytes} bytes)"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn execute_proxy_http(
    req: ProxyHttpRequest,
    max_response_bytes: usize,
) -> Result<ProxyHttpResponse, String> {
    let url = validate_proxy_url(&req.url)?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|e| format!("Invalid HTTP method: {e}"))?;
    let resp = send_proxy_request_with_safe_redirects(url, method, req.headers, req.body, 90).await?;
    let status = resp.status().as_u16();
    let body = read_response_text_capped(resp, max_response_bytes).await?;
    Ok(ProxyHttpResponse { status, body })
}

/// CORS-free native HTTP bridge for calling Gemini, OpenAI, Anthropic, and Ollama APIs.
#[tauri::command]
async fn proxy_provider_http(req: ProxyHttpRequest) -> Result<ProxyHttpResponse, String> {
    execute_proxy_http(req, MAX_PROXY_RESPONSE_BYTES).await
}

/// True HTTP SSE / NDJSON streaming bridge: forwards response chunks live via
/// `overfly://llm-stream-chunk` as soon as bytes arrive from OpenAI/OpenRouter/Groq/DeepSeek/Ollama
/// for instant time-to-first-token (TTFT), while returning the full status + body on completion.
#[tauri::command]
async fn proxy_provider_stream(
    app: tauri::AppHandle,
    stream_id: String,
    req: ProxyHttpRequest,
) -> Result<ProxyHttpResponse, String> {
    let url = validate_proxy_url(&req.url)?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|e| format!("Invalid HTTP method: {e}"))?;
    let mut resp =
        send_proxy_request_with_safe_redirects(url, method, req.headers, req.body, 120).await?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = read_response_text_capped(resp, MAX_PROXY_RESPONSE_BYTES).await?;
        return Ok(ProxyHttpResponse { status, body });
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_PROXY_STREAM_BYTES as u64 {
            return Err(format!(
                "Provider stream Content-Length ({len} bytes) exceeds safety cap ({MAX_PROXY_STREAM_BYTES} bytes)"
            ));
        }
    }

    let mut total_bytes: usize = 0;
    let mut full_body = String::new();
    let mut pending_bytes: Vec<u8> = Vec::new();
    while let Some(bytes) = resp
        .chunk()
        .await
        .map_err(|e| format!("Provider stream read failed: {}", sanitize_proxy_error(&e.to_string())))?
    {
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_PROXY_STREAM_BYTES {
            return Err(format!(
                "Provider stream exceeded safety cap ({MAX_PROXY_STREAM_BYTES} bytes)"
            ));
        }
        pending_bytes.extend_from_slice(&bytes);
        match std::str::from_utf8(&pending_bytes) {
            Ok(valid) => {
                if !valid.is_empty() {
                    full_body.push_str(valid);
                    let _ = app.emit(
                        "overfly://llm-stream-chunk",
                        serde_json::json!({ "stream_id": &stream_id, "chunk": valid }),
                    );
                }
                pending_bytes.clear();
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    let valid = std::str::from_utf8(&pending_bytes[..valid_len]).unwrap_or("");
                    if !valid.is_empty() {
                        full_body.push_str(valid);
                        let _ = app.emit(
                            "overfly://llm-stream-chunk",
                            serde_json::json!({ "stream_id": &stream_id, "chunk": valid }),
                        );
                    }
                    pending_bytes.drain(..valid_len);
                }
            }
        }
    }
    if !pending_bytes.is_empty() {
        let tail = String::from_utf8_lossy(&pending_bytes);
        full_body.push_str(&tail);
        let _ = app.emit(
            "overfly://llm-stream-chunk",
            serde_json::json!({ "stream_id": &stream_id, "chunk": tail.as_ref() }),
        );
    }
    Ok(ProxyHttpResponse {
        status,
        body: full_body,
    })
}

/// CORS-free native multipart/form-data upload bridge for Whisper STT endpoints
/// (Groq Whisper, OpenAI Audio Transcriptions, local whisper.cpp / faster-whisper).
#[tauri::command]
async fn proxy_provider_multipart(req: ProxyMultipartRequest) -> Result<ProxyHttpResponse, String> {
    let mut current_url = validate_proxy_url(&req.url)?;
    let b64 = req.file_base64.trim();
    if b64.len() > (MAX_PROXY_MULTIPART_BYTES / 3 + 2) * 4 {
        return Err(format!(
            "Audio upload exceeds maximum allowed size ({MAX_PROXY_MULTIPART_BYTES} bytes)"
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("Invalid base64 audio payload: {e}"))?;
    if bytes.len() > MAX_PROXY_MULTIPART_BYTES {
        return Err(format!(
            "Audio upload ({} bytes) exceeds maximum allowed size ({MAX_PROXY_MULTIPART_BYTES} bytes)",
            bytes.len()
        ));
    }

    let mut headers = req.headers;
    for hop in 0..=MAX_PROXY_REDIRECTS {
        validate_resolved_dns_if_direct(&current_url).await?;
        let mut form = reqwest::multipart::Form::new();
        for (k, v) in &req.fields {
            form = form.text(k.clone(), v.clone());
        }
        let part = reqwest::multipart::Part::bytes(bytes.clone())
            .file_name(req.file_name.clone())
            .mime_str(&req.file_mime)
            .map_err(|e| format!("Invalid audio MIME type: {e}"))?;
        form = form.part(req.file_field.clone(), part);

        let client = build_provider_http_client(&current_url, 60)?;
        let mut builder = client.post(current_url.clone()).multipart(form);
        for (k, v) in &headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        let resp = builder
            .send()
            .await
            .map_err(|e| format!("Transcription request failed: {}", sanitize_proxy_error(&e.to_string())))?;

        let status = resp.status();
        if matches!(status.as_u16(), 307 | 308) {
            if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
                if hop == MAX_PROXY_REDIRECTS {
                    return Err(format!(
                        "Transcription request exceeded maximum redirect hops ({MAX_PROXY_REDIRECTS})"
                    ));
                }
                let loc_str = loc
                    .to_str()
                    .map_err(|_| "Redirect Location header is not valid UTF-8".to_string())?;
                let next_raw = current_url
                    .join(loc_str)
                    .map_err(|e| format!("Invalid redirect Location: {e}"))?;
                let next_url = validate_proxy_url(next_raw.as_str())?;
                strip_sensitive_headers_on_cross_origin(&current_url, &next_url, &mut headers);
                current_url = next_url;
                continue;
            }
        }
        let body = read_response_text_capped(resp, MAX_PROXY_RESPONSE_BYTES).await?;
        return Ok(ProxyHttpResponse {
            status: status.as_u16(),
            body,
        });
    }
    Err("Transcription redirect loop terminated unexpectedly".into())
}

fn setup_system_tray(
    app: &tauri::App,
) -> Result<tauri::menu::MenuItem<tauri::Wry>, Box<dyn std::error::Error>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::{MouseButton as TrayMouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let item_toggle = MenuItem::with_id(app, "tray_toggle", "Show / Hide Pill", true, None::<&str>)?;
    let item_settings = MenuItem::with_id(app, "tray_settings", "Open Settings", true, None::<&str>)?;
    let item_safety = MenuItem::with_id(app, "tray_safety", "Pause Safety", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let item_quit = MenuItem::with_id(app, "tray_quit", "Quit Overfly", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[&item_toggle, &item_settings, &item_safety, &separator, &item_quit],
    )?;

    let safety_menu_item = item_safety.clone();
    let mut builder = TrayIconBuilder::with_id("overfly-tray")
        .menu(&menu)
        .tooltip("Overfly — Desktop AI Assistant")
        .show_menu_on_left_click(false)
        .on_menu_event(move |app_handle, event| match event.id().as_ref() {
            "tray_toggle" => {
                if let Some(w) = app_handle.get_webview_window("main") {
                    if w.is_visible().unwrap_or(true) {
                        let _ = w.hide();
                    } else {
                        let _ = w.unminimize();
                        let _ = w.show();
                        let _ = w.set_focus();
                        let _ = app_handle.emit("overfly://tray-toggle-pill", true);
                    }
                }
            }
            "tray_settings" => {
                if let Some(w) = app_handle.get_webview_window("main") {
                    let _ = w.unminimize();
                    let _ = w.show();
                    let _ = w.set_focus();
                }
                let _ = app_handle.emit("overfly://tray-open-settings", true);
            }
            "tray_safety" => {
                let ctrl = SafetyController::global();
                if ctrl.is_stopped_or_paused() {
                    let _ = ControlOwner::global().resume();
                } else {
                    ctrl.pause_from_tray();
                    let _ = ControlOwner::global()
                        .interrupt(SessionState::Paused, "Paused from system tray");
                    let _ = app_handle.emit("overfly://human-takeover", "Paused from system tray");
                }
            }
            "tray_quit" => {
                win::audio::stop_all();
                win::audio::shutdown_local_whisper();
                let _ = win::overlay::clear_overlay();
                app_handle.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: TrayMouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app_handle = tray.app_handle();
                if let Some(w) = app_handle.get_webview_window("main") {
                    let _ = w.unminimize();
                    let _ = w.show();
                    let _ = w.set_focus();
                    let _ = app_handle.emit("overfly://tray-toggle-pill", true);
                }
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let _tray = builder.build(app)?;
    Ok(safety_menu_item)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    win::dpi::enable_per_monitor_v2_dpi();
    win::overlay::ensure_overlay_thread();
    win::review_bar::ensure_review_bar_thread();
    win::popup_menu::ensure_popup_menu_thread();
    win::windows::start_foreground_tracker();

    let app = tauri::Builder::default()
        .setup(|app| {
            let tray_safety_item = setup_system_tray(app).ok();
            let state_handle = app.handle().clone();
            ControlOwner::global().set_listener(Arc::new(move |snap| {
                let _ = state_handle.emit("overfly://session-state", &snap);
                if let Some(ref item) = tray_safety_item {
                    let paused_or_stopped = snap.emergency_stopped
                        || snap.human_paused
                        || matches!(snap.state, SessionState::Paused | SessionState::Stopped);
                    let label = if paused_or_stopped {
                        "Resume Safety (Paused)"
                    } else {
                        "Pause Safety"
                    };
                    let _ = item.set_text(label);
                }
            }));

            let voice_handle = app.handle().clone();
            win::audio::set_event_callback(Arc::new(move |ev| match ev {
                win::audio::VoiceEvent::Level(level) => {
                    let _ = voice_handle.emit("overfly://voice-level", level);
                }
                win::audio::VoiceEvent::SpeechStarted => {
                    let _ = voice_handle.emit("overfly://voice-speech-started", true);
                }
                win::audio::VoiceEvent::InterimText { text } => {
                    let _ = voice_handle.emit("overfly://voice-interim", text);
                }
                win::audio::VoiceEvent::InterimWav { wav_base64 } => {
                    let _ = voice_handle.emit("overfly://voice-interim-wav", wav_base64);
                }
                win::audio::VoiceEvent::UtteranceReady {
                    wav_base64,
                    duration_ms,
                } => {
                    let _ = voice_handle.emit(
                        "overfly://voice-utterance-ready",
                        serde_json::json!({
                            "wav_base64": wav_base64,
                            "duration_ms": duration_ms,
                        }),
                    );
                }
                win::audio::VoiceEvent::UtteranceCancelled { reason } => {
                    let _ = voice_handle.emit("overfly://voice-utterance-cancelled", reason);
                }
                win::audio::VoiceEvent::LiveMicPcm16k { pcm_base64 } => {
                    let _ = voice_handle.emit("overfly://voice-live-pcm", pcm_base64);
                }
                win::audio::VoiceEvent::DeviceSwitched { role } => {
                    let _ = voice_handle.emit("overfly://voice-device-switched", role);
                }
                win::audio::VoiceEvent::Error { message } => {
                    let _ = voice_handle.emit("overfly://voice-error", message);
                }
            }));

            let handle = app.handle().clone();
            let safety = SafetyController::global();
            safety.set_callback(Arc::new(move |ev| {
                match ev {
                    SafetyEvent::EmergencyStop => {
                        let _ = ControlOwner::global()
                            .interrupt(SessionState::Stopped, "Physical Escape pressed");
                        let _ = handle.emit("overfly://emergency-stop", "Physical Escape pressed");
                    }
                    SafetyEvent::HumanTakeover => {
                        let _ = ControlOwner::global()
                            .interrupt(SessionState::Paused, "Physical mouse or keyboard takeover");
                        let _ = handle.emit("overfly://human-takeover", "Physical mouse or keyboard takeover");
                    }
                    SafetyEvent::ReviewCancel => {
                        win::review_bar::cancel_active_review(false);
                    }
                    SafetyEvent::HotkeySummon => {
                        if let Some(w) = handle.get_webview_window("main") {
                            let _ = w.unminimize();
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                        let _ = handle.emit("overfly://hotkey-summon", "Alt+Space");
                    }
                    SafetyEvent::HotkeyVoice => {
                        if let Some(w) = handle.get_webview_window("main") {
                            let _ = w.unminimize();
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                        let _ = handle.emit("overfly://hotkey-voice", "Alt+Shift+Space");
                    }
                }
            }));
            safety.start_hooks();
            ext_bridge::spawn_extension_bridge();
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_title("Overfly");
                let _ = w.set_decorations(false);
                let _ = w.set_always_on_top(true);
                position_at_dock(&w, 70.0, 70.0, "bottom_center");
                exclude_webview_from_capture(&w);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_windows,
            list_monitors,
            get_foreground_window,
            activate_window,
            window_control,
            restore_target_focus,
            launch_app,
            open_folder,
            list_installed_apps,
            open_url,
            capture_window,
            capture_desktop,
            capture_zoom_crop,
            observe_target,
            get_ui_tree,
            locate_element,
            inspect_point_element,
            capture_action_baseline,
            settle_and_verify,
            click_point,
            click_element,
            set_element_value,
            move_mouse,
            scroll_at,
            drag_points,
            type_text,
            press_key,
            paste_text,
            paste_rich,
            set_overlay,
            set_overlay_shapes,
            clear_overlay,
            begin_session_turn,
            end_session_turn,
            interrupt_session,
            get_session_snapshot,
            request_native_review,
            show_bar_menu,
            set_hud_layout,
            set_turn_active,
            reset_safety_stop,
            get_safety_state,
            set_allow_terminals,
            voice_probe_devices,
            voice_start_utterance,
            voice_start_continuous,
            voice_set_tts_speaking,
            voice_allows_activity,
            voice_stop_utterance,
            voice_cancel,
            voice_live_start,
            voice_live_play_pcm24k,
            voice_live_interrupt_playback,
            voice_live_stop,
            voice_transcribe_local_wav,
            voice_warmup_local_stt,
            get_platform_info,
            secrets_load,
            secrets_save,
            load_overfly_config,
            cdp_probe,
            cdp_list_tabs,
            cdp_switch_tab,
            cdp_new_tab,
            cdp_inspect_page,
            cdp_click,
            cdp_type,
            cdp_navigate,
            cdp_read_text,
            cdp_launch_browser,
            terminal_probe_clis,
            terminal_run_command,
            terminal_launch_coding_cli,
            proxy_provider_http,
            proxy_provider_stream,
            proxy_provider_multipart,
        ])
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
                win::audio::stop_all();
                win::audio::shutdown_local_whisper();
            }
            tauri::WindowEvent::Moved(pos) => {
                if window.label() == "main"
                    && IN_HUD_MODE.load(Ordering::Relaxed)
                    && !IN_DIALOG_MODE.load(Ordering::Relaxed)
                {
                    let lx = LAST_SET_X.load(Ordering::Relaxed);
                    let ly = LAST_SET_Y.load(Ordering::Relaxed);
                    if (pos.x - lx).abs() > 3 || (pos.y - ly).abs() > 3 {
                        USER_MOVED.store(true, Ordering::Relaxed);
                        ANCHOR_X.store(pos.x, Ordering::Relaxed);
                        ANCHOR_Y.store(pos.y, Ordering::Relaxed);
                        LAST_SET_X.store(pos.x, Ordering::Relaxed);
                        LAST_SET_Y.store(pos.y, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("error while building Overfly");

    app.run(|_app_handle, event| {
        if matches!(
            event,
            tauri::RunEvent::Exit | tauri::RunEvent::ExitRequested { .. }
        ) {
            win::audio::stop_all();
            win::audio::shutdown_local_whisper();
            let _ = win::overlay::clear_overlay();
        }
    });
}

#[cfg(test)]
mod proxy_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn validate_proxy_url_allows_cloud_and_loopback_and_blocks_ssrf_targets() {
        assert!(validate_proxy_url("https://api.openai.com/v1/models").is_ok());
        assert!(
            validate_proxy_url("https://generativelanguage.googleapis.com/v1beta/models").is_ok()
        );
        assert!(validate_proxy_url("http://127.0.0.1:11434/api/tags").is_ok());
        assert!(validate_proxy_url("http://localhost:1234/v1/models").is_ok());
        assert!(validate_proxy_url("http://[::1]:11434/api/tags").is_ok());

        for blocked in [
            "file:///C:/Windows/win.ini",
            "ftp://example.com/data",
            "javascript:alert(1)",
            "http://169.254.169.254/latest/meta-data/",
            "http://169.254.10.20/secret",
            "http://2852039166/latest/meta-data/", // decimal 169.254.169.254
            "http://[fe80::1]/",
            "http://[fe80::1234:abcd]/metadata",
            "http://0.0.0.0:8080/",
            "http://[::]:8080/",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "https://user:pass@api.openai.com/v1/models",
        ] {
            assert!(
                validate_proxy_url(blocked).is_err(),
                "Expected SSRF/invalid URL to be blocked: {blocked}"
            );
        }
    }

    #[test]
    fn cross_origin_redirect_strips_auth_headers_only_across_origins() {
        let origin_a = validate_proxy_url("https://api.example.com/v1/chat").unwrap();
        let same_origin = validate_proxy_url("https://api.example.com/v2/chat").unwrap();
        let diff_origin = validate_proxy_url("https://evil.example.net/steal").unwrap();
        let downgrade = validate_proxy_url("http://api.example.com/v1/chat").unwrap();

        let mut same_headers = HashMap::from([
            ("Authorization".into(), "Bearer secret".into()),
            ("x-api-key".into(), "ant-secret".into()),
            ("x-goog-api-key".into(), "AIzaSecret".into()),
            ("Content-Type".into(), "application/json".into()),
        ]);
        strip_sensitive_headers_on_cross_origin(&origin_a, &same_origin, &mut same_headers);
        assert!(same_headers.contains_key("Authorization"));
        assert!(same_headers.contains_key("x-api-key"));
        assert!(same_headers.contains_key("x-goog-api-key"));

        let mut cross_headers = same_headers.clone();
        strip_sensitive_headers_on_cross_origin(&origin_a, &diff_origin, &mut cross_headers);
        assert!(!cross_headers.contains_key("Authorization"));
        assert!(!cross_headers.contains_key("x-api-key"));
        assert!(!cross_headers.contains_key("x-goog-api-key"));
        assert_eq!(
            cross_headers.get("Content-Type").map(String::as_str),
            Some("application/json")
        );

        let mut downgrade_headers = same_headers;
        strip_sensitive_headers_on_cross_origin(&origin_a, &downgrade, &mut downgrade_headers);
        assert!(!downgrade_headers.contains_key("Authorization"));
        assert!(!downgrade_headers.contains_key("x-api-key"));
        assert!(!downgrade_headers.contains_key("x-goog-api-key"));
    }

    #[test]
    fn sanitize_proxy_error_redacts_query_keys() {
        let msg = "error sending request for url (https://example.com/v1?key=AIzaSySecret123&alt=json)";
        let clean = sanitize_proxy_error(msg);
        assert!(!clean.contains("AIzaSySecret123"), "secret leaked: {clean}");
        assert!(clean.contains("key=[REDACTED]"), "missing marker: {clean}");
    }

    #[tokio::test]
    async fn proxy_blocks_redirect_to_imds_strips_cross_origin_auth_and_caps_response_size() {
        // 1. Server redirecting to AWS/GCP IMDS must be rejected before connecting
        let imds_redir = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let imds_addr = imds_redir.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = imds_redir.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\n\r\n",
                    )
                    .await;
            }
        });
        let err = execute_proxy_http(
            ProxyHttpRequest {
                url: format!("http://{imds_addr}/start"),
                method: "GET".into(),
                headers: HashMap::new(),
                body: None,
            },
            1024,
        )
        .await
        .expect_err("Redirect to 169.254.169.254 must fail");
        assert!(err.contains("169.254.169.254") || err.contains("link-local"));

        // 2. Cross-origin (different port) redirect must strip auth headers
        let target_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_srv.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = target_srv.accept().await {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = tx.send(raw);
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
            }
        });
        let redir_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_srv.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = redir_srv.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/final\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let resp = execute_proxy_http(
            ProxyHttpRequest {
                url: format!("http://{redir_addr}/hop"),
                method: "GET".into(),
                headers: HashMap::from([
                    ("Authorization".into(), "Bearer super-secret-token".into()),
                    ("x-api-key".into(), "sk-ant-secret".into()),
                    ("x-goog-api-key".into(), "AIzaSecretKey".into()),
                ]),
                body: None,
            },
            1024,
        )
        .await
        .expect("Safe loopback redirect should succeed");
        assert_eq!(resp.status, 200);
        let received = rx.await.unwrap().to_ascii_lowercase();
        assert!(!received.contains("super-secret-token"));
        assert!(!received.contains("sk-ant-secret"));
        assert!(!received.contains("aizasecretkey"));

        // 3. Oversized response must be rejected cleanly
        let big_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let big_addr = big_srv.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = big_srv.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let payload = "A".repeat(4096);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let err = execute_proxy_http(
            ProxyHttpRequest {
                url: format!("http://{big_addr}/big"),
                method: "GET".into(),
                headers: HashMap::new(),
                body: None,
            },
            512,
        )
        .await
        .expect_err("Response above cap must fail");
        assert!(err.contains("safety cap"));
    }

    #[test]
    fn gemini_rest_uses_header_auth_and_secrets_never_touch_local_storage() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .to_path_buf();

        let gemini_ts = std::fs::read_to_string(root.join("src/providers/gemini.ts"))
            .expect("read src/providers/gemini.ts");
        assert!(
            gemini_ts.contains("\"x-goog-api-key\""),
            "gemini.ts must send Gemini REST key via x-goog-api-key header"
        );
        assert!(
            !gemini_ts.contains(":generateContent?key="),
            "gemini.ts must NOT place API key in :generateContent?key= query string"
        );

        let openai_compat_ts = std::fs::read_to_string(root.join("src/providers/openaiCompat.ts"))
            .expect("read src/providers/openaiCompat.ts");
        assert!(
            openai_compat_ts.contains("\"x-goog-api-key\": key"),
            "openaiCompat.ts must send Gemini models key via x-goog-api-key header"
        );
        assert!(
            !openai_compat_ts.contains("/v1beta/models?key="),
            "openaiCompat.ts must NOT place API key in /v1beta/models?key= query string"
        );

        let app_tsx = std::fs::read_to_string(root.join("src/App.tsx")).expect("read src/App.tsx");
        assert!(
            !app_tsx.contains("localStorage.setItem(CONFIG_STORAGE_KEY, JSON.stringify(next))"),
            "App.tsx must never store unstripped ProviderConfig secrets in localStorage"
        );

        let ext_readme = std::fs::read_to_string(root.join("browser-extension/README.md"))
            .expect("read browser-extension/README.md");
        assert!(
            !ext_readme.contains("E:\\overfly"),
            "browser-extension/README.md must not contain hardcoded developer paths"
        );
    }
}
