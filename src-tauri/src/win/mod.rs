pub mod apps;
pub mod audio;
pub mod capture;
pub mod clipboard;
pub mod dpi;
pub mod ducking;
pub mod dxgi;
pub mod input;
pub mod overlay;
pub mod popup_menu;
pub mod review_bar;
pub mod safety;
pub mod som;
pub mod uia;
pub mod vad;
pub mod verify;
pub mod windows;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum OverflyError {
    #[error("Emergency stop active (physical Escape pressed)")]
    EmergencyStopped,
    #[error("Automation paused because user moved physical mouse")]
    HumanTakeover,
    #[error("Windows desktop is locked or on secure desktop: {0}")]
    DesktopLocked(String),
    #[error("Blocked by native safety policy: {0}")]
    HardDenied(String),
    #[error("Window {0} is no longer valid or visible")]
    InvalidWindow(isize),
    #[error("Win32 error: {0}")]
    Win32(String),
    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

impl From<OverflyError> for String {
    fn from(value: OverflyError) -> Self {
        value.to_string()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub exe_name: String,
    pub title: String,
    pub rect: WindowRect,
    pub dpi: u32,
    pub is_minimized: bool,
    pub is_foreground: bool,
    pub blocked_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedFrame {
    pub id: String,
    pub hwnd: Option<isize>,
    pub data_url: String,
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    pub capture_method: String,
    pub frame_hash: String,
    pub changed: bool,
    pub capture_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiElement {
    pub index: usize,
    pub control_type: String,
    pub name: String,
    pub value: Option<String>,
    pub automation_id: Option<String>,
    pub rect: WindowRect,
    pub rel_x: i32,
    pub rel_y: i32,
    pub is_enabled: bool,
    pub is_focused: bool,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiTreeSnapshot {
    pub hwnd: isize,
    pub elements: Vec<UiElement>,
    pub formatted_tree: String,
    pub diff_summary: Option<String>,
    pub focused_element: Option<String>,
    pub capture_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayBox {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub label: Option<String>,
    /// Hex RGB like "#38BDF8" (cyan) or "#F59E0B" (amber)
    pub color: Option<String>,
}

/// Rich anti-aliased desktop overlay shapes (rendered via tiny-skia + Segoe UI).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum OverlayShape {
    Box {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        label: Option<String>,
        color: Option<String>,
    },
    Circle {
        x: i32,
        y: i32,
        radius: f32,
        label: Option<String>,
        color: Option<String>,
    },
    Arrow {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        label: Option<String>,
        color: Option<String>,
    },
    Label {
        x: i32,
        y: i32,
        text: String,
        color: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyState {
    pub emergency_stopped: bool,
    pub human_paused: bool,
    pub turn_active: bool,
    pub desktop_locked: bool,
    pub hooks_installed: bool,
    pub self_pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointElementInfo {
    pub control_type: String,
    pub name: String,
    pub automation_id: Option<String>,
    pub rect: WindowRect,
    pub hwnd: isize,
    pub exe_name: String,
    pub window_title: String,
    pub blocked_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservedTarget {
    pub frame: CapturedFrame,
    pub som_data_url: Option<String>,
    pub som_count: usize,
    pub active_window: Option<WindowInfo>,
    pub ui_tree: Option<UiTreeSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionBaseline {
    pub hwnd: isize,
    pub title: String,
    pub roi_x: i32,
    pub roi_y: i32,
    pub roi_hash: u64,
    pub focused_element: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionVerification {
    pub verdict: String, // "confirmed" | "no_visible_change"
    pub signals: Vec<String>,
    pub settle_ms: u64,
    pub active_window_title: Option<String>,
}
