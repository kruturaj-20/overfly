use crate::win::input::{release_all_inputs, OVERFLY_INPUT_MARKER};
use crate::win::{OverflyError, SafetyState};
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use ::windows::Win32::Foundation::{HANDLE, LPARAM, LRESULT, WPARAM};
#[cfg(windows)]
use ::windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
    DESKTOP_READOBJECTS, UOI_NAME,
};
#[cfg(windows)]
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_SPACE,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, GetWindowThreadProcessId, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WindowFromPoint, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_MOUSEMOVE, WM_SYSKEYDOWN,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyEvent {
    EmergencyStop,
    HumanTakeover,
    ReviewCancel,
    HotkeySummon,
    HotkeyVoice,
}

type SafetyCallback = Arc<dyn Fn(SafetyEvent) + Send + Sync>;

static GLOBAL_SAFETY: OnceCell<Arc<SafetyController>> = OnceCell::new();

#[cfg(test)]
pub(crate) static SAFETY_TEST_LOCK: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));

/// Developer terminal executables blocked by default unless explicitly opted in via Settings.
const TERMINAL_EXES: &[&str] = &[
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "windowsterminal.exe",
    "conhost.exe",
    "wt.exe",
    "bash.exe",
    "mintty.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
];

/// Permanently hard-denied executables (password managers, UAC, Lock Screen, elevation, registry).
const ALWAYS_HARD_DENY_EXES: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
    "dashlane.exe",
    "lastpass.exe",
    "sechealthui.exe",
    "consent.exe",
    "credentialuibroker.exe",
    "lockapp.exe",
    "logonui.exe",
    "runas.exe",
    "taskmgr.exe",
    "regedit.exe",
    "mmc.exe",
    "perfmon.exe",
];

const BLOCKED_WIN_KEYS: &[&str] = &[
    "win",
    "windows",
    "lwin",
    "rwin",
    "meta",
    "meta_l",
    "meta_r",
    "super",
    "super_l",
    "super_r",
    "os",
    "cmd",
    "command",
];

pub struct SafetyController {
    emergency_stopped: AtomicBool,
    human_paused: AtomicBool,
    turn_active: AtomicBool,
    session_active: AtomicBool,
    reviewing: AtomicBool,
    allow_terminals: AtomicBool,
    hooks_installed: AtomicBool,
    self_pid: u32,
    self_integrity_rid: u32,
    last_cursor_x: AtomicI32,
    last_cursor_y: AtomicI32,
    has_cursor_anchor: AtomicBool,
    turn_armed_ms: AtomicU64,
    last_escape_ms: AtomicU64,
    escape_down: AtomicBool,
    hotkey_space_down: AtomicBool,
    callback: Mutex<Option<SafetyCallback>>,
}

/// Queries the Windows Mandatory Integrity Level RID (`0x1000` Low, `0x2000` Medium,
/// `0x3000` High/Admin, `0x4000` System) for `pid` to detect UIPI elevation barriers.
#[cfg(windows)]
fn process_integrity_rid(pid: u32) -> Option<u32> {
    use ::windows::Win32::Foundation::{CloseHandle, HANDLE};
    use ::windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use ::windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return None;
    }
    unsafe {
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(proc_handle);
        if !opened || token.0.is_null() {
            return None;
        }

        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
        if needed == 0 || needed > 4096 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }

        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        if label.Label.Sid.0.is_null() {
            return None;
        }
        let count_ptr = GetSidSubAuthorityCount(label.Label.Sid);
        if count_ptr.is_null() || *count_ptr == 0 {
            return None;
        }
        let last_idx = (*count_ptr - 1) as u32;
        let rid_ptr = GetSidSubAuthority(label.Label.Sid, last_idx);
        if rid_ptr.is_null() {
            None
        } else {
            Some(*rid_ptr)
        }
    }
}

#[cfg(not(windows))]
fn process_integrity_rid(_pid: u32) -> Option<u32> {
    None
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl SafetyController {
    pub fn global() -> Arc<Self> {
        GLOBAL_SAFETY
            .get_or_init(|| {
                Arc::new(Self {
                    emergency_stopped: AtomicBool::new(false),
                    human_paused: AtomicBool::new(false),
                    turn_active: AtomicBool::new(false),
                    session_active: AtomicBool::new(false),
                    reviewing: AtomicBool::new(false),
                    allow_terminals: AtomicBool::new(false),
                    hooks_installed: AtomicBool::new(false),
                    self_pid: std::process::id(),
                    self_integrity_rid: process_integrity_rid(std::process::id()).unwrap_or(0x2000),
                    last_cursor_x: AtomicI32::new(0),
                    last_cursor_y: AtomicI32::new(0),
                    has_cursor_anchor: AtomicBool::new(false),
                    turn_armed_ms: AtomicU64::new(0),
                    last_escape_ms: AtomicU64::new(0),
                    escape_down: AtomicBool::new(false),
                    hotkey_space_down: AtomicBool::new(false),
                    callback: Mutex::new(None),
                })
            })
            .clone()
    }

    pub fn set_callback(&self, cb: SafetyCallback) {
        *self.callback.lock() = Some(cb);
    }

    pub fn set_turn_active(&self, active: bool) {
        self.turn_active.store(active, Ordering::SeqCst);
        self.has_cursor_anchor.store(false, Ordering::SeqCst);
        if active {
            self.turn_armed_ms.store(now_epoch_ms(), Ordering::SeqCst);
            self.human_paused.store(false, Ordering::SeqCst);
        }
    }

    pub fn set_session_active(&self, active: bool) {
        self.session_active.store(active, Ordering::SeqCst);
    }

    pub fn is_session_active(&self) -> bool {
        self.session_active.load(Ordering::SeqCst)
    }

    pub fn set_reviewing(&self, active: bool) {
        self.reviewing.store(active, Ordering::SeqCst);
        self.has_cursor_anchor.store(false, Ordering::SeqCst);
    }

    pub fn set_allow_terminals(&self, allow: bool) {
        self.allow_terminals.store(allow, Ordering::SeqCst);
    }

    pub fn allow_terminals(&self) -> bool {
        self.allow_terminals.load(Ordering::SeqCst)
    }

    pub fn is_reviewing(&self) -> bool {
        self.reviewing.load(Ordering::SeqCst)
    }

    pub fn trigger_review_cancel(&self) {
        if self.reviewing.swap(false, Ordering::SeqCst) {
            if let Some(cb) = self.callback.lock().clone() {
                cb(SafetyEvent::ReviewCancel);
            }
        }
    }

    pub fn trigger_emergency_stop(&self) {
        let was = self.emergency_stopped.swap(true, Ordering::SeqCst);
        self.turn_active.store(false, Ordering::SeqCst);
        self.session_active.store(false, Ordering::SeqCst);
        release_all_inputs();
        if !was {
            if let Some(cb) = self.callback.lock().clone() {
                cb(SafetyEvent::EmergencyStop);
            }
        }
    }

    pub fn trigger_human_takeover(&self) {
        let was = self.human_paused.swap(true, Ordering::SeqCst);
        self.turn_active.store(false, Ordering::SeqCst);
        self.session_active.store(false, Ordering::SeqCst);
        release_all_inputs();
        if !was {
            if let Some(cb) = self.callback.lock().clone() {
                cb(SafetyEvent::HumanTakeover);
            }
        }
    }

    /// Pauses safety directly from the system tray without firing the physical Escape callback.
    pub fn pause_from_tray(&self) {
        self.human_paused.store(true, Ordering::SeqCst);
        self.turn_active.store(false, Ordering::SeqCst);
        self.session_active.store(false, Ordering::SeqCst);
        release_all_inputs();
    }

    pub fn emit_hotkey(&self, event: SafetyEvent) {
        if let Some(cb) = self.callback.lock().clone() {
            cb(event);
        }
    }

    pub fn reset(&self) {
        self.emergency_stopped.store(false, Ordering::SeqCst);
        self.human_paused.store(false, Ordering::SeqCst);
        self.has_cursor_anchor.store(false, Ordering::SeqCst);
    }

    pub fn is_stopped_or_paused(&self) -> bool {
        self.emergency_stopped.load(Ordering::SeqCst) || self.human_paused.load(Ordering::SeqCst)
    }

    pub fn assert_can_act(&self) -> Result<(), OverflyError> {
        if self.emergency_stopped.load(Ordering::SeqCst) {
            return Err(OverflyError::EmergencyStopped);
        }
        if self.human_paused.load(Ordering::SeqCst) {
            return Err(OverflyError::HumanTakeover);
        }
        check_desktop_unlocked()?;
        Ok(())
    }

    pub fn state(&self) -> SafetyState {
        SafetyState {
            emergency_stopped: self.emergency_stopped.load(Ordering::SeqCst),
            human_paused: self.human_paused.load(Ordering::SeqCst),
            turn_active: self.turn_active.load(Ordering::SeqCst),
            desktop_locked: check_desktop_unlocked().is_err(),
            hooks_installed: self.hooks_installed.load(Ordering::SeqCst),
            self_pid: self.self_pid,
        }
    }

    pub fn blocked_reason_for_target(&self, pid: u32, exe_name: &str, title: &str) -> Option<String> {
        if pid == self.self_pid {
            return Some("Cannot automate Overfly's own window".to_string());
        }
        let lower_exe = exe_name.trim().to_ascii_lowercase();
        if ALWAYS_HARD_DENY_EXES.iter().any(|b| *b == lower_exe) {
            return Some(format!("Process '{exe_name}' is hard-denied by native safety policy"));
        }
        if !self.allow_terminals.load(Ordering::SeqCst)
            && TERMINAL_EXES.iter().any(|b| *b == lower_exe)
        {
            return Some(format!(
                "Terminal '{exe_name}' is blocked by default — enable 'Allow developer terminals' in Settings to use CLI agents"
            ));
        }
        let lower_title = title.to_ascii_lowercase();
        if lower_title.contains("windows security") || lower_title.contains("user account control") {
            return Some("Windows Security / UAC dialogs are hard-denied".to_string());
        }
        if pid != 0 {
            if let Some(target_rid) = process_integrity_rid(pid) {
                if target_rid > self.self_integrity_rid {
                    return Some(format!(
                        "Process '{exe_name}' is running elevated (Administrator/UIPI blocks non-elevated input)"
                    ));
                }
            }
        }
        None
    }

    pub fn check_keysym_allowed(chord: &str) -> Result<(), OverflyError> {
        for part in chord.split('+') {
            let norm = part.trim().to_ascii_lowercase();
            if BLOCKED_WIN_KEYS.iter().any(|k| *k == norm) {
                return Err(OverflyError::HardDenied(format!(
                    "Windows/Meta key chord '{chord}' is blocked by native safety policy"
                )));
            }
        }
        Ok(())
    }

    pub fn start_hooks(self: &Arc<Self>) {
        if self.hooks_installed.swap(true, Ordering::SeqCst) {
            return;
        }
        #[cfg(windows)]
        {
            let controller = self.clone();
            std::thread::Builder::new()
                .name("overfly-safety-hooks".into())
                .spawn(move || unsafe {
                    let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_kb_proc), None, 0);
                    let ms_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), None, 0);
                    if kb_hook.is_err() && ms_hook.is_err() {
                        controller.hooks_installed.store(false, Ordering::SeqCst);
                        return;
                    }
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    if let Ok(h) = kb_hook {
                        let _ = UnhookWindowsHookEx(h);
                    }
                    if let Ok(h) = ms_hook {
                        let _ = UnhookWindowsHookEx(h);
                    }
                })
                .ok();
        }
    }
}

/// Checks via OpenInputDesktop that the user is on the unlocked "Default" desktop.
pub fn check_desktop_unlocked() -> Result<(), OverflyError> {
    #[cfg(windows)]
    unsafe {
        let hdesk = match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_READOBJECTS,
        ) {
            Ok(h) => h,
            Err(_) => {
                return Err(OverflyError::DesktopLocked(
                    "Unable to open active input desktop (likely locked or UAC secure desktop)"
                        .to_string(),
                ));
            }
        };
        let mut buf = [0u16; 128];
        let mut needed: u32 = 0;
        let ok = GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        );
        let _ = CloseDesktop(hdesk);
        if ok.is_err() {
            return Err(OverflyError::DesktopLocked(
                "Could not query active desktop name".to_string(),
            ));
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..len]);
        if !name.eq_ignore_ascii_case("Default") {
            return Err(OverflyError::DesktopLocked(format!(
                "Active desktop is '{name}', not 'Default'"
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

#[cfg(windows)]
unsafe extern "system" fn low_level_kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let is_injected =
            (info.flags.0 & 0x10) != 0 || info.dwExtraInfo == OVERFLY_INPUT_MARKER;
        let is_down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
        const VK_ESCAPE: u32 = 0x1B;

        if !is_injected {
            if let Some(ctrl) = GLOBAL_SAFETY.get() {
                if info.vkCode == VK_SPACE.0 as u32 {
                    let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0
                        || (info.flags.0 & 0x20) != 0; // LLKHF_ALTDOWN
                    let ctrl_down = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let win_down = (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0;
                    let shift_down = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;

                    if alt_down && !ctrl_down && !win_down {
                        let was_down = ctrl.hotkey_space_down.swap(is_down, Ordering::SeqCst);
                        if is_down && !was_down {
                            let ev = if shift_down {
                                SafetyEvent::HotkeyVoice
                            } else {
                                SafetyEvent::HotkeySummon
                            };
                            ctrl.emit_hotkey(ev);
                        }
                        // Swallow Alt+Space so the target window's Windows system menu does not pop up
                        return LRESULT(1);
                    } else if !is_down {
                        ctrl.hotkey_space_down.store(false, Ordering::SeqCst);
                    }
                }

                if info.vkCode == VK_ESCAPE {
                    // Ignore OS key-repeat while Escape is held down
                    let was_down = ctrl.escape_down.swap(is_down, Ordering::SeqCst);
                    if is_down && !was_down {
                        let now = now_epoch_ms();
                        let prev = ctrl.last_escape_ms.swap(now, Ordering::SeqCst);
                        let is_double_escape = prev > 0 && now.saturating_sub(prev) <= 650;
                        if is_double_escape
                            || ctrl.turn_active.load(Ordering::Relaxed)
                            || ctrl.session_active.load(Ordering::Relaxed)
                        {
                            ctrl.trigger_emergency_stop();
                        } else if ctrl.reviewing.load(Ordering::Relaxed) {
                            ctrl.trigger_review_cancel();
                        }
                    }
                } else if is_down && ctrl.turn_active.load(Ordering::Relaxed) {
                    // Any physical non-Escape key immediately pauses Act Mode so human typing wins
                    ctrl.trigger_human_takeover();
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(windows)]
unsafe extern "system" fn low_level_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_MOUSEMOVE {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let is_injected = (info.flags & 0x01) != 0 || info.dwExtraInfo == OVERFLY_INPUT_MARKER;
        if let Some(ctrl) = GLOBAL_SAFETY.get() {
            let x = info.pt.x;
            let y = info.pt.y;
            let prev_x = ctrl.last_cursor_x.swap(x, Ordering::Relaxed);
            let prev_y = ctrl.last_cursor_y.swap(y, Ordering::Relaxed);
            let had_anchor = ctrl.has_cursor_anchor.swap(true, Ordering::SeqCst);

            // Track both synthetic and physical cursor positions so a tiny physical nudge
            // immediately after an AI SendInput move never falsely triggers HumanTakeover.
            // Also ignore cursor movement over Overfly's own HUD pill and a brief 300ms grace
            // right after arming so moving off the Run button never self-aborts.
            if !is_injected
                && had_anchor
                && ctrl.turn_active.load(Ordering::Relaxed)
                && !ctrl.reviewing.load(Ordering::Relaxed)
            {
                let armed_at = ctrl.turn_armed_ms.load(Ordering::Relaxed);
                let in_grace = now_epoch_ms().saturating_sub(armed_at) < 300;
                if !in_grace {
                    let mut over_self = false;
                    let under = WindowFromPoint(info.pt);
                    if !under.0.is_null() {
                        let mut pid: u32 = 0;
                        GetWindowThreadProcessId(under, Some(&mut pid));
                        over_self = pid == ctrl.self_pid;
                    }
                    if !over_self {
                        let dx = (x - prev_x).abs();
                        let dy = (y - prev_y).abs();
                        if dx > 25 || dy > 25 {
                            ctrl.trigger_human_takeover();
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_terminals_and_password_managers() {
        let ctrl = SafetyController::global();
        assert!(ctrl
            .blocked_reason_for_target(99999, "powershell.exe", "PowerShell")
            .is_some());
        assert!(ctrl
            .blocked_reason_for_target(99999, "1Password.exe", "1Password")
            .is_some());
        assert!(ctrl
            .blocked_reason_for_target(99999, "regedit.exe", "Registry Editor")
            .is_some());
        assert!(ctrl
            .blocked_reason_for_target(99999, "alacritty.exe", "Alacritty")
            .is_some());
        assert!(ctrl
            .blocked_reason_for_target(99999, "notepad.exe", "Untitled - Notepad")
            .is_none());
    }

    #[test]
    fn blocks_win_key_chords() {
        assert!(SafetyController::check_keysym_allowed("Win+r").is_err());
        assert!(SafetyController::check_keysym_allowed("Meta+Space").is_err());
        assert!(SafetyController::check_keysym_allowed("Control_L+Shift_L+s").is_ok());
    }
}
