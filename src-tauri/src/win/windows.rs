use crate::win::dpi::window_dpi;
use crate::win::safety::SafetyController;
use crate::win::{OverflyError, WindowInfo, WindowRect};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

#[cfg(windows)]
use ::windows::core::{GUID, PWSTR};
#[cfg(windows)]
use ::windows::Win32::Foundation::{BOOL, CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
#[cfg(windows)]
use ::windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
#[cfg(windows)]
use ::windows::Win32::System::Com::CoTaskMemFree;
#[cfg(windows)]
use ::windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
#[cfg(windows)]
use ::windows::Win32::UI::Accessibility::{
    SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
};
#[cfg(windows)]
use ::windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Profile,
    SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, DispatchMessageW, EnumWindows, GetAncestor, GetClassNameW,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage,
    WindowFromPoint, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GWL_EXSTYLE, MSG, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

static LAST_EXTERNAL_HWND: AtomicIsize = AtomicIsize::new(0);
static FG_TRACKER_STARTED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
pub fn get_window_rect(hwnd: HWND) -> Option<WindowRect> {
    unsafe {
        let mut rect = RECT::default();
        let dwm_ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !dwm_ok && GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(WindowRect {
            x: rect.left,
            y: rect.top,
            width,
            height,
        })
    }
}

#[cfg(windows)]
pub fn process_exe_name(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("pid-{pid}");
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return format!("pid-{pid}");
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&full)
            .to_string()
    }
}

#[cfg(windows)]
pub fn window_info_for_hwnd(hwnd_raw: isize) -> Result<WindowInfo, OverflyError> {
    unsafe {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        if !IsWindow(hwnd).as_bool() {
            return Err(OverflyError::InvalidWindow(hwnd_raw));
        }
        let title = read_window_title(hwnd);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let exe_name = process_exe_name(pid);
        let rect = get_window_rect(hwnd).ok_or(OverflyError::InvalidWindow(hwnd_raw))?;
        let fg = GetForegroundWindow();
        let blocked_reason = SafetyController::global().blocked_reason_for_target(pid, &exe_name, &title);
        Ok(WindowInfo {
            hwnd: hwnd_raw,
            pid,
            exe_name,
            title,
            rect,
            dpi: window_dpi(hwnd_raw),
            is_minimized: IsIconic(hwnd).as_bool(),
            is_foreground: fg == hwnd,
            blocked_reason,
        })
    }
}

#[cfg(windows)]
unsafe fn read_window_title(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

#[cfg(windows)]
unsafe fn read_window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

#[cfg(windows)]
fn is_shell_pseudo_window(class_name: &str, exe_name: &str, title: &str) -> bool {
    let cls = class_name.to_ascii_lowercase();
    if matches!(
        cls.as_str(),
        "progman"
            | "workerw"
            | "shell_traywnd"
            | "shell_secondarytraywnd"
            | "notifyiconoverflowwindow"
            | "windows.ui.core.corewindow"
    ) {
        return true;
    }
    let exe = exe_name.to_ascii_lowercase();
    if matches!(
        exe.as_str(),
        "textinputhost.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
    ) {
        return true;
    }
    let t = title.trim().to_ascii_lowercase();
    matches!(
        t.as_str(),
        "program manager" | "windows input experience" | "microsoft text input application"
    )
}

pub fn list_windows() -> Result<Vec<WindowInfo>, OverflyError> {
    #[cfg(windows)]
    unsafe {
        let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();
        struct EnumCtx {
            fg: HWND,
            results: Vec<WindowInfo>,
        }
        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut EnumCtx);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
                return BOOL(1);
            }
            // Skip cloaked UWP background windows
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }
            let title = read_window_title(hwnd);
            if title.trim().is_empty() {
                return BOOL(1);
            }
            let Some(rect) = get_window_rect(hwnd) else {
                return BOOL(1);
            };
            if rect.width < 40 || rect.height < 40 {
                return BOOL(1);
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let exe_name = process_exe_name(pid);
            let class_name = read_window_class(hwnd);
            if is_shell_pseudo_window(&class_name, &exe_name, &title) {
                return BOOL(1);
            }
            let hwnd_raw = hwnd.0 as isize;
            let blocked_reason =
                SafetyController::global().blocked_reason_for_target(pid, &exe_name, &title);
            ctx.results.push(WindowInfo {
                hwnd: hwnd_raw,
                pid,
                exe_name,
                title,
                rect,
                dpi: window_dpi(hwnd_raw),
                is_minimized: IsIconic(hwnd).as_bool(),
                is_foreground: hwnd == ctx.fg,
                blocked_reason,
            });
            BOOL(1)
        }

        let mut ctx = EnumCtx {
            fg: GetForegroundWindow(),
            results: Vec::new(),
        };
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut EnumCtx as isize));
        Ok(ctx.results)
    }
    #[cfg(target_os = "macos")]
    {
        crate::os::macos::list_windows()
    }
    #[cfg(target_os = "linux")]
    {
        crate::os::linux::list_windows()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Ok(Vec::new())
    }
}

pub fn assert_window_allowed(hwnd_raw: isize) -> Result<WindowInfo, OverflyError> {
    #[cfg(windows)]
    {
        let info = window_info_for_hwnd(hwnd_raw)?;
        if let Some(reason) = info.blocked_reason {
            return Err(OverflyError::HardDenied(reason));
        }
        Ok(info)
    }
    #[cfg(not(windows))]
    {
        Err(OverflyError::InvalidWindow(hwnd_raw))
    }
}

pub fn activate_window(hwnd_raw: isize) -> Result<WindowInfo, OverflyError> {
    SafetyController::global().assert_can_act()?;
    let info = assert_window_allowed(hwnd_raw)?;
    #[cfg(windows)]
    unsafe {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        if GetForegroundWindow() == hwnd && !IsIconic(hwnd).as_bool() {
            return Ok(info);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() != hwnd {
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.0.is_null() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            if fg_tid != 0 && fg_tid != cur_tid {
                let attached = AttachThreadInput(cur_tid, fg_tid, true).as_bool();
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
                if attached {
                    let _ = AttachThreadInput(cur_tid, fg_tid, false);
                }
            }
        }
        // Give Windows DWM & the target app's input queue a brief settle window before SendInput
        std::thread::sleep(std::time::Duration::from_millis(45));
    }
    Ok(info)
}

#[cfg(windows)]
unsafe fn is_trackable_external_hwnd(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    if IsIconic(hwnd).as_bool() {
        return false;
    }
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
        return false;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    let exe_name = process_exe_name(pid);
    let title = read_window_title(hwnd);
    if title.trim().is_empty() {
        return false;
    }
    let class_name = read_window_class(hwnd);
    if is_shell_pseudo_window(&class_name, &exe_name, &title) {
        return false;
    }
    SafetyController::global()
        .blocked_reason_for_target(pid, &exe_name, &title)
        .is_none()
}

#[cfg(windows)]
unsafe extern "system" fn foreground_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if is_trackable_external_hwnd(hwnd) {
        LAST_EXTERNAL_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    }
}

/// Continuously tracks the user's real active external window via Win32 `EVENT_SYSTEM_FOREGROUND`.
/// Even after the user clicks Overfly's pill to type a prompt or hit Run, Overfly remembers the
/// exact target window with 100% precision instead of guessing from Z-order.
pub fn start_foreground_tracker() {
    if FG_TRACKER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    #[cfg(windows)]
    {
        // Seed immediately from current foreground window (if external)
        unsafe {
            let fg = GetForegroundWindow();
            if is_trackable_external_hwnd(fg) {
                LAST_EXTERNAL_HWND.store(fg.0 as isize, Ordering::SeqCst);
            }
        }
        std::thread::Builder::new()
            .name("overfly-fg-tracker".into())
            .spawn(|| unsafe {
                let hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(foreground_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if hook.0.is_null() {
                    return;
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWinEvent(hook);
            })
            .ok();
    }
}

/// Verifies via `WindowFromPoint` that a target screen coordinate is not occluded by Overfly,
/// a hard-denied security/terminal app, or a Windows shell overlay (Start Menu / Search / Lock).
pub fn check_point_accessible(
    expected_hwnd: Option<isize>,
    sx: i32,
    sy: i32,
) -> Result<Option<WindowInfo>, OverflyError> {
    #[cfg(windows)]
    unsafe {
        let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();
        let hit = WindowFromPoint(POINT { x: sx, y: sy });
        if hit.0.is_null() {
            return Ok(None);
        }
        let root = GetAncestor(hit, GA_ROOT);
        let check_hwnd = if !root.0.is_null() { root } else { hit };
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(check_hwnd, Some(&mut pid));
        let exe_name = process_exe_name(pid);
        let title = read_window_title(check_hwnd);
        let class_name = read_window_class(check_hwnd);

        if let Some(reason) =
            SafetyController::global().blocked_reason_for_target(pid, &exe_name, &title)
        {
            return Err(OverflyError::HardDenied(format!(
                "Point ({sx}, {sy}) is over blocked window '{exe_name}': {reason}"
            )));
        }

        if let Some(target) = expected_hwnd {
            let root_raw = check_hwnd.0 as isize;
            if root_raw != target {
                let mut expected_pid: u32 = 0;
                GetWindowThreadProcessId(
                    HWND(target as *mut core::ffi::c_void),
                    Some(&mut expected_pid),
                );
                // Allow same-process popups/menus (e.g. Chrome dropdowns), but block ANY other
                // app or Windows shell overlay physically covering the target point.
                if expected_pid == 0 || pid != expected_pid {
                    return Err(OverflyError::Win32(format!(
                        "Point ({sx}, {sy}) is occluded by '{exe_name}' (\"{title}\", {class_name}); bring target window to front or re-observe first"
                    )));
                }
            }
        }

        Ok(window_info_for_hwnd(check_hwnd.0 as isize).ok())
    }
    #[cfg(not(windows))]
    {
        let _ = (expected_hwnd, sx, sy);
        Ok(None)
    }
}

/// Returns the active user target window.
/// Priority:
/// 1. Actual foreground window if it is an external non-shell window.
/// 2. Last tracked `EVENT_SYSTEM_FOREGROUND` external window (so clicking Overfly's pill NEVER loses target!).
/// 3. Topmost visible, non-minimized, non-blocked window in Z-order.
pub fn get_foreground_window() -> Option<WindowInfo> {
    #[cfg(windows)]
    unsafe {
        let self_pid = std::process::id();
        let fg = GetForegroundWindow();
        if !fg.0.is_null() && is_trackable_external_hwnd(fg) {
            LAST_EXTERNAL_HWND.store(fg.0 as isize, Ordering::SeqCst);
            if let Ok(info) = window_info_for_hwnd(fg.0 as isize) {
                return Some(info);
            }
        }
        // Check continuously-tracked last external foreground window first
        let tracked = LAST_EXTERNAL_HWND.load(Ordering::SeqCst);
        if tracked != 0 {
            let th = HWND(tracked as *mut core::ffi::c_void);
            if is_trackable_external_hwnd(th) {
                if let Ok(info) = window_info_for_hwnd(tracked) {
                    return Some(info);
                }
            }
        }
        // Fallback: topmost real user window underneath in Z-order
        if let Ok(all) = list_windows() {
            if let Some(top) = all
                .into_iter()
                .find(|w| w.pid != self_pid && !w.is_minimized && w.blocked_reason.is_none())
            {
                return Some(top);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Restores focus back to the user's last active external desktop window right after they
/// submit a prompt from Overfly's floating pill (so keystrokes/clicks land cleanly on their app).
pub fn restore_last_external_foreground() -> Option<WindowInfo> {
    #[cfg(windows)]
    unsafe {
        let last = LAST_EXTERNAL_HWND.load(Ordering::SeqCst);
        if last != 0 {
            let hwnd = HWND(last as *mut core::ffi::c_void);
            if is_trackable_external_hwnd(hwnd) {
                if let Ok(info) = activate_window(last) {
                    return Some(info);
                }
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn open_url(raw_url: &str) -> Result<String, OverflyError> {
    open_url_with_browser(raw_url, None)
}

pub fn open_url_with_browser(raw_url: &str, browser: Option<&str>) -> Result<String, OverflyError> {
    SafetyController::global().assert_can_act()?;
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(OverflyError::InvalidInput("Invalid URL".into()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(OverflyError::HardDenied(
            "Only http:// and https:// URLs may be opened".into(),
        ));
    }

    #[cfg(target_os = "macos")]
    {
        return crate::os::macos::open_url_with_browser(trimmed, browser);
    }
    #[cfg(target_os = "linux")]
    {
        return crate::os::linux::open_url_with_browser(trimmed, browser);
    }

    #[cfg(windows)]
    {
        if let Some(b) = browser.map(|s| s.trim().to_ascii_lowercase()) {
            let candidates: &[&str] = match b.as_str() {
                "chrome" | "google chrome" => &[
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
                    "chrome.exe",
                ],
                "edge" | "msedge" | "microsoft edge" => &[
                    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
                    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
                    "msedge.exe",
                ],
                "brave" => &[
                    r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
                    "brave.exe",
                ],
                "firefox" => &[
                    r"C:\Program Files\Mozilla Firefox\firefox.exe",
                    "firefox.exe",
                ],
                _ => &[],
            };
            for exe in candidates {
                if exe.contains('\\') && !std::path::Path::new(exe).exists() {
                    continue;
                }
                if Command::new(exe).arg(trimmed).spawn().is_ok() {
                    return Ok(format!("Opened {trimmed} in {b}"));
                }
            }
        }

        Command::new("explorer.exe")
            .arg(trimmed)
            .spawn()
            .map_err(|e| OverflyError::Win32(format!("Failed to open URL '{trimmed}': {e}")))?;
        Ok(format!("Opened {trimmed}"))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = browser;
        Err(OverflyError::Win32("Opening URLs unsupported on this OS".into()))
    }
}

pub fn launch_app(executable_or_name: &str) -> Result<String, OverflyError> {
    #[cfg(windows)]
    {
        crate::win::apps::launch_smart(executable_or_name)
    }
    #[cfg(target_os = "macos")]
    {
        crate::os::macos::launch_app(executable_or_name)
    }
    #[cfg(target_os = "linux")]
    {
        crate::os::linux::launch_app(executable_or_name)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = executable_or_name;
        Err(OverflyError::Win32("Launching apps unsupported on this OS".into()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Minimize,
    Maximize,
    Restore,
    SnapLeft,
    SnapRight,
    Close,
}

pub fn parse_window_action(raw: &str) -> Result<WindowAction, OverflyError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimize" => Ok(WindowAction::Minimize),
        "maximize" => Ok(WindowAction::Maximize),
        "restore" => Ok(WindowAction::Restore),
        "snap_left" | "snap-left" | "snap left" => Ok(WindowAction::SnapLeft),
        "snap_right" | "snap-right" | "snap right" => Ok(WindowAction::SnapRight),
        "close" => Ok(WindowAction::Close),
        other => Err(OverflyError::InvalidInput(format!(
            "Unsupported window_control action '{other}'. Allowed: minimize, maximize, restore, snap_left, snap_right, close"
        ))),
    }
}

pub fn is_destructive_window_action(action: WindowAction) -> bool {
    matches!(action, WindowAction::Close)
}

/// Computes the exact half-monitor target rectangle for `snap_left` or `snap_right` within a
/// monitor's taskbar-excluded `work_area` (supports negative multi-monitor coordinates and odd widths).
pub fn compute_snap_rect(
    work_area: WindowRect,
    action: WindowAction,
) -> Result<WindowRect, OverflyError> {
    if work_area.width < 2 || work_area.height < 1 {
        return Err(OverflyError::InvalidInput(
            "Monitor work area dimensions are too small to snap".into(),
        ));
    }
    let left_w = work_area.width / 2;
    match action {
        WindowAction::SnapLeft => Ok(WindowRect {
            x: work_area.x,
            y: work_area.y,
            width: left_w,
            height: work_area.height,
        }),
        WindowAction::SnapRight => Ok(WindowRect {
            x: work_area.x + left_w,
            y: work_area.y,
            width: work_area.width - left_w,
            height: work_area.height,
        }),
        _ => Err(OverflyError::InvalidInput(
            "compute_snap_rect requires snap_left or snap_right".into(),
        )),
    }
}

/// Safely performs native Win32 window management (`minimize`, `maximize`, `restore`,
/// `snap_left`, `snap_right`, `close`) using `ShowWindow` / `SetWindowPos` / `PostMessageW(WM_CLOSE)`
/// without ever synthesizing blocked `Win` key chords.
pub fn window_control(hwnd_raw: isize, action_str: &str) -> Result<String, OverflyError> {
    let action = parse_window_action(action_str)?;
    if hwnd_raw == 0 {
        return Err(OverflyError::InvalidWindow(hwnd_raw));
    }
    SafetyController::global().assert_can_act()?;
    let info = assert_window_allowed(hwnd_raw)?;

    #[cfg(windows)]
    unsafe {
        let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        match action {
            WindowAction::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                Ok(format!("Minimized {} (\"{}\")", info.exe_name, info.title))
            }
            WindowAction::Maximize => {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                Ok(format!("Maximized {} (\"{}\")", info.exe_name, info.title))
            }
            WindowAction::Restore => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                Ok(format!("Restored {} (\"{}\")", info.exe_name, info.title))
            }
            WindowAction::SnapLeft | WindowAction::SnapRight => {
                if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let monitors = crate::win::dpi::enumerate_monitors();
                let cx = info.rect.x + info.rect.width / 2;
                let cy = info.rect.y + info.rect.height / 2;
                let work_area = crate::win::dpi::monitor_for_point(&monitors, cx, cy)
                    .or_else(|| monitors.first())
                    .map(|m| m.work_rect)
                    .unwrap_or_else(crate::win::dpi::primary_screen_rect);

                let target = compute_snap_rect(work_area, action)?;

                // Compensate for invisible Windows 10/11 DWM resize borders so snapped windows
                // sit flush with the monitor work-area edge.
                let (mut pad_l, mut pad_t, mut pad_r, mut pad_b) = (0i32, 0i32, 0i32, 0i32);
                let mut raw_r = RECT::default();
                let mut ext_r = RECT::default();
                if GetWindowRect(hwnd, &mut raw_r).is_ok()
                    && DwmGetWindowAttribute(
                        hwnd,
                        DWMWA_EXTENDED_FRAME_BOUNDS,
                        &mut ext_r as *mut RECT as *mut core::ffi::c_void,
                        std::mem::size_of::<RECT>() as u32,
                    )
                    .is_ok()
                {
                    pad_l = (ext_r.left - raw_r.left).clamp(0, 16);
                    pad_t = (ext_r.top - raw_r.top).clamp(0, 16);
                    pad_r = (raw_r.right - ext_r.right).clamp(0, 16);
                    pad_b = (raw_r.bottom - ext_r.bottom).clamp(0, 16);
                }

                SetWindowPos(
                    hwnd,
                    HWND::default(),
                    target.x - pad_l,
                    target.y - pad_t,
                    target.width + pad_l + pad_r,
                    target.height + pad_t + pad_b,
                    SWP_NOZORDER | SWP_SHOWWINDOW,
                )
                .map_err(|e| {
                    OverflyError::Win32(format!(
                        "SetWindowPos failed for hwnd {hwnd_raw}: {e}"
                    ))
                })?;

                let side = if matches!(action, WindowAction::SnapLeft) {
                    "left"
                } else {
                    "right"
                };
                Ok(format!(
                    "Snapped {} (\"{}\") to {side} half ({}x{} at {},{})",
                    info.exe_name, info.title, target.width, target.height, target.x, target.y
                ))
            }
            WindowAction::Close => {
                PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)).map_err(|e| {
                    OverflyError::Win32(format!(
                        "PostMessageW(WM_CLOSE) failed for hwnd {hwnd_raw}: {e}"
                    ))
                })?;
                Ok(format!("Sent WM_CLOSE to {} (\"{}\")", info.exe_name, info.title))
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = info;
        Err(OverflyError::Win32(
            "Native window_control is currently Windows-only".into(),
        ))
    }
}

#[cfg(windows)]
fn resolve_known_folder_path(folder_id: &GUID) -> Option<PathBuf> {
    unsafe {
        let pw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, HANDLE::default()).ok()?;
        let s = pw.to_string().ok();
        CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
        s.filter(|p| !p.trim().is_empty()).map(PathBuf::from)
    }
}

/// Strictly resolves only the 5 standard safe user folders (`desktop`, `downloads`,
/// `documents`, `pictures`, `home`), respecting Windows Known Folder redirection (e.g. OneDrive).
pub fn resolve_standard_user_folder(folder: &str) -> Result<(&'static str, PathBuf), OverflyError> {
    let norm = folder.trim().to_ascii_lowercase();
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| OverflyError::Win32("Could not determine user profile directory".into()))?;

    match norm.as_str() {
        "desktop" => {
            #[cfg(windows)]
            let p = resolve_known_folder_path(&FOLDERID_Desktop).unwrap_or_else(|| home.join("Desktop"));
            #[cfg(not(windows))]
            let p = home.join("Desktop");
            Ok(("Desktop", p))
        }
        "downloads" => {
            #[cfg(windows)]
            let p = resolve_known_folder_path(&FOLDERID_Downloads).unwrap_or_else(|| home.join("Downloads"));
            #[cfg(not(windows))]
            let p = home.join("Downloads");
            Ok(("Downloads", p))
        }
        "documents" => {
            #[cfg(windows)]
            let p = resolve_known_folder_path(&FOLDERID_Documents).unwrap_or_else(|| home.join("Documents"));
            #[cfg(not(windows))]
            let p = home.join("Documents");
            Ok(("Documents", p))
        }
        "pictures" => {
            #[cfg(windows)]
            let p = resolve_known_folder_path(&FOLDERID_Pictures).unwrap_or_else(|| home.join("Pictures"));
            #[cfg(not(windows))]
            let p = home.join("Pictures");
            Ok(("Pictures", p))
        }
        "home" => {
            #[cfg(windows)]
            let p = resolve_known_folder_path(&FOLDERID_Profile).unwrap_or(home);
            #[cfg(not(windows))]
            let p = home;
            Ok(("Home", p))
        }
        other => Err(OverflyError::InvalidInput(format!(
            "Unsupported folder '{other}'. Allowed standard user folders: desktop, downloads, documents, pictures, home"
        ))),
    }
}

/// Safely opens one of the 5 standard user folders (`desktop`, `downloads`, `documents`,
/// `pictures`, `home`) in Windows File Explorer (`explorer.exe`).
pub fn open_folder(folder: &str) -> Result<String, OverflyError> {
    let (label, path) = resolve_standard_user_folder(folder)?;
    SafetyController::global().assert_can_act()?;
    if !path.exists() {
        return Err(OverflyError::InvalidInput(format!(
            "User folder '{label}' does not exist at {}",
            path.display()
        )));
    }
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(&path)
            .spawn()
            .map_err(|e| {
                OverflyError::Win32(format!(
                    "Failed to open {label} folder ({}): {e}",
                    path.display()
                ))
            })?;
        Ok(format!("Opened {label} folder ({})", path.display()))
    }
    #[cfg(not(windows))]
    {
        Err(OverflyError::Win32(format!(
            "open_folder is currently Windows-only ({})",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_control_validates_actions_and_snap_geometry() {
        assert_eq!(parse_window_action("minimize").unwrap(), WindowAction::Minimize);
        assert_eq!(parse_window_action("MAXIMIZE").unwrap(), WindowAction::Maximize);
        assert_eq!(parse_window_action(" restore ").unwrap(), WindowAction::Restore);
        assert_eq!(parse_window_action("snap_left").unwrap(), WindowAction::SnapLeft);
        assert_eq!(parse_window_action("snap_right").unwrap(), WindowAction::SnapRight);
        assert_eq!(parse_window_action("close").unwrap(), WindowAction::Close);

        assert!(parse_window_action("kill").is_err());
        assert!(parse_window_action("terminate").is_err());
        assert!(parse_window_action("Win+Left").is_err());
        assert!(parse_window_action("").is_err());

        assert!(is_destructive_window_action(WindowAction::Close));
        assert!(!is_destructive_window_action(WindowAction::Minimize));
        assert!(!is_destructive_window_action(WindowAction::Maximize));
        assert!(!is_destructive_window_action(WindowAction::Restore));
        assert!(!is_destructive_window_action(WindowAction::SnapLeft));
        assert!(!is_destructive_window_action(WindowAction::SnapRight));

        // Rejects invalid actions and zero HWND before touching OS state
        assert!(window_control(12345, "kill").is_err());
        assert!(window_control(0, "minimize").is_err());

        // Snap geometry on primary 1920x1040 work area
        let primary = WindowRect { x: 0, y: 0, width: 1920, height: 1040 };
        let left = compute_snap_rect(primary, WindowAction::SnapLeft).unwrap();
        let right = compute_snap_rect(primary, WindowAction::SnapRight).unwrap();
        assert_eq!((left.x, left.y, left.width, left.height), (0, 0, 960, 1040));
        assert_eq!((right.x, right.y, right.width, right.height), (960, 0, 960, 1040));

        // Snap geometry on negative-origin odd-width secondary monitor (no gap or overlap)
        let secondary = WindowRect { x: -1920, y: 40, width: 1921, height: 1000 };
        let s_left = compute_snap_rect(secondary, WindowAction::SnapLeft).unwrap();
        let s_right = compute_snap_rect(secondary, WindowAction::SnapRight).unwrap();
        assert_eq!(s_left.x, -1920);
        assert_eq!(s_left.x + s_left.width, s_right.x);
        assert_eq!(s_left.width + s_right.width, 1921);
        assert_eq!(s_right.y, 40);
        assert_eq!(s_right.height, 1000);
    }

    #[test]
    fn resolves_only_standard_safe_user_folders() {
        for folder in ["desktop", "downloads", "documents", "pictures", "home"] {
            let (label, path) = resolve_standard_user_folder(folder)
                .unwrap_or_else(|e| panic!("Expected '{folder}' to resolve: {e}"));
            assert!(!label.is_empty());
            assert!(!path.as_os_str().is_empty());
        }

        // Arbitrary paths, traversal, and system folders must be rejected
        assert!(resolve_standard_user_folder(r"C:\Windows\System32").is_err());
        assert!(resolve_standard_user_folder("..").is_err());
        assert!(resolve_standard_user_folder("appdata").is_err());
        assert!(resolve_standard_user_folder("startup").is_err());
        assert!(resolve_standard_user_folder("").is_err());
    }
}
