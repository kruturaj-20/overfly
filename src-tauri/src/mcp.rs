//! Native Overfly Model Context Protocol (MCP) stdio JSON-RPC 2.0 server.
//! Stdout is strictly reserved for newline-delimited JSON-RPC responses.

use crate::core::owner::{ControlOwner, SessionState};
use crate::win::review_bar::NativeReviewRequest;
use crate::win::safety::SafetyController;
use crate::win::{CapturedFrame, MouseButton, OverlayShape};
use crate::{cdp, terminal, win};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const DESTRUCTIVE_SHELL_WORDS: &[&str] = &[
    "rm",
    "rmdir",
    "del",
    "erase",
    "shred",
    "unlink",
    "mkfs",
    "dd",
    "wipefs",
    "truncate",
    "remove-item",
    "diskpart",
    "format",
    "icacls",
    "reg",
];

const DESTRUCTIVE_ACTION_WORDS: &[&str] = &[
    "delete",
    "remove",
    "trash",
    "erase",
    "destroy",
    "purchase",
    "buy",
    "pay",
    "checkout",
    "transfer",
    "wire",
    "uninstall",
    "format",
];

#[derive(Default)]
pub struct McpSession {
    observation_seq: AtomicU64,
    last_frame: Mutex<Option<(u64, CapturedFrame)>>,
    last_ui_hwnd: AtomicIsize,
    interactive_review: bool,
}

impl McpSession {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn new_interactive() -> Arc<Self> {
        Arc::new(Self {
            observation_seq: AtomicU64::new(0),
            last_frame: Mutex::new(None),
            last_ui_hwnd: AtomicIsize::new(0),
            interactive_review: true,
        })
    }

    fn record_ui_hwnd(&self, hwnd: isize) {
        self.last_ui_hwnd.store(hwnd, Ordering::SeqCst);
    }

    fn latest_ui_hwnd(&self) -> Option<isize> {
        let h = self.last_ui_hwnd.load(Ordering::SeqCst);
        if h != 0 { Some(h) } else { None }
    }

    fn record_frame(&self, frame: CapturedFrame) -> u64 {
        let id = self.observation_seq.fetch_add(1, Ordering::SeqCst) + 1;
        *self.last_frame.lock() = Some((id, frame));
        id
    }

    fn latest_frame(&self) -> Option<(u64, CapturedFrame)> {
        self.last_frame.lock().clone()
    }
}

pub fn check_mcp_destructive_gate(action: &str, args: &Value) -> Option<String> {
    match action {
        "window_control" => {
            let win_act = args
                .get("window_action")
                .or_else(|| args.get("action"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if win_act == "close" {
                return Some(
                    "Closing a window via WM_CLOSE is blocked via MCP without local human confirmation"
                        .to_string(),
                );
            }
        }
        "key" => {
            let chord = args.get("key").and_then(Value::as_str).unwrap_or("");
            let lower = chord.to_ascii_lowercase();
            let parts: Vec<&str> = lower.split('+').map(str::trim).collect();
            if parts.iter().any(|p| matches!(*p, "delete" | "del")) {
                return Some(format!(
                    "Destructive key '{chord}' is blocked via MCP (requires direct local human action)"
                ));
            }
            if parts.len() > 1 && parts.iter().any(|p| matches!(*p, "enter" | "return")) {
                return Some(format!(
                    "Submission chord '{chord}' is blocked via MCP (requires direct local human action)"
                ));
            }
        }
        "type_text" | "paste_rich" | "set_element_value" | "browser_type" => {
            let text = args
                .get("text")
                .or_else(|| args.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let lower = text.to_ascii_lowercase();
            if lower
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|w| DESTRUCTIVE_SHELL_WORDS.contains(&w))
            {
                return Some(
                    "Potentially destructive shell/system text is blocked via MCP".to_string(),
                );
            }
        }
        _ => {}
    }

    if let Some(reason_hint) = args.get("target_label").and_then(Value::as_str) {
        let lower = reason_hint.to_ascii_lowercase();
        if lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| DESTRUCTIVE_ACTION_WORDS.contains(&w))
        {
            return Some(format!(
                "Destructive target '{reason_hint}' is blocked via MCP without local human confirmation"
            ));
        }
    }
    None
}

fn resolve_axis(val: f64, frame: Option<&CapturedFrame>, axis: char) -> i32 {
    let (origin, logical, captured) = match (frame, axis) {
        (Some(f), 'x') => (f.origin_x, f.logical_width, f.width as i32),
        (Some(f), _) => (f.origin_y, f.logical_height, f.height as i32),
        (None, 'x') => {
            let r = win::dpi::primary_screen_rect();
            (r.x, r.width, r.width)
        }
        (None, _) => {
            let r = win::dpi::primary_screen_rect();
            (r.y, r.height, r.height)
        }
    };
    if (0.0..=1.0).contains(&val) {
        (origin as f64 + val * logical as f64).round() as i32
    } else {
        let ratio = if captured > 0 {
            logical as f64 / captured as f64
        } else {
            1.0
        };
        (origin as f64 + val * ratio).round() as i32
    }
}

fn resolve_span(val: f64, frame: Option<&CapturedFrame>, axis: char) -> i32 {
    let (logical, captured) = match (frame, axis) {
        (Some(f), 'x') => (f.logical_width, f.width as i32),
        (Some(f), _) => (f.logical_height, f.height as i32),
        (None, 'x') => {
            let r = win::dpi::primary_screen_rect();
            (r.width, r.width)
        }
        (None, _) => {
            let r = win::dpi::primary_screen_rect();
            (r.height, r.height)
        }
    };
    if (0.0..=1.0).contains(&val) {
        (val * logical as f64).round().max(12.0) as i32
    } else {
        let ratio = if captured > 0 {
            logical as f64 / captured as f64
        } else {
            1.0
        };
        (val * ratio).round().max(12.0) as i32
    }
}

fn as_i64_loose(v: Option<&Value>) -> Option<i64> {
    let val = v?;
    val.as_i64()
        .or_else(|| val.as_f64().map(|f| f.round() as i64))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn as_u64_loose(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    val.as_u64()
        .or_else(|| val.as_f64().filter(|f| *f >= 0.0).map(|f| f.round() as u64))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn resolve_element_index(args: &Value) -> Option<usize> {
    as_u64_loose(
        args.get("element_index")
            .or_else(|| args.get("index"))
            .or_else(|| args.get("element_id"))
            .or_else(|| args.get("id"))
            .or_else(|| args.get("element")),
    )
    .map(|v| v as usize)
}

fn rpc_error(code: i32, message: impl Into<String>) -> Value {
    json!({ "code": code, "message": message.into() })
}

pub fn tool_definitions() -> Value {
    let norm_x = json!({
        "type": "number",
        "description": "Normalized x fraction in [0.0, 1.0] across the latest observed frame (0=left, 1=right)."
    });
    let norm_y = json!({
        "type": "number",
        "description": "Normalized y fraction in [0.0, 1.0] across the latest observed frame (0=top, 1=bottom)."
    });

    let mut tools = json!([
        {
            "name": "desktop_list_windows",
            "description": "List visible Windows desktop applications with hwnd, exe_name, title, bounds, dpi, and blocked_reason.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "desktop_list_installed_apps",
            "description": "Discover open desktop windows, Start Menu + UWP/MSIX (shell:AppsFolder) + safe ms-settings: + built-in installed Windows applications, and installed developer coding CLIs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional case-insensitive filter string for matching app or window names." },
                    "refresh": { "type": "boolean", "description": "Force a fresh scan of installed desktop and Store/UWP apps (default false)." }
                }
            }
        },
        {
            "name": "desktop_observe",
            "description": "Capture a HUD-excluded JPEG screenshot of the primary/virtual desktop (or a specific window hwnd) with single-pass Set-of-Marks (SoM) numbered control badges, returning observation_id + geometry + structuredContent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Optional window hwnd from desktop_list_windows; omit for desktop." },
                    "annotate_som": { "type": "boolean", "description": "Stamp Set-of-Marks numbered UIA element tags onto the returned image (default true)." },
                    "max_width": { "type": "integer", "minimum": 320, "maximum": 3840, "description": "Optional max image width (default 1280)." },
                    "jpeg_quality": { "type": "integer", "minimum": 35, "maximum": 95, "description": "Optional JPEG quality (default 76)." }
                }
            }
        },
        {
            "name": "desktop_zoom_inspect",
            "description": "2-pass Crop-Zoom visual grounding: capture a high-resolution magnified crop with a 4x4 cyan coordinate grid and amber center reticle around (x, y). Updates the active observation_id so follow-up desktop_act clicks map directly inside the crop.",
            "inputSchema": {
                "type": "object",
                "required": ["x", "y"],
                "properties": {
                    "x": norm_x,
                    "y": norm_y,
                    "radius_px": { "type": "integer", "minimum": 80, "maximum": 600, "description": "Half-width of physical crop square in pixels (default 220)." },
                    "out_size": { "type": "integer", "minimum": 384, "maximum": 1024, "description": "Output magnified dimension in pixels (default 768)." },
                    "jpeg_quality": { "type": "integer", "minimum": 55, "maximum": 95, "description": "Optional JPEG quality (default 86)." }
                }
            }
        },
        {
            "name": "desktop_ui_tree",
            "description": "Walk the live Windows UI Automation (IUIAutomation) tree for a window hwnd (or foreground window) to inspect indexed clickable controls.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Optional window hwnd; defaults to active foreground window." },
                    "max_elements": { "type": "integer", "minimum": 10, "maximum": 400 },
                    "disable_diff": { "type": "boolean" }
                }
            }
        },
        {
            "name": "desktop_act",
            "description": "Execute one safety-gated Windows desktop action (click, click_element, set_element_value, move, drag, scroll, type_text, paste_rich, key, open_url, launch_app, open_folder, wait). Hard-denied processes, Win chords, locked screens, and destructive inputs are blocked natively.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["click", "click_element", "set_element_value", "move", "drag", "scroll", "type_text", "paste_rich", "key", "open_url", "launch_app", "open_folder", "wait"]
                    },
                    "expected_observation_id": { "type": "integer", "description": "Optional observation_id fence to reject stale coordinates." },
                    "hwnd": { "type": "integer" },
                    "element_index": { "type": "integer" },
                    "x": norm_x,
                    "y": norm_y,
                    "from_x": norm_x,
                    "from_y": norm_y,
                    "to_x": norm_x,
                    "to_y": norm_y,
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "click_count": { "type": "integer", "minimum": 1, "maximum": 3 },
                    "delta_x": { "type": "integer" },
                    "delta_y": { "type": "integer" },
                    "text": { "type": "string" },
                    "format": { "type": "string", "enum": ["text", "md", "html"], "description": "Format for paste_rich (default 'text'; preserves & restores user clipboard)." },
                    "value": { "type": "string" },
                    "key": { "type": "string" },
                    "url": { "type": "string" },
                    "executable": { "type": "string" },
                    "folder": { "type": "string", "enum": ["desktop", "downloads", "documents", "pictures", "home"] },
                    "ms": { "type": "integer", "minimum": 0, "maximum": 10000 },
                    "target_label": { "type": "string", "description": "Optional human label of the control being acted on (for safety gating)." }
                }
            }
        },
        {
            "name": "window_control",
            "description": "Safely control a native Windows application window via Win32 ShowWindow/SetWindowPos/WM_CLOSE (minimize, maximize, restore, snap_left, snap_right, close). Closing a window is gated by Native Review Bar confirmation.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "hwnd": { "type": "integer", "description": "Target window hwnd from desktop_list_windows; omit for active foreground window." },
                    "action": {
                        "type": "string",
                        "enum": ["minimize", "maximize", "restore", "snap_left", "snap_right", "close"]
                    }
                }
            }
        },
        {
            "name": "desktop_batch_act",
            "description": "Execute up to 8 deterministic desktop actions sequentially in ONE round-trip (e.g. click -> paste_rich -> key('Return') -> wait), stopping immediately on error, destructive rejection, or Escape/session_stop.",
            "inputSchema": {
                "type": "object",
                "required": ["steps"],
                "properties": {
                    "expected_observation_id": { "type": "integer", "description": "Optional observation_id fence to reject stale coordinates." },
                    "observe_after": { "type": "boolean", "description": "Capture a fresh desktop screenshot after the batch completes (default false)." },
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 8,
                        "items": {
                            "type": "object",
                            "required": ["action"],
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["click", "click_element", "set_element_value", "move", "drag", "scroll", "type_text", "paste_rich", "key", "open_url", "launch_app", "open_folder", "wait"]
                                },
                                "hwnd": { "type": "integer" },
                                "element_index": { "type": "integer" },
                                "x": norm_x,
                                "y": norm_y,
                                "from_x": norm_x,
                                "from_y": norm_y,
                                "to_x": norm_x,
                                "to_y": norm_y,
                                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                                "click_count": { "type": "integer", "minimum": 1, "maximum": 3 },
                                "delta_x": { "type": "integer" },
                                "delta_y": { "type": "integer" },
                                "text": { "type": "string" },
                                "format": { "type": "string", "enum": ["text", "md", "html"] },
                                "value": { "type": "string" },
                                "key": { "type": "string" },
                                "url": { "type": "string" },
                                "executable": { "type": "string" },
                                "folder": { "type": "string", "enum": ["desktop", "downloads", "documents", "pictures", "home"] },
                                "ms": { "type": "integer", "minimum": 0, "maximum": 10000 },
                                "target_label": { "type": "string" }
                            }
                        }
                    }
                }
            }
        },
        {
            "name": "overlay_annotate",
            "description": "Draw crisp anti-aliased click-through vector highlights (box, circle, arrow, label) on the Windows desktop using normalized [0.0, 1.0] coordinates, or pass an empty shapes array to clear.",
            "inputSchema": {
                "type": "object",
                "required": ["shapes"],
                "properties": {
                    "shapes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["type"],
                            "properties": {
                                "type": { "type": "string", "enum": ["box", "circle", "arrow", "label"] },
                                "x": norm_x,
                                "y": norm_y,
                                "width": { "type": "number" },
                                "height": { "type": "number" },
                                "radius_px": { "type": "number" },
                                "from_x": norm_x,
                                "from_y": norm_y,
                                "to_x": norm_x,
                                "to_y": norm_y,
                                "label": { "type": "string" },
                                "text": { "type": "string" },
                                "color": { "type": "string" }
                            }
                        }
                    },
                    "banner": { "type": "string" },
                    "mode": { "type": "string", "enum": ["guide", "act", "stop"] }
                }
            }
        }
    ]);
    let extra = json!([
        {
            "name": "browser_list_tabs",
            "description": "List all open Chrome/Edge/Brave/Electron tabs via the Overfly Extension or CDP bridge (returns tab_id, title, url, port).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "browser_switch_tab",
            "description": "Activate and bring a specific browser tab to the foreground by tab_id from browser_list_tabs.",
            "inputSchema": {
                "type": "object",
                "required": ["tab_id"],
                "properties": {
                    "tab_id": { "type": "string", "description": "Tab ID returned by browser_list_tabs or browser_new_tab." }
                }
            }
        },
        {
            "name": "browser_new_tab",
            "description": "Open a new browser tab directly to a strict http:// or https:// URL via the Overfly Extension or CDP bridge.",
            "inputSchema": {
                "type": "object",
                "required": ["url"],
                "properties": {
                    "url": { "type": "string", "description": "Strict http:// or https:// URL to open in a new tab." }
                }
            }
        },
        {
            "name": "browser_inspect",
            "description": "Inspect the active Chrome/Edge/Brave/Electron tab (or a specific tab_id) via native CDP v2 (zero DOM mutation, shadow DOM + iframe + Accessibility tree), returning indexed interactive elements and visible text excerpt.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string", "description": "Optional CDP/extension tab_id; omit for active tab." }
                }
            }
        },
        {
            "name": "browser_click",
            "description": "Click an interactive DOM element indexed by browser_inspect using trusted CDP Input.dispatchMouseEvent (isTrusted === true).",
            "inputSchema": {
                "type": "object",
                "required": ["index"],
                "properties": {
                    "index": { "type": "integer", "minimum": 0 },
                    "tab_id": { "type": "string" },
                    "target_label": { "type": "string", "description": "Optional label of the web control being clicked (for safety gating)." }
                }
            }
        },
        {
            "name": "browser_type",
            "description": "Focus a DOM input/textarea/contenteditable indexed by browser_inspect, optionally select-all & clear existing text (clear=true by default), and insert text via trusted CDP Input.insertText with optional Enter submission.",
            "inputSchema": {
                "type": "object",
                "required": ["index", "text"],
                "properties": {
                    "index": { "type": "integer", "minimum": 0 },
                    "text": { "type": "string" },
                    "clear": { "type": "boolean", "description": "Select-all and replace existing text before typing (default true; set false to append)." },
                    "submit": { "type": "boolean", "description": "Press trusted Enter after typing (default false)." },
                    "tab_id": { "type": "string" },
                    "target_label": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_navigate",
            "description": "Navigate the active Chrome/Edge CDP tab to an http(s) URL and wait for document readiness.",
            "inputSchema": {
                "type": "object",
                "required": ["url"],
                "properties": {
                    "url": { "type": "string" },
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_read",
            "description": "Read clean visible text, title, and URL from the active Chrome/Edge CDP tab.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" }
                }
            }
        },
        {
            "name": "session_status",
            "description": "Read Overfly's current safety state, monitors, latest observation_id, foreground window, and capture-exclusion capability.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "session_stop",
            "description": "Immediately halt automation, release held keys/buttons, and clear all desktop overlays.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "session_resume",
            "description": "Explicitly clear an emergency stop or human-takeover pause so subsequent actions may proceed.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ]);
    if let (Some(a), Some(b)) = (tools.as_array_mut(), extra.as_array()) {
        a.extend(b.iter().cloned());
    }
    tools
}

async fn enforce_mcp_destructive_gate(
    session: &Arc<McpSession>,
    summary: String,
    action: &str,
    args: &Value,
) -> Result<Option<Value>, Value> {
    let Some(blocked) = check_mcp_destructive_gate(action, args) else {
        return Ok(None);
    };
    if !session.interactive_review {
        return Ok(Some(json!({
            "isError": true,
            "content": [{ "type": "text", "text": blocked }],
            "structuredContent": { "blocked": true, "reason": blocked }
        })));
    }
    let req = NativeReviewRequest {
        summary,
        reason: blocked.clone(),
        args_preview: Some(args.to_string().chars().take(160).collect()),
        timeout_secs: Some(15),
    };
    let review = tokio::task::spawn_blocking(move || win::review_bar::request_review_blocking(req))
        .await
        .map_err(|e| rpc_error(-32603, format!("Review task panicked: {e}")))?;

    if !review.approved {
        let why = review
            .reason
            .unwrap_or_else(|| format!("Review outcome: {:?}", review.outcome));
        let msg = format!("Local user rejected MCP action: {why}");
        return Ok(Some(json!({
            "isError": true,
            "content": [{ "type": "text", "text": msg }],
            "structuredContent": { "blocked": true, "reason": msg }
        })));
    }
    Ok(None)
}

async fn handle_tool_call(session: &Arc<McpSession>, params: &Value) -> Result<Value, Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| rpc_error(-32602, "Missing tool name"))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    match name {
        "desktop_list_windows" => {
            let wins = tokio::task::spawn_blocking(win::windows::list_windows)
                .await
                .map_err(|e| rpc_error(-32603, format!("Task failed: {e}")))?
                .map_err(|e| rpc_error(-32000, e.to_string()))?;
            let text = serde_json::to_string_pretty(&wins).unwrap_or_else(|_| "[]".into());
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": { "windows": wins }
            }))
        }

        "desktop_list_installed_apps" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let refresh = args
                .get("refresh")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let payload = tokio::task::spawn_blocking(move || {
                let mut open_windows = win::windows::list_windows().unwrap_or_default();
                let mut installed_apps = win::apps::list_installed_apps_with_refresh(refresh);
                let mut coding_clis = terminal::probe_coding_clis();
                if let Some(ref q) = query {
                    open_windows.retain(|w| {
                        w.title.to_ascii_lowercase().contains(q)
                            || w.exe_name.to_ascii_lowercase().contains(q)
                    });
                    installed_apps.retain(|a| {
                        a.name.to_ascii_lowercase().contains(q)
                            || a.target.to_ascii_lowercase().contains(q)
                    });
                    coding_clis.retain(|c| c.name.to_ascii_lowercase().contains(q));
                }
                installed_apps.truncate(120);
                json!({
                    "query": query,
                    "open_windows": open_windows,
                    "installed_desktop_apps": installed_apps,
                    "coding_clis": coding_clis,
                })
            })
            .await
            .map_err(|e| rpc_error(-32603, format!("App discovery task failed: {e}")))?;

            let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": payload
            }))
        }

        "desktop_observe" => {
            let hwnd = as_i64_loose(args.get("hwnd")).map(|v| v as isize);
            let annotate_som = args
                .get("annotate_som")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let max_w = args
                .get("max_width")
                .and_then(Value::as_u64)
                .unwrap_or(1280) as u32;
            let quality = args
                .get("jpeg_quality")
                .and_then(Value::as_u64)
                .unwrap_or(76) as u8;

            let (frame, image_data_url, som_count, active_window) =
                tokio::task::spawn_blocking(move || -> Result<_, win::OverflyError> {
                    let (raw, active_win) = match hwnd {
                        Some(h) => {
                            let info = win::windows::assert_window_allowed(h)?;
                            let raw = win::capture::capture_window_with_rgb(h, max_w, quality)?;
                            (raw, Some(info))
                        }
                        None => {
                            let fg = win::windows::get_foreground_window()
                                .filter(|w| w.blocked_reason.is_none());
                            let raw = win::capture::capture_desktop_with_rgb(max_w, quality)?;
                            (raw, fg)
                        }
                    };
                    let frame = raw.frame;
                    let mut final_url = frame.data_url.clone();
                    let mut som_tags = 0usize;

                    if annotate_som {
                        if let Some(ref win_info) = active_win {
                            if let Ok(tree) = win::uia::get_ui_tree(win_info.hwnd, 150, false) {
                                let res = if !raw.rgb.is_empty() {
                                    win::som::render_som_from_rgb(
                                        &raw.rgb,
                                        frame.width,
                                        frame.height,
                                        &frame,
                                        &tree.elements,
                                        quality,
                                    )
                                } else {
                                    win::som::render_som_frame(&frame, &tree.elements, quality)
                                };
                                if let Ok((som_url, count)) = res {
                                    if count > 0 {
                                        final_url = som_url;
                                        som_tags = count;
                                    }
                                }
                            }
                        }
                    }
                    Ok((frame, final_url, som_tags, active_win))
                })
                .await
                .map_err(|e| rpc_error(-32603, format!("Capture task failed: {e}")))?
                .map_err(|e| rpc_error(-32000, e.to_string()))?;

            let b64 = image_data_url
                .strip_prefix("data:image/jpeg;base64,")
                .unwrap_or(&image_data_url)
                .to_string();
            let mut full_meta = json!({
                "hwnd": frame.hwnd,
                "width": frame.width,
                "height": frame.height,
                "origin_x": frame.origin_x,
                "origin_y": frame.origin_y,
                "logical_width": frame.logical_width,
                "logical_height": frame.logical_height,
                "capture_method": frame.capture_method,
                "frame_hash": frame.frame_hash,
                "changed": frame.changed,
                "capture_ms": frame.capture_ms,
                "som_count": som_count,
                "active_window": active_window,
            });
            let obs_id = session.record_frame(frame);
            full_meta["observation_id"] = json!(obs_id);

            Ok(json!({
                "content": [
                    { "type": "image", "data": b64, "mimeType": "image/jpeg" },
                    { "type": "text", "text": serde_json::to_string_pretty(&full_meta).unwrap_or_default() }
                ],
                "structuredContent": full_meta
            }))
        }

        "desktop_zoom_inspect" => {
            let latest = session.latest_frame().map(|(_, f)| f);
            let cx = resolve_axis(
                args.get("x")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| rpc_error(-32602, "desktop_zoom_inspect requires 'x'"))?,
                latest.as_ref(),
                'x',
            );
            let cy = resolve_axis(
                args.get("y")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| rpc_error(-32602, "desktop_zoom_inspect requires 'y'"))?,
                latest.as_ref(),
                'y',
            );
            let radius_px = args
                .get("radius_px")
                .and_then(Value::as_i64)
                .unwrap_or(220)
                .clamp(80, 600) as i32;
            let out_size = args
                .get("out_size")
                .and_then(Value::as_u64)
                .unwrap_or(768)
                .clamp(384, 1024) as u32;
            let quality = args
                .get("jpeg_quality")
                .and_then(Value::as_u64)
                .unwrap_or(86)
                .clamp(55, 95) as u8;

            let frame = tokio::task::spawn_blocking(move || {
                win::capture::capture_zoom_crop(cx, cy, radius_px, out_size, quality)
            })
            .await
            .map_err(|e| rpc_error(-32603, format!("Zoom crop task failed: {e}")))?
            .map_err(|e| rpc_error(-32000, e.to_string()))?;

            let b64 = frame
                .data_url
                .strip_prefix("data:image/jpeg;base64,")
                .unwrap_or(&frame.data_url)
                .to_string();
            let mut full_meta = json!({
                "center_x": cx,
                "center_y": cy,
                "radius_px": radius_px,
                "width": frame.width,
                "height": frame.height,
                "origin_x": frame.origin_x,
                "origin_y": frame.origin_y,
                "logical_width": frame.logical_width,
                "logical_height": frame.logical_height,
                "capture_method": frame.capture_method,
                "capture_ms": frame.capture_ms,
                "hint": "Follow-up desktop_act clicks with normalized [0.0, 1.0] coordinates map directly inside this zoomed crop."
            });
            let obs_id = session.record_frame(frame);
            full_meta["observation_id"] = json!(obs_id);

            Ok(json!({
                "content": [
                    { "type": "image", "data": b64, "mimeType": "image/jpeg" },
                    { "type": "text", "text": serde_json::to_string_pretty(&full_meta).unwrap_or_default() }
                ],
                "structuredContent": full_meta
            }))
        }

        "desktop_ui_tree" => {
            let requested_hwnd = as_i64_loose(args.get("hwnd")).map(|v| v as isize);
            let max_el = args
                .get("max_elements")
                .and_then(Value::as_u64)
                .unwrap_or(160) as usize;
            let disable_diff = args
                .get("disable_diff")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let tree = tokio::task::spawn_blocking(move || {
                let target_hwnd = match requested_hwnd {
                    Some(h) => h,
                    None => {
                        let fg = win::windows::get_foreground_window().ok_or_else(|| {
                            win::OverflyError::InvalidInput(
                                "No active foreground window found; pass an explicit hwnd".into(),
                            )
                        })?;
                        if let Some(reason) = fg.blocked_reason {
                            return Err(win::OverflyError::HardDenied(reason));
                        }
                        fg.hwnd
                    }
                };
                win::uia::get_ui_tree(target_hwnd, max_el, disable_diff)
            })
            .await
            .map_err(|e| rpc_error(-32603, format!("UIA task failed: {e}")))?
            .map_err(|e| rpc_error(-32000, e.to_string()))?;

            session.record_ui_hwnd(tree.hwnd);
            let summary = json!({
                "hwnd": tree.hwnd,
                "element_count": tree.elements.len(),
                "focused_element": tree.focused_element,
                "diff_summary": tree.diff_summary,
                "capture_ms": tree.capture_ms,
                "tree": tree.formatted_tree,
            });
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&summary).unwrap_or_default() }],
                "structuredContent": summary
            }))
        }

        "desktop_act" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "Missing 'action' field"))?
                .to_string();
            let gen_before = ControlOwner::global().generation();

            if let Some(blocked_resp) = enforce_mcp_destructive_gate(
                session,
                format!("MCP desktop_act: {action}"),
                &action,
                &args,
            )
            .await?
            {
                return Ok(blocked_resp);
            }

            let latest = session.latest_frame();
            if let Some(expected_id) = args.get("expected_observation_id").and_then(Value::as_u64) {
                let current_id = latest.as_ref().map(|(id, _)| *id).unwrap_or(0);
                if current_id != expected_id {
                    let msg = format!(
                        "Stale observation_id {expected_id} (current is {current_id}). Call desktop_observe first."
                    );
                    return Ok(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": msg }],
                        "structuredContent": { "stale": true, "expected_observation_id": expected_id, "current_observation_id": current_id }
                    }));
                }
            }

            let frame_opt = latest.map(|(_, f)| f);
            let last_hwnd = session.latest_ui_hwnd();
            let args_clone = args.clone();
            let action_for_meta = action.clone();

            let result = tokio::task::spawn_blocking(move || -> Result<String, win::OverflyError> {
                ControlOwner::global().assert_generation(Some(gen_before))?;
                let safety = SafetyController::global();
                safety.set_turn_active(true);
                let exec_res = execute_mcp_action(&action, &args_clone, frame_opt.as_ref(), last_hwnd);
                safety.set_turn_active(false);
                exec_res
            })
            .await
            .map_err(|e| rpc_error(-32603, format!("Action task failed: {e}")))?;

            match result {
                Ok(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": { "ok": true, "action": action_for_meta, "message": msg }
                })),
                Err(e) => {
                    let err_text = e.to_string();
                    Ok(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": err_text }],
                        "structuredContent": { "ok": false, "action": action_for_meta, "error": err_text }
                    }))
                }
            }
        }

        "desktop_batch_act" => {
            let steps = args
                .get("steps")
                .and_then(Value::as_array)
                .ok_or_else(|| rpc_error(-32602, "desktop_batch_act requires a 'steps' array"))?;
            if steps.is_empty() {
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "desktop_batch_act requires at least 1 step" }],
                    "structuredContent": { "ok": false, "completed": 0 }
                }));
            }

            let latest = session.latest_frame();
            if let Some(expected_id) = args.get("expected_observation_id").and_then(Value::as_u64) {
                let current_id = latest.as_ref().map(|(id, _)| *id).unwrap_or(0);
                if current_id != expected_id {
                    let msg = format!(
                        "Stale observation_id {expected_id} (current is {current_id}). Call desktop_observe first."
                    );
                    return Ok(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": msg }],
                        "structuredContent": { "stale": true, "expected_observation_id": expected_id, "current_observation_id": current_id }
                    }));
                }
            }

            let frame_opt = latest.map(|(_, f)| f);
            let mut results: Vec<Value> = Vec::new();
            let capped: Vec<Value> = steps.iter().take(8).cloned().collect();
            let gen_before = ControlOwner::global().generation();

            for (i, step) in capped.iter().enumerate() {
                let action = step
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if action.is_empty() {
                    let msg = format!("Batch step {} missing 'action'", i + 1);
                    return Ok(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": msg }],
                        "structuredContent": { "ok": false, "failed_step": i + 1, "completed": results.len(), "results": results }
                    }));
                }

                if let Some(blocked_resp) = enforce_mcp_destructive_gate(
                    session,
                    format!("MCP batch step {}/{}: {action}", i + 1, capped.len()),
                    &action,
                    step,
                )
                .await?
                {
                    return Ok(blocked_resp);
                }

                let step_clone = step.clone();
                let frame_clone = frame_opt.clone();
                let last_hwnd = session.latest_ui_hwnd();
                let act_name = action.clone();
                let exec = tokio::task::spawn_blocking(move || -> Result<String, win::OverflyError> {
                    ControlOwner::global().assert_generation(Some(gen_before))?;
                    let safety = SafetyController::global();
                    safety.set_turn_active(true);
                    let r = execute_mcp_action(&act_name, &step_clone, frame_clone.as_ref(), last_hwnd);
                    safety.set_turn_active(false);
                    r
                })
                .await
                .map_err(|e| rpc_error(-32603, format!("Batch action task failed: {e}")))?;

                match exec {
                    Ok(msg) => {
                        results.push(json!({
                            "step": i + 1,
                            "action": action,
                            "ok": true,
                            "message": msg,
                        }));
                    }
                    Err(e) => {
                        let err_msg = e.to_string();
                        results.push(json!({
                            "step": i + 1,
                            "action": action,
                            "ok": false,
                            "error": err_msg,
                        }));
                        return Ok(json!({
                            "isError": true,
                            "content": [{ "type": "text", "text": format!("Batch halted at step {} ({action}): {err_msg}", i + 1) }],
                            "structuredContent": { "ok": false, "failed_step": i + 1, "completed": i, "results": results }
                        }));
                    }
                }
            }

            let summary = json!({
                "ok": true,
                "completed": results.len(),
                "total": capped.len(),
                "results": results,
            });
            let mut content = vec![json!({
                "type": "text",
                "text": serde_json::to_string_pretty(&summary).unwrap_or_default()
            })];

            if args.get("observe_after").and_then(Value::as_bool).unwrap_or(false) {
                if let Ok(Ok(frame)) = tokio::task::spawn_blocking(|| {
                    win::capture::capture_desktop(1280, 76)
                })
                .await
                {
                    let b64 = frame
                        .data_url
                        .strip_prefix("data:image/jpeg;base64,")
                        .unwrap_or(&frame.data_url)
                        .to_string();
                    let _ = session.record_frame(frame);
                    content.insert(0, json!({ "type": "image", "data": b64, "mimeType": "image/jpeg" }));
                }
            }

            Ok(json!({
                "content": content,
                "structuredContent": summary
            }))
        }

        "overlay_annotate" => {
            let raw_shapes = args
                .get("shapes")
                .and_then(Value::as_array)
                .ok_or_else(|| rpc_error(-32602, "Missing 'shapes' array"))?;
            let banner = args
                .get("banner")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("guide")
                .to_string();

            if raw_shapes.is_empty() {
                win::overlay::clear_overlay().map_err(|e| rpc_error(-32000, e.to_string()))?;
                return Ok(json!({
                    "content": [{ "type": "text", "text": "Cleared all desktop annotations." }],
                    "structuredContent": { "cleared": true, "shape_count": 0 }
                }));
            }

            let frame_opt = session.latest_frame().map(|(_, f)| f);
            let frame_ref = frame_opt.as_ref();
            let mut shapes = Vec::new();
            for item in raw_shapes.iter().take(16) {
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("box");
                let color = item
                    .get("color")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);

                match kind {
                    "circle" => shapes.push(OverlayShape::Circle {
                        x: resolve_axis(
                            item.get("x").and_then(Value::as_f64).unwrap_or(0.5),
                            frame_ref,
                            'x',
                        ),
                        y: resolve_axis(
                            item.get("y").and_then(Value::as_f64).unwrap_or(0.5),
                            frame_ref,
                            'y',
                        ),
                        radius: item
                            .get("radius_px")
                            .and_then(Value::as_f64)
                            .unwrap_or(24.0) as f32,
                        label,
                        color,
                    }),
                    "arrow" => shapes.push(OverlayShape::Arrow {
                        from_x: resolve_axis(
                            item.get("from_x").and_then(Value::as_f64).unwrap_or(0.4),
                            frame_ref,
                            'x',
                        ),
                        from_y: resolve_axis(
                            item.get("from_y").and_then(Value::as_f64).unwrap_or(0.4),
                            frame_ref,
                            'y',
                        ),
                        to_x: resolve_axis(
                            item.get("to_x").and_then(Value::as_f64).unwrap_or(0.5),
                            frame_ref,
                            'x',
                        ),
                        to_y: resolve_axis(
                            item.get("to_y").and_then(Value::as_f64).unwrap_or(0.5),
                            frame_ref,
                            'y',
                        ),
                        label,
                        color,
                    }),
                    "label" => shapes.push(OverlayShape::Label {
                        x: resolve_axis(
                            item.get("x").and_then(Value::as_f64).unwrap_or(0.5),
                            frame_ref,
                            'x',
                        ),
                        y: resolve_axis(
                            item.get("y").and_then(Value::as_f64).unwrap_or(0.5),
                            frame_ref,
                            'y',
                        ),
                        text: item
                            .get("text")
                            .or_else(|| item.get("label"))
                            .and_then(Value::as_str)
                            .unwrap_or("Target")
                            .to_string(),
                        color,
                    }),
                    _ => shapes.push(OverlayShape::Box {
                        x: resolve_axis(
                            item.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                            frame_ref,
                            'x',
                        ),
                        y: resolve_axis(
                            item.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                            frame_ref,
                            'y',
                        ),
                        width: resolve_span(
                            item.get("width").and_then(Value::as_f64).unwrap_or(0.08),
                            frame_ref,
                            'x',
                        ),
                        height: resolve_span(
                            item.get("height").and_then(Value::as_f64).unwrap_or(0.05),
                            frame_ref,
                            'y',
                        ),
                        label,
                        color,
                    }),
                }
            }

            let count = shapes.len();
            win::overlay::set_overlay_shapes(shapes, banner, Some(&mode))
                .map_err(|e| rpc_error(-32000, e.to_string()))?;
            let msg = format!("Rendered {count} vector overlay shape(s).");
            Ok(json!({
                "content": [{ "type": "text", "text": msg }],
                "structuredContent": { "cleared": false, "shape_count": count, "mode": mode }
            }))
        }

        "window_control" => {
            let win_action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "window_control requires 'action'"))?
                .to_string();
            // Validate action string upfront so malformed actions return a clean error
            if let Err(e) = win::windows::parse_window_action(&win_action) {
                let err_text = e.to_string();
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": err_text }],
                    "structuredContent": { "ok": false, "action": win_action, "error": err_text }
                }));
            }
            let gen_before = ControlOwner::global().generation();
            if let Some(blocked_resp) = enforce_mcp_destructive_gate(
                session,
                format!("MCP window_control: {win_action}"),
                "window_control",
                &args,
            )
            .await?
            {
                return Ok(blocked_resp);
            }
            let requested_hwnd = as_i64_loose(args.get("hwnd")).map(|v| v as isize);
            let act_for_meta = win_action.clone();
            let result = tokio::task::spawn_blocking(move || -> Result<String, win::OverflyError> {
                ControlOwner::global().assert_generation(Some(gen_before))?;
                let target_hwnd = match requested_hwnd {
                    Some(h) => h,
                    None => {
                        let fg = win::windows::get_foreground_window().ok_or_else(|| {
                            win::OverflyError::InvalidInput(
                                "No active foreground window found; pass an explicit hwnd".into(),
                            )
                        })?;
                        fg.hwnd
                    }
                };
                win::windows::window_control(target_hwnd, &win_action)
            })
            .await
            .map_err(|e| rpc_error(-32603, format!("window_control task failed: {e}")))?;

            match result {
                Ok(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": { "ok": true, "action": act_for_meta, "message": msg }
                })),
                Err(e) => {
                    let err_text = e.to_string();
                    Ok(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": err_text }],
                        "structuredContent": { "ok": false, "action": act_for_meta, "error": err_text }
                    }))
                }
            }
        }

        "browser_list_tabs" => match cdp::list_tabs().await {
            Ok(tabs) => {
                let compact: Vec<Value> = tabs
                    .iter()
                    .map(|t| {
                        json!({
                            "tab_id": t.id,
                            "title": t.title,
                            "url": t.url,
                            "port": t.port,
                        })
                    })
                    .collect();
                let payload = json!({ "ok": true, "count": compact.len(), "tabs": compact });
                Ok(json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                    "structuredContent": payload
                }))
            }
            Err(e) => Ok(json!({
                "isError": true,
                "content": [{ "type": "text", "text": e }],
                "structuredContent": { "ok": false, "error": e }
            })),
        },

        "browser_switch_tab" => {
            let tab_id = args
                .get("tab_id")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "browser_switch_tab requires 'tab_id'"))?;
            if let Err(e) = SafetyController::global().assert_can_act() {
                let err = e.to_string();
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": err }],
                    "structuredContent": { "ok": false, "error": err }
                }));
            }
            match cdp::switch_tab(tab_id).await {
                Ok(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": { "ok": true, "tab_id": tab_id, "message": msg }
                })),
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "tab_id": tab_id, "error": e }
                })),
            }
        }

        "browser_new_tab" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "browser_new_tab requires 'url'"))?;
            if let Err(e) = cdp::validate_http_url(url) {
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "url": url, "error": e }
                }));
            }
            if let Err(e) = SafetyController::global().assert_can_act() {
                let err = e.to_string();
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": err }],
                    "structuredContent": { "ok": false, "error": err }
                }));
            }
            match cdp::new_tab(url).await {
                Ok(tab) => {
                    let payload = json!({
                        "ok": true,
                        "tab_id": tab.id,
                        "title": tab.title,
                        "url": tab.url,
                        "port": tab.port,
                    });
                    Ok(json!({
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                        "structuredContent": payload
                    }))
                }
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "url": url, "error": e }
                })),
            }
        }

        "browser_inspect" => {
            let tab_id = args.get("tab_id").and_then(Value::as_str);
            match cdp::inspect_page(tab_id).await {
                Ok(snapshot) => {
                    let structured = serde_json::to_value(&snapshot).unwrap_or_else(|_| json!({}));
                    let text = serde_json::to_string_pretty(&structured).unwrap_or_default();
                    Ok(json!({
                        "content": [{ "type": "text", "text": text }],
                        "structuredContent": structured
                    }))
                }
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "error": e }
                })),
            }
        }

        "browser_click" => {
            let index = args
                .get("index")
                .and_then(Value::as_u64)
                .ok_or_else(|| rpc_error(-32602, "browser_click requires 'index'"))?
                as usize;
            let tab_id = args.get("tab_id").and_then(Value::as_str);
            let gen_before = ControlOwner::global().generation();
            if let Some(blocked_resp) = enforce_mcp_destructive_gate(
                session,
                format!("MCP browser_click [{index}]"),
                "browser_click",
                &args,
            )
            .await?
            {
                return Ok(blocked_resp);
            }
            if let Err(e) = ControlOwner::global()
                .assert_generation(Some(gen_before))
                .and_then(|_| SafetyController::global().assert_can_act())
            {
                let err = e.to_string();
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": err }],
                    "structuredContent": { "ok": false, "error": err }
                }));
            }
            match cdp::click_element(index, tab_id).await {
                Ok(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": { "ok": true, "index": index, "message": msg }
                })),
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "index": index, "error": e }
                })),
            }
        }

        "browser_type" => {
            let index = args
                .get("index")
                .and_then(Value::as_u64)
                .ok_or_else(|| rpc_error(-32602, "browser_type requires 'index'"))?
                as usize;
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "browser_type requires 'text'"))?;
            let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
            let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(true);
            let tab_id = args.get("tab_id").and_then(Value::as_str);
            let gen_before = ControlOwner::global().generation();
            if let Some(blocked_resp) = enforce_mcp_destructive_gate(
                session,
                format!("MCP browser_type [{index}]"),
                "browser_type",
                &args,
            )
            .await?
            {
                return Ok(blocked_resp);
            }
            if let Err(e) = ControlOwner::global()
                .assert_generation(Some(gen_before))
                .and_then(|_| SafetyController::global().assert_can_act())
            {
                let err = e.to_string();
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": err }],
                    "structuredContent": { "ok": false, "error": err }
                }));
            }
            match cdp::type_into_element(index, text, submit, clear, tab_id).await {
                Ok(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": { "ok": true, "index": index, "submit": submit, "clear": clear, "message": msg }
                })),
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "index": index, "error": e }
                })),
            }
        }

        "browser_navigate" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "browser_navigate requires 'url'"))?;
            let tab_id = args.get("tab_id").and_then(Value::as_str);
            if let Err(e) = SafetyController::global().assert_can_act() {
                let err = e.to_string();
                return Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": err }],
                    "structuredContent": { "ok": false, "error": err }
                }));
            }
            match cdp::navigate(url, tab_id).await {
                Ok(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": { "ok": true, "url": url, "message": msg }
                })),
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "url": url, "error": e }
                })),
            }
        }

        "browser_read" => {
            let tab_id = args.get("tab_id").and_then(Value::as_str);
            match cdp::read_page_text(tab_id).await {
                Ok(text) => Ok(json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": { "ok": true, "text": text }
                })),
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e }],
                    "structuredContent": { "ok": false, "error": e }
                })),
            }
        }

        "session_status" => {
            let owner = crate::core::owner::ControlOwner::global().snapshot();
            let safety = SafetyController::global().state();
            let fg = win::windows::get_foreground_window();
            let monitors = win::dpi::enumerate_monitors();
            let obs_id = session.latest_frame().map(|(id, _)| id);
            let status = json!({
                "session": owner,
                "safety": safety,
                "observation_id": obs_id,
                "foreground_window": fg,
                "monitors": monitors,
                "capture_exclusion_supported": win::overlay::probe_capture_exclusion(),
            });
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&status).unwrap_or_default() }],
                "structuredContent": status
            }))
        }

        "session_stop" => {
            SafetyController::global().trigger_emergency_stop();
            let snap = crate::core::owner::ControlOwner::global().interrupt(
                crate::core::owner::SessionState::Stopped,
                "Stopped via MCP session_stop",
            );
            Ok(json!({
                "content": [{ "type": "text", "text": "Emergency stop triggered, held inputs released, and overlays cleared." }],
                "structuredContent": { "stopped": true, "session": snap }
            }))
        }

        "session_resume" => {
            let snap = crate::core::owner::ControlOwner::global().resume();
            Ok(json!({
                "content": [{ "type": "text", "text": "Safety pause/stop reset — session ready." }],
                "structuredContent": { "resumed": true, "session": snap }
            }))
        }

        unknown => Err(rpc_error(-32601, format!("Unknown tool '{unknown}'"))),
    }
}

fn execute_mcp_action(
    action: &str,
    args: &Value,
    frame: Option<&CapturedFrame>,
    default_ui_hwnd: Option<isize>,
) -> Result<String, win::OverflyError> {
    let hwnd = as_i64_loose(args.get("hwnd")).map(|v| v as isize);
    let parse_btn = || match args.get("button").and_then(Value::as_str).unwrap_or("left") {
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => MouseButton::Left,
    };

    match action {
        "click" => {
            let sx = resolve_axis(
                args.get("x").and_then(Value::as_f64).ok_or_else(|| {
                    win::OverflyError::InvalidInput("click requires 'x'".into())
                })?,
                frame,
                'x',
            );
            let sy = resolve_axis(
                args.get("y").and_then(Value::as_f64).ok_or_else(|| {
                    win::OverflyError::InvalidInput("click requires 'y'".into())
                })?,
                frame,
                'y',
            );
            if let Some(h) = hwnd {
                let _ = win::windows::activate_window(h)?;
            }
            let _ = win::windows::check_point_accessible(hwnd, sx, sy)?;
            let count = args
                .get("click_count")
                .and_then(Value::as_u64)
                .unwrap_or(1) as u8;
            win::input::click_point(sx, sy, parse_btn(), count)?;
            Ok(format!("Clicked ({sx}, {sy})"))
        }
        "click_element" => {
            let h = hwnd.or(default_ui_hwnd).ok_or_else(|| {
                win::OverflyError::InvalidInput("click_element requires 'hwnd'".into())
            })?;
            let idx = resolve_element_index(args).ok_or_else(|| {
                win::OverflyError::InvalidInput("click_element requires 'element_index'".into())
            })?;
            let _ = win::windows::activate_window(h)?;
            let btn = parse_btn();
            let count = args
                .get("click_count")
                .and_then(Value::as_u64)
                .unwrap_or(1) as u8;
            let (cx, cy, invoked) = win::uia::invoke_or_locate_element(h, idx)?;
            if invoked && matches!(btn, MouseButton::Left) && count == 1 {
                Ok(format!("Invoked element [{idx}] via UI Automation"))
            } else {
                win::input::click_point(cx, cy, btn, count)?;
                Ok(format!("Clicked element [{idx}] at ({cx}, {cy})"))
            }
        }
        "set_element_value" => {
            let h = hwnd.or(default_ui_hwnd).ok_or_else(|| {
                win::OverflyError::InvalidInput("set_element_value requires 'hwnd'".into())
            })?;
            let idx = resolve_element_index(args).ok_or_else(|| {
                win::OverflyError::InvalidInput(
                    "set_element_value requires 'element_index'".into(),
                )
            })?;
            let val = args
                .get("value")
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let _ = win::windows::activate_window(h)?;
            win::uia::set_element_value(h, idx, val)?;
            Ok(format!("Updated value of element [{idx}]"))
        }
        "move" => {
            let sx = resolve_axis(
                args.get("x").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'x',
            );
            let sy = resolve_axis(
                args.get("y").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'y',
            );
            win::input::move_mouse(sx, sy)?;
            Ok(format!("Moved pointer to ({sx}, {sy})"))
        }
        "drag" => {
            let fx = resolve_axis(
                args.get("from_x").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'x',
            );
            let fy = resolve_axis(
                args.get("from_y").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'y',
            );
            let tx = resolve_axis(
                args.get("to_x").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'x',
            );
            let ty = resolve_axis(
                args.get("to_y").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'y',
            );
            let _ = win::windows::check_point_accessible(hwnd, fx, fy)?;
            let _ = win::windows::check_point_accessible(hwnd, tx, ty)?;
            win::input::drag_points(fx, fy, tx, ty, 12)?;
            Ok(format!("Dragged ({fx},{fy}) -> ({tx},{ty})"))
        }
        "scroll" => {
            let sx = resolve_axis(
                args.get("x").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'x',
            );
            let sy = resolve_axis(
                args.get("y").and_then(Value::as_f64).unwrap_or(0.5),
                frame,
                'y',
            );
            let dx = args.get("delta_x").and_then(Value::as_i64).unwrap_or(0) as i32;
            let dy = args.get("delta_y").and_then(Value::as_i64).unwrap_or(120) as i32;
            let _ = win::windows::check_point_accessible(hwnd, sx, sy)?;
            win::input::scroll_at(sx, sy, dx, dy)?;
            Ok(format!("Scrolled ({dx}, {dy}) at ({sx}, {sy})"))
        }
        "type_text" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| win::OverflyError::InvalidInput("type_text requires 'text'".into()))?;
            if let Some(h) = hwnd {
                let _ = win::windows::activate_window(h)?;
            }
            win::input::type_text(text)?;
            Ok(format!("Typed {} character(s)", text.chars().count()))
        }
        "paste_rich" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| win::OverflyError::InvalidInput("paste_rich requires 'text'".into()))?;
            let fmt = args.get("format").and_then(Value::as_str).unwrap_or("text");
            if let Some(h) = hwnd {
                let _ = win::windows::activate_window(h)?;
            }
            win::clipboard::paste_rich(text, fmt)
        }
        "key" => {
            let key = args
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| win::OverflyError::InvalidInput("key requires 'key'".into()))?;
            if let Some(h) = hwnd {
                let _ = win::windows::activate_window(h)?;
            }
            win::input::press_key_chord(key)?;
            Ok(format!("Pressed '{key}'"))
        }
        "open_url" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| win::OverflyError::InvalidInput("open_url requires 'url'".into()))?;
            win::windows::open_url(url)
        }
        "launch_app" => {
            let exe = args
                .get("executable")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    win::OverflyError::InvalidInput("launch_app requires 'executable'".into())
                })?;
            win::windows::launch_app(exe)
        }
        "open_folder" => {
            let folder = args
                .get("folder")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    win::OverflyError::InvalidInput("open_folder requires 'folder'".into())
                })?;
            win::windows::open_folder(folder)
        }
        "wait" => {
            let ms = args
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or(300)
                .min(10_000);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                SafetyController::global().assert_can_act()?;
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                std::thread::sleep(rem.min(std::time::Duration::from_millis(35)));
            }
            Ok(format!("Waited {ms}ms"))
        }
        other => Err(win::OverflyError::InvalidInput(format!(
            "Unsupported action '{other}'"
        ))),
    }
}

pub async fn handle_rpc_line(session: &Arc<McpSession>, line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let req: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": rpc_error(-32700, "Parse error")
            }));
        }
    };

    let method = req.get("method").and_then(Value::as_str);
    let id = req.get("id");
    if req.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || method.is_none() {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": id.cloned().unwrap_or(Value::Null),
            "error": rpc_error(-32600, "Invalid Request")
        }));
    }

    // Notifications carry no id and expect no response.
    let id = id?.clone();
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method.unwrap() {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"))
                .unwrap_or("2025-11-25");
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": "overfly",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => handle_tool_call(session, &params).await,
        other => Err(rpc_error(-32601, format!("Method '{other}' not found"))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err(err) => json!({ "jsonrpc": "2.0", "id": id, "error": err }),
    })
}

fn is_preempt_stop_request(line: &str) -> bool {
    let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
        return false;
    };
    req.get("method").and_then(Value::as_str) == Some("tools/call")
        && req
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            == Some("session_stop")
}

async fn write_rpc_response(writer: &mut (impl AsyncWrite + Unpin), resp: &Value) -> io::Result<()> {
    let mut out = serde_json::to_vec(resp).unwrap_or_default();
    out.push(b'\n');
    writer.write_all(&out).await?;
    writer.flush().await
}

pub async fn serve_rw(
    reader: impl AsyncBufRead + Unpin,
    writer: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    serve_rw_with_session(McpSession::new(), reader, writer).await
}

async fn serve_rw_with_session(
    session: Arc<McpSession>,
    mut reader: impl AsyncBufRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut pending: VecDeque<String> = VecDeque::new();
    let mut active: Option<tokio::task::JoinHandle<Option<Value>>> = None;
    let mut eof = false;
    let mut line = String::new();

    loop {
        if active.is_none() {
            if let Some(next_req) = pending.pop_front() {
                let sess = session.clone();
                active = Some(tokio::spawn(async move {
                    handle_rpc_line(&sess, &next_req).await
                }));
            } else if eof {
                break;
            }
        }

        if let Some(handle) = active.as_mut() {
            if eof {
                if let Ok(Some(resp)) = handle.await {
                    write_rpc_response(&mut writer, &resp).await?;
                }
                active = None;
                continue;
            }

            line.clear();
            tokio::select! {
                res = handle => {
                    active = None;
                    if let Ok(Some(resp)) = res {
                        write_rpc_response(&mut writer, &resp).await?;
                    }
                }
                read_res = reader.read_line(&mut line) => {
                    let n = read_res?;
                    if n == 0 {
                        eof = true;
                    } else if is_preempt_stop_request(&line) {
                        // Out-of-band preemption: interrupt active ControlOwner & SafetyController immediately!
                        pending.clear();
                        let _ = ControlOwner::global().interrupt(
                            SessionState::Stopped,
                            "Preempted out-of-band by MCP session_stop",
                        );
                        SafetyController::global().trigger_emergency_stop();
                        if let Some(resp) = handle_rpc_line(&session, &line).await {
                            write_rpc_response(&mut writer, &resp).await?;
                        }
                    } else if !line.trim().is_empty() {
                        pending.push_back(line.clone());
                    }
                }
            }
        } else {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                eof = true;
            } else if is_preempt_stop_request(&line) {
                if let Some(resp) = handle_rpc_line(&session, &line).await {
                    write_rpc_response(&mut writer, &resp).await?;
                }
            } else if !line.trim().is_empty() {
                pending.push_back(line.clone());
            }
        }
    }
    Ok(())
}

pub async fn serve_stdio() -> io::Result<()> {
    win::dpi::enable_per_monitor_v2_dpi();
    win::overlay::ensure_overlay_thread();
    win::review_bar::ensure_review_bar_thread();
    SafetyController::global().start_hooks();
    crate::ext_bridge::spawn_extension_bridge();
    serve_rw_with_session(
        McpSession::new_interactive(),
        BufReader::new(io::stdin()),
        io::stdout(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_initialize_tools_list_and_safety_gates() {
        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"desktop_act","arguments":{"action":"type_text","text":"rm -rf /tmp/test"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"desktop_act","arguments":{"action":"key","key":"Delete"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"desktop_act","arguments":{"action":"paste_rich","text":"format c: /q","format":"text"}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"browser_click","arguments":{"index":1,"target_label":"Delete Account"}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"desktop_list_installed_apps","arguments":{"query":"notepad"}}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"session_status","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"window_control","arguments":{"hwnd":12345,"action":"close"}}}"#,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"window_control","arguments":{"hwnd":12345,"action":"kill"}}}"#,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"browser_new_tab","arguments":{"url":"javascript:alert(1)"}}}"#,
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_rw(BufReader::new(input.as_bytes()), &mut out)
            .await
            .expect("serve_rw failed");

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        // 11 responses (notification produces none)
        assert_eq!(lines.len(), 11);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "overfly");
        assert_eq!(lines[0]["result"]["protocolVersion"], "2025-03-26");

        let tools = lines[1]["result"]["tools"].as_array().unwrap();
        for expected in [
            "desktop_list_windows",
            "desktop_list_installed_apps",
            "desktop_observe",
            "desktop_zoom_inspect",
            "desktop_ui_tree",
            "desktop_act",
            "desktop_batch_act",
            "window_control",
            "overlay_annotate",
            "browser_list_tabs",
            "browser_switch_tab",
            "browser_new_tab",
            "browser_inspect",
            "browser_click",
            "browser_type",
            "browser_navigate",
            "browser_read",
            "session_status",
            "session_stop",
            "session_resume",
        ] {
            assert!(
                tools.iter().any(|t| t["name"] == expected),
                "missing MCP v2 tool: {expected}"
            );
        }
        let act_tool = tools.iter().find(|t| t["name"] == "desktop_act").unwrap();
        let act_enum = act_tool["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(act_enum.iter().any(|v| v == "paste_rich"));
        assert!(act_enum.iter().any(|v| v == "open_folder"));

        let btype_tool = tools.iter().find(|t| t["name"] == "browser_type").unwrap();
        assert!(btype_tool["inputSchema"]["properties"]["clear"].is_object());

        // Destructive shell text, Delete key, paste_rich shell text, and destructive browser_click must be blocked
        assert_eq!(lines[2]["result"]["isError"], true);
        assert_eq!(lines[3]["result"]["isError"], true);
        assert_eq!(lines[4]["result"]["isError"], true);
        assert_eq!(lines[5]["result"]["isError"], true);

        // desktop_list_installed_apps returns structuredContent
        assert!(lines[6]["result"]["structuredContent"]["installed_desktop_apps"].is_array());
        assert!(lines[6]["result"]["structuredContent"]["coding_clis"].is_array());

        // session_status succeeds with structuredContent + monitors
        assert!(lines[7]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("capture_exclusion_supported"));
        assert!(lines[7]["result"]["structuredContent"]["monitors"].is_array());

        // window_control(close) is gated by MCP destructive confirmation; invalid action & non-http new_tab rejected
        assert_eq!(lines[8]["result"]["isError"], true);
        assert_eq!(lines[8]["result"]["structuredContent"]["blocked"], true);
        assert_eq!(lines[9]["result"]["isError"], true);
        assert_eq!(lines[10]["result"]["isError"], true);
    }

    #[tokio::test]
    async fn mcp_session_stop_preempts_inflight_wait_immediately() {
        let _safety_guard = crate::win::safety::SAFETY_TEST_LOCK.lock().await;
        let _ = ControlOwner::global().resume();
        let (mut client_w, server_r) = tokio::io::duplex(4096);
        let (server_w, client_r) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            let _ = serve_rw(BufReader::new(server_r), server_w).await;
        });

        let started = std::time::Instant::now();
        client_w
            .write_all(
                br#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"desktop_act","arguments":{"action":"wait","ms":5000}}}
"#,
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(90)).await;
        client_w
            .write_all(
                br#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"session_stop","arguments":{}}}
"#,
            )
            .await
            .unwrap();
        drop(client_w);

        let mut out_reader = BufReader::new(client_r);
        let mut out_lines = Vec::new();
        let mut buf = String::new();
        while out_reader.read_line(&mut buf).await.unwrap() > 0 {
            out_lines.push(serde_json::from_str::<Value>(&buf).unwrap());
            buf.clear();
        }
        let _ = server.await;
        let elapsed_ms = started.elapsed().as_millis();

        // Must have preempted the 5000ms wait well under 1500ms!
        assert!(
            elapsed_ms < 1500,
            "session_stop failed to preempt 5000ms wait (took {elapsed_ms}ms)"
        );
        assert_eq!(out_lines.len(), 2);
        assert!(out_lines.iter().any(|v| v["id"] == 11));
        assert!(out_lines.iter().any(|v| v["id"] == 10 && v["result"]["isError"] == true));
        let _ = ControlOwner::global().resume();
    }
}
