use crate::win::windows::{assert_window_allowed, check_point_accessible};
use crate::win::{OverflyError, PointElementInfo, UiElement, UiTreeSnapshot, WindowRect};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Instant;

#[cfg(windows)]
use ::windows::core::BSTR;
#[cfg(windows)]
use ::windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, WPARAM};
#[cfg(windows)]
use ::windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
#[cfg(windows)]
use ::windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_CONTROLTYPE_ID,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_GETOBJECT,
};

enum UiaCommand {
    Inspect {
        hwnd: isize,
        win_rect: WindowRect,
        max_elements: usize,
        disable_diff: bool,
        reply: mpsc::Sender<Result<UiTreeSnapshot, OverflyError>>,
    },
    Invoke {
        hwnd: isize,
        index: usize,
        reply: mpsc::Sender<Result<(i32, i32, bool), OverflyError>>,
    },
    SetValue {
        hwnd: isize,
        index: usize,
        value: String,
        reply: mpsc::Sender<Result<(), OverflyError>>,
    },
    Locate {
        hwnd: isize,
        index: usize,
        reply: mpsc::Sender<Result<WindowRect, OverflyError>>,
    },
    InspectPoint {
        x: i32,
        y: i32,
        reply: mpsc::Sender<Result<PointElementInfo, OverflyError>>,
    },
}

static UIA_TX: Lazy<mpsc::Sender<UiaCommand>> = Lazy::new(spawn_uia_worker);
static PREV_TREES: Lazy<Mutex<HashMap<isize, Vec<String>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

#[cfg(windows)]
fn control_type_name(id: UIA_CONTROLTYPE_ID) -> &'static str {
    match id.0 {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        _ => "Control",
    }
}

fn spawn_uia_worker() -> mpsc::Sender<UiaCommand> {
    let (tx, rx) = mpsc::channel::<UiaCommand>();
    std::thread::Builder::new()
        .name("overfly-uia-worker".into())
        .spawn(move || {
            #[cfg(windows)]
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let automation: Result<IUIAutomation, _> =
                    CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                        .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER));
                let Ok(uia) = automation else {
                    for cmd in rx {
                        let err = OverflyError::Win32("Failed to initialize Windows UI Automation".into());
                        match cmd {
                            UiaCommand::Inspect { reply, .. } => { let _ = reply.send(Err(err)); }
                            UiaCommand::Invoke { reply, .. } => { let _ = reply.send(Err(err)); }
                            UiaCommand::SetValue { reply, .. } => { let _ = reply.send(Err(err)); }
                            UiaCommand::Locate { reply, .. } => { let _ = reply.send(Err(err)); }
                            UiaCommand::InspectPoint { reply, .. } => { let _ = reply.send(Err(err)); }
                        }
                    }
                    return;
                };

                let mut cache: HashMap<isize, Vec<(IUIAutomationElement, WindowRect)>> = HashMap::new();

                for cmd in rx {
                    match cmd {
                        UiaCommand::Inspect {
                            hwnd,
                            win_rect,
                            max_elements,
                            disable_diff,
                            reply,
                        } => {
                            let res = inspect_impl(&uia, hwnd, win_rect, max_elements, disable_diff, &mut cache);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Invoke { hwnd, index, reply } => {
                            let res = invoke_impl(&cache, hwnd, index);
                            let _ = reply.send(res);
                        }
                        UiaCommand::SetValue { hwnd, index, value, reply } => {
                            let res = set_value_impl(&cache, hwnd, index, &value);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Locate { hwnd, index, reply } => {
                            let res = locate_impl(&cache, hwnd, index);
                            let _ = reply.send(res);
                        }
                        UiaCommand::InspectPoint { x, y, reply } => {
                            let res = inspect_point_impl(&uia, x, y);
                            let _ = reply.send(res);
                        }
                    }
                }
            }
            #[cfg(not(windows))]
            {
                for cmd in rx {
                    let err = OverflyError::Win32("UIA only available on Windows".into());
                    match cmd {
                        UiaCommand::Inspect { reply, .. } => { let _ = reply.send(Err(err)); }
                        UiaCommand::Invoke { reply, .. } => { let _ = reply.send(Err(err)); }
                        UiaCommand::SetValue { reply, .. } => { let _ = reply.send(Err(err)); }
                        UiaCommand::Locate { reply, .. } => { let _ = reply.send(Err(err)); }
                        UiaCommand::InspectPoint { reply, .. } => { let _ = reply.send(Err(err)); }
                    }
                }
            }
        })
        .expect("failed to spawn UIA worker");
    tx
}

/// Wakes up lazy Chromium/Electron UI Automation trees (`Antigravity.exe`, Chrome, Edge,
/// VS Code, Discord, Spotify) by sending `WM_GETOBJECT(OBJID_CLIENT)` to the top-level
/// window and up to 16 child render host windows (`Chrome_RenderWidgetHostHWND`).
#[cfg(windows)]
unsafe fn wake_chromium_accessibility(hwnd: HWND) {
    const OBJID_CLIENT_LPARAM: LPARAM = LPARAM(-4isize);
    let _ = SendMessageTimeoutW(
        hwnd,
        WM_GETOBJECT,
        WPARAM(0),
        OBJID_CLIENT_LPARAM,
        SMTO_ABORTIFHUNG,
        90,
        None,
    );

    unsafe extern "system" fn child_cb(child: HWND, lparam: LPARAM) -> BOOL {
        let count = &mut *(lparam.0 as *mut usize);
        if *count >= 16 {
            return BOOL(0);
        }
        *count += 1;
        let _ = SendMessageTimeoutW(
            child,
            WM_GETOBJECT,
            WPARAM(0),
            LPARAM(-4isize),
            SMTO_ABORTIFHUNG,
            40,
            None,
        );
        BOOL(1)
    }

    let mut poked = 0usize;
    let _ = EnumChildWindows(hwnd, Some(child_cb), LPARAM(&mut poked as *mut usize as isize));
}

#[cfg(windows)]
unsafe fn inspect_impl(
    uia: &IUIAutomation,
    hwnd_raw: isize,
    win_rect: WindowRect,
    max_elements: usize,
    disable_diff: bool,
    cache: &mut HashMap<isize, Vec<(IUIAutomationElement, WindowRect)>>,
) -> Result<UiTreeSnapshot, OverflyError> {
    let started = Instant::now();
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    let root = uia
        .ElementFromHandle(hwnd)
        .map_err(|e| OverflyError::Win32(format!("UIA ElementFromHandle failed: {e}")))?;
    let cond = uia
        .ControlViewCondition()
        .map_err(|e| OverflyError::Win32(format!("UIA ControlViewCondition failed: {e}")))?;
    let walker = uia
        .CreateTreeWalker(&cond)
        .map_err(|e| OverflyError::Win32(format!("UIA CreateTreeWalker failed: {e}")))?;

    let mut elements = Vec::new();
    let mut cached_handles = Vec::new();
    let mut lines = Vec::new();
    let mut focused_line = None;
    let limit = max_elements.clamp(20, 300);
    let deadline = started + std::time::Duration::from_millis(380);
    let mut visited = 0usize;

    walk_uia(
        &walker,
        &root,
        0,
        20,
        limit,
        deadline,
        &mut visited,
        win_rect,
        &mut elements,
        &mut cached_handles,
        &mut lines,
        &mut focused_line,
    );

    // If a Chromium/Electron window returned a sparse shell (<= 5 elements), wake its lazy
    // accessibility provider via WM_GETOBJECT(OBJID_CLIENT) and walk once more.
    if elements.len() <= 5 {
        wake_chromium_accessibility(hwnd);
        std::thread::sleep(std::time::Duration::from_millis(75));
        elements.clear();
        cached_handles.clear();
        lines.clear();
        focused_line = None;
        let retry_deadline = Instant::now() + std::time::Duration::from_millis(350);
        let mut retry_visited = 0usize;
        if let Ok(fresh_root) = uia.ElementFromHandle(hwnd) {
            walk_uia(
                &walker,
                &fresh_root,
                0,
                20,
                limit,
                retry_deadline,
                &mut retry_visited,
                win_rect,
                &mut elements,
                &mut cached_handles,
                &mut lines,
                &mut focused_line,
            );
        }
    }

    cache.insert(hwnd_raw, cached_handles);

    let diff_summary = if disable_diff {
        PREV_TREES.lock().insert(hwnd_raw, lines.clone());
        None
    } else {
        let mut prev_map = PREV_TREES.lock();
        let diff = prev_map.get(&hwnd_raw).map(|prev| compute_tree_diff(prev, &lines));
        prev_map.insert(hwnd_raw, lines.clone());
        diff
    };

    Ok(UiTreeSnapshot {
        hwnd: hwnd_raw,
        elements,
        formatted_tree: lines.join("\n"),
        diff_summary,
        focused_element: focused_line,
        capture_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
unsafe fn walk_uia(
    walker: &IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    depth: usize,
    max_depth: usize,
    limit: usize,
    deadline: Instant,
    visited: &mut usize,
    win_rect: WindowRect,
    elements: &mut Vec<UiElement>,
    cached: &mut Vec<(IUIAutomationElement, WindowRect)>,
    lines: &mut Vec<String>,
    focused_line: &mut Option<String>,
) {
    if depth > max_depth || elements.len() >= limit || *visited >= 1200 {
        return;
    }
    *visited += 1;
    if (*visited & 0x1F) == 0 && Instant::now() >= deadline {
        return;
    }

    let offscreen = el.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
    if !offscreen {
        let ctrl_id = el.CurrentControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        let ctrl_type = control_type_name(ctrl_id);
        let name = el
            .CurrentName()
            .map(|b| b.to_string())
            .unwrap_or_default()
            .replace(['\r', '\n'], " ");
        let auto_id = el
            .CurrentAutomationId()
            .ok()
            .map(|b| b.to_string())
            .filter(|s| !s.trim().is_empty());
        let is_enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
        let is_focused = el
            .CurrentHasKeyboardFocus()
            .map(|b| b.as_bool())
            .unwrap_or(false);

        let mut actions = Vec::new();
        let mut value = None;
        if let Ok(vp) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            actions.push("SetValue".to_string());
            if let Ok(v) = vp.CurrentValue() {
                let s = v.to_string();
                if !s.is_empty() {
                    value = Some(truncate(&s, 100));
                }
            }
        }
        if el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).is_ok() {
            actions.push("Invoke".to_string());
        }
        if el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).is_ok() {
            actions.push("Toggle".to_string());
        }
        if el
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
            .is_ok()
        {
            actions.push("ExpandCollapse".to_string());
        }

        let is_container_noise = matches!(
            ctrl_type,
            "Pane" | "Group" | "Custom" | "Window" | "TitleBar" | "ToolBar" | "StatusBar" | "ScrollBar" | "Separator" | "Image"
        );
        let is_interactive = !actions.is_empty()
            || matches!(
                ctrl_type,
                "Button"
                    | "Edit"
                    | "Hyperlink"
                    | "MenuItem"
                    | "TabItem"
                    | "CheckBox"
                    | "RadioButton"
                    | "ComboBox"
                    | "ListItem"
                    | "TreeItem"
                    | "SplitButton"
                    | "Slider"
                    | "Document"
            );
        let is_interesting = is_interactive
            || is_focused
            || (!is_container_noise && !name.trim().is_empty())
            || (depth == 0 && !name.trim().is_empty());

        if is_interesting {
            if let Ok(br) = el.CurrentBoundingRectangle() {
                let w = (br.right - br.left).max(0);
                let h = (br.bottom - br.top).max(0);
                if w > 0 && h > 0 {
                    let index = elements.len();
                    let rect = WindowRect {
                        x: br.left,
                        y: br.top,
                        width: w,
                        height: h,
                    };
                    let center_x = br.left + w / 2;
                    let center_y = br.top + h / 2;
                    let rel_x = center_x - win_rect.x;
                    let rel_y = center_y - win_rect.y;

                    let short_name = truncate(name.trim(), 70);
                    let indent = "  ".repeat(depth.min(5));
                    let focus_tag = if is_focused { " *focused*" } else { "" };
                    let val_tag = value
                        .as_deref()
                        .map(|v| format!(" val={:?}", truncate(v, 40)))
                        .unwrap_or_default();
                    let line = format!(
                        "{indent}[{index}] {ctrl_type} {:?}{val_tag} @({rel_x},{rel_y}){focus_tag}",
                        short_name
                    );
                    if is_focused {
                        *focused_line = Some(line.trim().to_string());
                    }
                    lines.push(line);

                    elements.push(UiElement {
                        index,
                        control_type: ctrl_type.to_string(),
                        name: short_name,
                        value,
                        automation_id: auto_id,
                        rect,
                        rel_x,
                        rel_y,
                        is_enabled,
                        is_focused,
                        actions,
                    });
                    cached.push((el.clone(), rect));
                }
            }
        }
    }

    if let Ok(mut child) = walker.GetFirstChildElement(el) {
        loop {
            walk_uia(
                walker,
                &child,
                depth + 1,
                max_depth,
                limit,
                deadline,
                visited,
                win_rect,
                elements,
                cached,
                lines,
                focused_line,
            );
            if elements.len() >= limit || *visited >= 1200 || Instant::now() >= deadline {
                break;
            }
            match walker.GetNextSiblingElement(&child) {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }
}

#[cfg(windows)]
unsafe fn invoke_impl(
    cache: &HashMap<isize, Vec<(IUIAutomationElement, WindowRect)>>,
    hwnd: isize,
    index: usize,
) -> Result<(i32, i32, bool), OverflyError> {
    let list = cache
        .get(&hwnd)
        .ok_or_else(|| OverflyError::InvalidInput("No cached UI tree for this window; inspect first".into()))?;
    let (el, rect) = list
        .get(index)
        .ok_or_else(|| OverflyError::InvalidInput(format!("Element index {index} out of bounds")))?;
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;

    if let Ok(inv) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
        if inv.Invoke().is_ok() {
            return Ok((cx, cy, true));
        }
    }
    if let Ok(tog) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
        if tog.Toggle().is_ok() {
            return Ok((cx, cy, true));
        }
    }
    // Natively focus controls (Edit, Document, ComboBox, ListItem) via UIA before mouse click fallback
    let _ = el.SetFocus();
    Ok((cx, cy, false))
}

#[cfg(windows)]
unsafe fn set_value_impl(
    cache: &HashMap<isize, Vec<(IUIAutomationElement, WindowRect)>>,
    hwnd: isize,
    index: usize,
    value: &str,
) -> Result<(), OverflyError> {
    let list = cache
        .get(&hwnd)
        .ok_or_else(|| OverflyError::InvalidInput("No cached UI tree for this window; inspect first".into()))?;
    let (el, _) = list
        .get(index)
        .ok_or_else(|| OverflyError::InvalidInput(format!("Element index {index} out of bounds")))?;
    let vp = el
        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        .map_err(|_| OverflyError::InvalidInput(format!("Element {index} does not support ValuePattern")))?;
    vp.SetValue(&BSTR::from(value))
        .map_err(|e| OverflyError::Win32(format!("SetValue failed: {e}")))
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Normalizes a formatted UIA line into a stable structural signature by stripping the
/// transient `[index]` prefix and `@(x,y)` coordinates, so inserting one new element at the
/// top of a window does not explode the diff across every shifted sibling.
fn normalize_diff_signature(line: &str) -> String {
    let trimmed = line.trim();
    let without_idx = if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            rest[close + 1..].trim_start()
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    // Strip ` @(x,y)` coordinate tag while preserving trailing `*focused*` marker
    if let Some(at_pos) = without_idx.rfind(" @(") {
        let after_at = &without_idx[at_pos + 3..];
        if let Some(paren_end) = after_at.find(')') {
            let suffix = &after_at[paren_end + 1..];
            return format!("{}{}", &without_idx[..at_pos], suffix);
        }
    }
    without_idx.to_string()
}

pub fn compute_tree_diff(prev: &[String], curr: &[String]) -> String {
    let mut prev_counts: HashMap<String, usize> = HashMap::new();
    for line in prev {
        *prev_counts.entry(normalize_diff_signature(line)).or_insert(0) += 1;
    }
    let mut curr_counts: HashMap<String, usize> = HashMap::new();
    for line in curr {
        *curr_counts.entry(normalize_diff_signature(line)).or_insert(0) += 1;
    }

    let mut out = Vec::new();
    let mut prev_remaining = curr_counts.clone();
    for line in prev {
        let sig = normalize_diff_signature(line);
        if let Some(c) = prev_remaining.get_mut(&sig) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        out.push(format!("- {}", line.trim()));
    }

    let mut curr_remaining = prev_counts;
    for line in curr {
        let sig = normalize_diff_signature(line);
        if let Some(c) = curr_remaining.get_mut(&sig) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        out.push(format!("+ {}", line.trim()));
    }

    if out.is_empty() {
        "No UI tree changes.".to_string()
    } else {
        out.join("\n")
    }
}

pub fn get_ui_tree(
    hwnd: isize,
    max_elements: usize,
    disable_diff: bool,
) -> Result<UiTreeSnapshot, OverflyError> {
    let info = assert_window_allowed(hwnd)?;
    let (reply_tx, reply_rx) = mpsc::channel();
    UIA_TX
        .send(UiaCommand::Inspect {
            hwnd,
            win_rect: info.rect,
            max_elements,
            disable_diff,
            reply: reply_tx,
        })
        .map_err(|_| OverflyError::Win32("UIA worker channel closed".into()))?;
    reply_rx
        .recv_timeout(std::time::Duration::from_secs(6))
        .map_err(|_| OverflyError::Win32("UIA inspection timed out".into()))?
}

/// Attempts direct UIA Invoke/Toggle; returns `(screen_x, screen_y, invoked_natively)`.
pub fn invoke_or_locate_element(hwnd: isize, index: usize) -> Result<(i32, i32, bool), OverflyError> {
    let _ = assert_window_allowed(hwnd)?;
    let (reply_tx, reply_rx) = mpsc::channel();
    UIA_TX
        .send(UiaCommand::Invoke {
            hwnd,
            index,
            reply: reply_tx,
        })
        .map_err(|_| OverflyError::Win32("UIA worker channel closed".into()))?;
    reply_rx
        .recv_timeout(std::time::Duration::from_secs(4))
        .map_err(|_| OverflyError::Win32("UIA invoke timed out".into()))?
}

#[cfg(windows)]
unsafe fn locate_impl(
    cache: &HashMap<isize, Vec<(IUIAutomationElement, WindowRect)>>,
    hwnd: isize,
    index: usize,
) -> Result<WindowRect, OverflyError> {
    let list = cache
        .get(&hwnd)
        .ok_or_else(|| OverflyError::InvalidInput("No cached UI tree for this window; inspect first".into()))?;
    let (el, cached_rect) = list
        .get(index)
        .ok_or_else(|| OverflyError::InvalidInput(format!("Element index {index} out of bounds")))?;
    if let Ok(br) = el.CurrentBoundingRectangle() {
        let w = (br.right - br.left).max(0);
        let h = (br.bottom - br.top).max(0);
        if w > 0 && h > 0 {
            return Ok(WindowRect {
                x: br.left,
                y: br.top,
                width: w,
                height: h,
            });
        }
    }
    Ok(*cached_rect)
}

#[cfg(windows)]
unsafe fn inspect_point_impl(
    uia: &IUIAutomation,
    x: i32,
    y: i32,
) -> Result<PointElementInfo, OverflyError> {
    let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();
    let win_info = check_point_accessible(None, x, y)?;
    let el = uia
        .ElementFromPoint(POINT { x, y })
        .map_err(|e| OverflyError::Win32(format!("UIA ElementFromPoint({x},{y}) failed: {e}")))?;
    let ctrl_id = el.CurrentControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
    let control_type = control_type_name(ctrl_id).to_string();
    let name = el
        .CurrentName()
        .map(|b| b.to_string())
        .unwrap_or_default()
        .replace(['\r', '\n'], " ");
    let automation_id = el
        .CurrentAutomationId()
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.trim().is_empty());
    let rect = el
        .CurrentBoundingRectangle()
        .map(|br| WindowRect {
            x: br.left,
            y: br.top,
            width: (br.right - br.left).max(1),
            height: (br.bottom - br.top).max(1),
        })
        .unwrap_or(WindowRect {
            x,
            y,
            width: 1,
            height: 1,
        });
    Ok(PointElementInfo {
        control_type,
        name: truncate(name.trim(), 90),
        automation_id,
        rect,
        hwnd: win_info.as_ref().map(|w| w.hwnd).unwrap_or(0),
        exe_name: win_info.as_ref().map(|w| w.exe_name.clone()).unwrap_or_default(),
        window_title: win_info.as_ref().map(|w| w.title.clone()).unwrap_or_default(),
        blocked_reason: win_info.and_then(|w| w.blocked_reason),
    })
}

pub fn locate_cached_element(hwnd: isize, index: usize) -> Result<WindowRect, OverflyError> {
    let _ = assert_window_allowed(hwnd)?;
    let (reply_tx, reply_rx) = mpsc::channel();
    UIA_TX
        .send(UiaCommand::Locate {
            hwnd,
            index,
            reply: reply_tx,
        })
        .map_err(|_| OverflyError::Win32("UIA worker channel closed".into()))?;
    reply_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .map_err(|_| OverflyError::Win32("UIA locate timed out".into()))?
}

/// Inspects the real Windows accessibility control directly beneath screen point `(x, y)`
/// so pre-click safety checks can catch destructive buttons even on raw coordinate clicks.
pub fn inspect_point_element(x: i32, y: i32) -> Result<PointElementInfo, OverflyError> {
    let (reply_tx, reply_rx) = mpsc::channel();
    UIA_TX
        .send(UiaCommand::InspectPoint {
            x,
            y,
            reply: reply_tx,
        })
        .map_err(|_| OverflyError::Win32("UIA worker channel closed".into()))?;
    reply_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| OverflyError::Win32("UIA inspect_point timed out".into()))?
}

pub fn set_element_value(hwnd: isize, index: usize, value: String) -> Result<(), OverflyError> {
    let _ = assert_window_allowed(hwnd)?;
    let (reply_tx, reply_rx) = mpsc::channel();
    UIA_TX
        .send(UiaCommand::SetValue {
            hwnd,
            index,
            value,
            reply: reply_tx,
        })
        .map_err(|_| OverflyError::Win32("UIA worker channel closed".into()))?;
    reply_rx
        .recv_timeout(std::time::Duration::from_secs(4))
        .map_err(|_| OverflyError::Win32("UIA set_value timed out".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_clean_tree_diff() {
        let a = vec!["[0] Button \"Save\"".into(), "[1] Text \"Draft\"".into()];
        let b = vec!["[0] Button \"Save\"".into(), "[1] Text \"Saved\"".into()];
        let diff = compute_tree_diff(&a, &b);
        assert!(diff.contains("- [1] Text \"Draft\""));
        assert!(diff.contains("+ [1] Text \"Saved\""));
        assert!(!diff.contains("Save\""));
    }

    #[test]
    fn structural_tree_diff_survives_index_shift() {
        let before = vec![
            "[0] Button \"File\" @(20,10)".into(),
            "[1] Button \"Edit\" @(60,10)".into(),
            "[2] Button \"Save\" @(100,10)".into(),
        ];
        // Insert one banner at [0], shifting all sibling indices and Y coords by +24px
        let after = vec![
            "[0] Text \"Update available\" @(200,12)".into(),
            "[1] Button \"File\" @(20,34)".into(),
            "[2] Button \"Edit\" @(60,34)".into(),
            "[3] Button \"Save\" @(100,34)".into(),
        ];
        let diff = compute_tree_diff(&before, &after);
        assert_eq!(diff.lines().count(), 1, "expected 1-line diff, got:\n{diff}");
        assert!(diff.contains("+ [0] Text \"Update available\""));
    }
}
