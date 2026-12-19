use crate::win::dpi::{screen_to_virtual_absolute, virtual_screen_rect, PhysicalPixelsGuard};
use crate::win::safety::SafetyController;
use crate::win::{MouseButton, OverflyError};
use std::time::{Duration, Instant};

#[cfg(windows)]
use ::windows::Win32::Foundation::POINT;
#[cfg(windows)]
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::GetPhysicalCursorPos;

/// Signature stamped into `dwExtraInfo` on every synthetic SendInput event so our low-level
/// safety hooks distinguish Overfly's own actions from physical human takeover.
pub const OVERFLY_INPUT_MARKER: usize = 0x4F56_464C;

/// Inter-character pacing for `KEYEVENTF_UNICODE` bursts (prevents Win11 Notepad/UWP char drops).
const TEXT_CHAR_GAP: Duration = Duration::from_millis(15);

#[cfg(windows)]
fn make_mouse_event(dx: i32, dy: i32, data: u32, flags: ::windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OVERFLY_INPUT_MARKER,
            },
        },
    }
}

#[cfg(windows)]
fn make_key_event(vk: u16, scan: u16, flags: ::windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OVERFLY_INPUT_MARKER,
            },
        },
    }
}

/// Immediately releases any mouse buttons or modifier keys that might be held when
/// Escape or human takeover interrupts an in-flight action.
pub fn release_all_inputs() {
    #[cfg(windows)]
    unsafe {
        let releases = [
            make_mouse_event(0, 0, 0, MOUSEEVENTF_LEFTUP),
            make_mouse_event(0, 0, 0, MOUSEEVENTF_RIGHTUP),
            make_mouse_event(0, 0, 0, MOUSEEVENTF_MIDDLEUP),
            make_key_event(0xA2, 0, KEYEVENTF_KEYUP), // LCTRL
            make_key_event(0xA3, 0, KEYEVENTF_KEYUP), // RCTRL
            make_key_event(0xA0, 0, KEYEVENTF_KEYUP), // LSHIFT
            make_key_event(0xA1, 0, KEYEVENTF_KEYUP), // RSHIFT
            make_key_event(0xA4, 0, KEYEVENTF_KEYUP), // LALT
            make_key_event(0xA5, 0, KEYEVENTF_KEYUP), // RALT
        ];
        let _ = SendInput(&releases, std::mem::size_of::<INPUT>() as i32);
    }
}

/// RAII guard ensuring an active left-button drag is always released even on error or Escape abort.
struct DragReleaseGuard {
    active: bool,
}

impl DragReleaseGuard {
    fn new() -> Self {
        Self { active: true }
    }
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for DragReleaseGuard {
    fn drop(&mut self) {
        if self.active {
            #[cfg(windows)]
            unsafe {
                let up = make_mouse_event(0, 0, 0, MOUSEEVENTF_LEFTUP);
                SendInput(&[up], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }
}

#[cfg(windows)]
fn send_inputs(inputs: &[INPUT]) -> Result<(), OverflyError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(OverflyError::Win32(format!(
            "SendInput dispatched {sent}/{} events (target may be elevated/UIPI blocked)",
            inputs.len()
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn make_move_input(screen_x: i32, screen_y: i32) -> INPUT {
    let (nx, ny) = screen_to_virtual_absolute(screen_x, screen_y, virtual_screen_rect());
    make_mouse_event(
        nx,
        ny,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )
}

#[cfg(windows)]
fn get_physical_cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let _dpi = PhysicalPixelsGuard::enter();
        let mut pt = POINT::default();
        if GetPhysicalCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// Smooth 60 Hz ease-out quadratic cursor glide (90-210 ms) with per-tick safety checks so
/// the human can visually track where Overfly is moving and preempt mid-glide within <16 ms.
#[cfg(windows)]
fn glide_mouse_to(target_x: i32, target_y: i32) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    let Some((start_x, start_y)) = get_physical_cursor_pos() else {
        crate::win::overlay::set_cursor_beacon(target_x, target_y);
        return send_inputs(&[make_move_input(target_x, target_y)]);
    };
    let dx = (target_x - start_x) as f64;
    let dy = (target_y - start_y) as f64;
    let dist = dx.hypot(dy);
    if dist <= 4.0 {
        crate::win::overlay::set_cursor_beacon(target_x, target_y);
        return send_inputs(&[make_move_input(target_x, target_y)]);
    }

    let duration_ms = (90.0 + 0.18 * dist).clamp(90.0, 210.0);
    let total = Duration::from_millis(duration_ms.round() as u64);
    let tick = Duration::from_millis(16);
    let started = Instant::now();

    loop {
        SafetyController::global().assert_can_act()?;
        let elapsed = started.elapsed();
        if elapsed >= total {
            crate::win::overlay::set_cursor_beacon(target_x, target_y);
            send_inputs(&[make_move_input(target_x, target_y)])?;
            break;
        }
        let t = (elapsed.as_secs_f64() / total.as_secs_f64()).clamp(0.0, 1.0);
        // Ease-out quadratic: 1 - (1 - t)^2
        let eased = 1.0 - (1.0 - t) * (1.0 - t);
        let cx = (start_x as f64 + dx * eased).round() as i32;
        let cy = (start_y as f64 + dy * eased).round() as i32;
        crate::win::overlay::set_cursor_beacon(cx, cy);
        send_inputs(&[make_move_input(cx, cy)])?;
        std::thread::sleep(tick);
    }
    Ok(())
}

pub fn move_mouse(screen_x: i32, screen_y: i32) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    #[cfg(windows)]
    {
        glide_mouse_to(screen_x, screen_y)
    }
    #[cfg(not(windows))]
    {
        let _ = (screen_x, screen_y);
        Err(OverflyError::Win32(
            "Direct cursor move is only supported natively on Windows".into(),
        ))
    }
}

pub fn click_point(
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    click_count: u8,
) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    let count = click_count.clamp(1, 3);
    #[cfg(windows)]
    {
        let (down_flag, up_flag, ripple_rgb) = match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, (245, 158, 11)),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, (56, 189, 248)),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, (16, 185, 129)),
        };
        glide_mouse_to(screen_x, screen_y)?;
        std::thread::sleep(Duration::from_millis(14));
        for i in 0..count {
            SafetyController::global().assert_can_act()?;
            crate::win::overlay::trigger_click_ripple(screen_x, screen_y, ripple_rgb);
            let pair = [
                make_mouse_event(0, 0, 0, down_flag),
                make_mouse_event(0, 0, 0, up_flag),
            ];
            send_inputs(&pair)?;
            if i + 1 < count {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        crate::os::macos::click_point(screen_x, screen_y, button, count)
    }
    #[cfg(target_os = "linux")]
    {
        crate::os::linux::click_point(screen_x, screen_y, button, count)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (screen_x, screen_y, button, count);
        Err(OverflyError::Win32("Mouse click unsupported on this OS".into()))
    }
}

pub fn scroll_at(
    screen_x: i32,
    screen_y: i32,
    delta_x: i32,
    delta_y: i32,
) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    #[cfg(windows)]
    {
        glide_mouse_to(screen_x, screen_y)?;
        std::thread::sleep(Duration::from_millis(15));
        SafetyController::global().assert_can_act()?;
        let mut wheel_events = Vec::new();
        if delta_y != 0 {
            // Positive scrollY in Overfly API = scroll down; Windows WHEEL_DELTA negative = scroll down.
            wheel_events.push(make_mouse_event(0, 0, (-delta_y) as u32, MOUSEEVENTF_WHEEL));
        }
        if delta_x != 0 {
            wheel_events.push(make_mouse_event(0, 0, delta_x as u32, MOUSEEVENTF_HWHEEL));
        }
        send_inputs(&wheel_events)
    }
    #[cfg(not(windows))]
    {
        let _ = (screen_x, screen_y, delta_x, delta_y);
        Err(OverflyError::Win32(
            "Native scroll synthesis is currently Windows-only".into(),
        ))
    }
}

pub fn drag_points(
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    steps: u8,
) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    let steps = steps.clamp(2, 30);
    #[cfg(windows)]
    {
        glide_mouse_to(from_x, from_y)?;
        std::thread::sleep(Duration::from_millis(15));
        crate::win::overlay::trigger_click_ripple(from_x, from_y, (245, 158, 11));
        send_inputs(&[make_mouse_event(0, 0, 0, MOUSEEVENTF_LEFTDOWN)])?;
        let mut guard = DragReleaseGuard::new();

        for i in 1..=steps {
            SafetyController::global().assert_can_act()?;
            let t = i as f64 / steps as f64;
            let cx = (from_x as f64 + (to_x - from_x) as f64 * t).round() as i32;
            let cy = (from_y as f64 + (to_y - from_y) as f64 * t).round() as i32;
            crate::win::overlay::set_cursor_beacon(cx, cy);
            send_inputs(&[make_move_input(cx, cy)])?;
            std::thread::sleep(Duration::from_millis(12));
        }

        send_inputs(&[make_mouse_event(0, 0, 0, MOUSEEVENTF_LEFTUP)])?;
        crate::win::overlay::trigger_click_ripple(to_x, to_y, (56, 189, 248));
        guard.disarm();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (from_x, from_y, to_x, to_y, steps);
        Err(OverflyError::Win32(
            "Native drag synthesis is currently Windows-only".into(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypeKeyEvent {
    Vk(u16),
    Unicode(u16),
}

/// Converts text into a sequence of virtual-key (`VK_RETURN` for `\n`/`\r\n`, `VK_TAB` for `\t`)
/// and UTF-16 Unicode events so Win32 & Electron inputs never drop newlines or tabs.
pub(crate) fn build_type_key_events(text: &str) -> Vec<TypeKeyEvent> {
    let mut events = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    // Collapse CRLF into a single VK_RETURN emitted when '\n' is processed
                    continue;
                }
                events.push(TypeKeyEvent::Vk(0x0D));
            }
            '\n' => events.push(TypeKeyEvent::Vk(0x0D)),
            '\t' => events.push(TypeKeyEvent::Vk(0x09)),
            other => {
                let mut buf = [0u16; 2];
                for &code_unit in other.encode_utf16(&mut buf).iter() {
                    events.push(TypeKeyEvent::Unicode(code_unit));
                }
            }
        }
    }
    events
}

pub fn type_text(text: &str) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    #[cfg(windows)]
    {
        // Pace characters at 15 ms intervals so Win11 Notepad / UWP / Electron apps never drop
        // or duplicate characters, and dispatch \n as VK_RETURN and \t as VK_TAB.
        let events = build_type_key_events(text);
        for (idx, ev) in events.into_iter().enumerate() {
            SafetyController::global().assert_can_act()?;
            if idx > 0 {
                std::thread::sleep(TEXT_CHAR_GAP);
            }
            match ev {
                TypeKeyEvent::Vk(vk) => {
                    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
                    let pair = [
                        make_key_event(vk, scan, Default::default()),
                        make_key_event(vk, scan, KEYEVENTF_KEYUP),
                    ];
                    send_inputs(&pair)?;
                }
                TypeKeyEvent::Unicode(code_unit) => {
                    let pair = [
                        make_key_event(0, code_unit, KEYEVENTF_UNICODE),
                        make_key_event(0, code_unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                    ];
                    send_inputs(&pair)?;
                }
            }
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        crate::os::macos::type_text(text)
    }
    #[cfg(target_os = "linux")]
    {
        crate::os::linux::type_text(text)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = text;
        Err(OverflyError::Win32("Keyboard typing unsupported on this OS".into()))
    }
}

/// Maps X11 keysym-style and common Windows key names to Win32 Virtual-Key codes.
pub fn parse_vk(token: &str) -> Option<u16> {
    let t = token.trim();
    if t.len() == 1 {
        let ch = t.chars().next()?;
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase() as u16);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u16);
        }
    }
    match t.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "control_l" | "lctrl" => Some(0xA2),
        "control_r" | "rctrl" => Some(0xA3),
        "shift" | "shift_l" | "lshift" => Some(0xA0),
        "shift_r" | "rshift" => Some(0xA1),
        "alt" | "alt_l" | "lalt" => Some(0xA4),
        "alt_r" | "ralt" => Some(0xA5),
        "return" | "enter" | "numpad_enter" | "kp_enter" => Some(0x0D),
        "tab" => Some(0x09),
        "space" => Some(0x20),
        "escape" | "esc" => Some(0x1B),
        "backspace" | "back" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "page_up" | "prior" => Some(0x21),
        "pagedown" | "page_down" | "next" => Some(0x22),
        "up" | "arrowup" => Some(0x26),
        "down" | "arrowdown" => Some(0x28),
        "left" | "arrowleft" => Some(0x25),
        "right" | "arrowright" => Some(0x27),
        "capslock" | "caps_lock" | "caps" => Some(0x14),
        "printscreen" | "print_screen" | "prtsc" | "snapshot" => Some(0x2C),
        "period" | "." | "greater" => Some(0xBE),
        "comma" | "," | "less" => Some(0xBC),
        "slash" | "/" | "question" => Some(0xBF),
        "minus" | "-" => Some(0xBD),
        "equal" | "plus" | "=" | "+" => Some(0xBB),
        "semicolon" | ";" => Some(0xBA),
        "grave" | "backtick" | "`" | "tilde" | "~" => Some(0xC0),
        "[" | "bracketleft" | "lbracket" | "{" => Some(0xDB),
        "\\" | "backslash" | "bar" | "|" => Some(0xDC),
        "]" | "bracketright" | "rbracket" | "}" => Some(0xDD),
        "'" | "apostrophe" | "quote" | "quotedbl" | "\"" => Some(0xDE),
        "volume_mute" | "volumemute" | "mute" => Some(0xAD),
        "volume_down" | "volumedown" => Some(0xAE),
        "volume_up" | "volumeup" => Some(0xAF),
        "media_next" | "medianext" | "media_next_track" => Some(0xB0),
        "media_prev" | "mediaprev" | "media_previous" | "media_prev_track" => Some(0xB1),
        "media_stop" | "mediastop" => Some(0xB2),
        "media_play_pause" | "mediaplaypause" | "play_pause" | "playpause" => Some(0xB3),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        "kp_0" | "numpad_0" => Some(0x60),
        "kp_1" | "numpad_1" => Some(0x61),
        "kp_2" | "numpad_2" => Some(0x62),
        "kp_3" | "numpad_3" => Some(0x63),
        "kp_4" | "numpad_4" => Some(0x64),
        "kp_5" | "numpad_5" => Some(0x65),
        "kp_6" | "numpad_6" => Some(0x66),
        "kp_7" | "numpad_7" => Some(0x67),
        "kp_8" | "numpad_8" => Some(0x68),
        "kp_9" | "numpad_9" => Some(0x69),
        _ => None,
    }
}

/// Splits a shortcut chord like `"Ctrl++"`, `"+"`, or `"Ctrl+Shift+s"` cleanly without breaking
/// when the final key itself is the literal `+` key.
pub fn split_chord_tokens(chord: &str) -> Result<Vec<String>, OverflyError> {
    let trimmed = chord.trim();
    if trimmed.is_empty() {
        return Err(OverflyError::InvalidInput("Empty key chord".into()));
    }
    if trimmed == "+" {
        return Ok(vec!["+".to_string()]);
    }

    let mut tokens = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = trimmed.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '+' {
            let part = cur.trim();
            if part.is_empty() {
                if i + 1 == chars.len() {
                    tokens.push("+".to_string());
                    cur.clear();
                    continue;
                }
                return Err(OverflyError::InvalidInput(format!(
                    "Empty key token in chord '{chord}'"
                )));
            }
            tokens.push(part.to_string());
            cur.clear();
            if i + 1 == chars.len() {
                return Err(OverflyError::InvalidInput(format!(
                    "Trailing '+' with missing key token in chord '{chord}'"
                )));
            }
        } else {
            cur.push(ch);
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        tokens.push(tail.to_string());
    }
    if tokens.is_empty() {
        return Err(OverflyError::InvalidInput("Empty key chord".into()));
    }
    Ok(tokens)
}

/// Parses a full key chord (including chords ending in `+` such as `"Ctrl++"` or `"+"`)
/// into Win32 Virtual-Key codes.
pub fn parse_chord_vks(chord: &str) -> Result<Vec<u16>, OverflyError> {
    let tokens = split_chord_tokens(chord)?;
    tokens
        .into_iter()
        .map(|tok| {
            parse_vk(&tok)
                .ok_or_else(|| OverflyError::InvalidInput(format!("Unknown key token '{tok}'")))
        })
        .collect()
}

/// Virtual keys requiring `KEYEVENTF_EXTENDEDKEY` so navigation & right-hand modifiers
/// work reliably in Win32, Electron, RDP, and DirectInput targets.
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Left, Up, Right, Down
        | 0x2C      // PrintScreen / Snapshot
        | 0x2D      // Insert
        | 0x2E      // Delete
        | 0x6F      // Numpad Divide
        | 0xA3      // RControl
        | 0xA5      // RAlt
    )
}

pub fn press_key_chord(chord: &str) -> Result<(), OverflyError> {
    SafetyController::global().assert_can_act()?;
    SafetyController::check_keysym_allowed(chord)?;

    let vks = parse_chord_vks(chord)?;

    #[cfg(windows)]
    {
        let mut inputs = Vec::with_capacity(vks.len() * 2);
        for &vk in &vks {
            let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
            let flags = if is_extended_vk(vk) {
                KEYEVENTF_EXTENDEDKEY
            } else {
                Default::default()
            };
            inputs.push(make_key_event(vk, scan, flags));
        }
        for &vk in vks.iter().rev() {
            let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
            let mut flags = KEYEVENTF_KEYUP;
            if is_extended_vk(vk) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            inputs.push(make_key_event(vk, scan, flags));
        }
        send_inputs(&inputs)
    }
    #[cfg(not(windows))]
    {
        Err(OverflyError::Win32(
            "Key-chord synthesis is currently Windows-only".into(),
        ))
    }
}

pub fn paste_text(text: &str) -> Result<(), OverflyError> {
    let _ = crate::win::clipboard::paste_rich(text, "text")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_x11_and_windows_keysyms() {
        assert_eq!(parse_vk("Control_L"), Some(0xA2));
        assert_eq!(parse_vk("Return"), Some(0x0D));
        assert_eq!(parse_vk("KP_5"), Some(0x65));
        assert_eq!(parse_vk("s"), Some(b'S' as u16));
        assert_eq!(parse_vk("ArrowDown"), Some(0x28));
    }

    #[test]
    fn parses_plus_chords_and_everyday_punctuation_and_media_keys() {
        // Plus chords ending in '+' and standalone '+'
        assert_eq!(parse_chord_vks("Ctrl++").unwrap(), vec![0xA2, 0xBB]);
        assert_eq!(parse_chord_vks("+").unwrap(), vec![0xBB]);
        assert_eq!(parse_chord_vks("Ctrl+Shift++").unwrap(), vec![0xA2, 0xA0, 0xBB]);
        assert_eq!(parse_chord_vks("Ctrl + +").unwrap(), vec![0xA2, 0xBB]);
        assert!(parse_chord_vks("").is_err());
        assert!(parse_chord_vks("Ctrl+").is_err());
        assert!(parse_chord_vks("++").is_err());

        // Backtick / grave, brackets, backslash, quote
        assert_eq!(parse_vk("grave"), Some(0xC0));
        assert_eq!(parse_vk("backtick"), Some(0xC0));
        assert_eq!(parse_vk("`"), Some(0xC0));
        assert_eq!(parse_chord_vks("Ctrl+`").unwrap(), vec![0xA2, 0xC0]);
        assert_eq!(parse_vk("["), Some(0xDB));
        assert_eq!(parse_vk("]"), Some(0xDD));
        assert_eq!(parse_vk("\\"), Some(0xDC));
        assert_eq!(parse_vk("'"), Some(0xDE));

        // CapsLock, PrintScreen, Volume & Media keys
        assert_eq!(parse_vk("capslock"), Some(0x14));
        assert_eq!(parse_vk("printscreen"), Some(0x2C));
        assert_eq!(parse_vk("volume_up"), Some(0xAF));
        assert_eq!(parse_vk("volume_down"), Some(0xAE));
        assert_eq!(parse_vk("volume_mute"), Some(0xAD));
        assert_eq!(parse_vk("media_play_pause"), Some(0xB3));
        assert_eq!(parse_vk("media_next"), Some(0xB0));
        assert_eq!(parse_vk("media_prev"), Some(0xB1));
    }

    #[test]
    fn type_text_maps_newlines_and_tabs_to_virtual_keys() {
        let events = build_type_key_events("a\nb\tc\r\nd");
        assert_eq!(
            events,
            vec![
                TypeKeyEvent::Unicode(b'a' as u16),
                TypeKeyEvent::Vk(0x0D),
                TypeKeyEvent::Unicode(b'b' as u16),
                TypeKeyEvent::Vk(0x09),
                TypeKeyEvent::Unicode(b'c' as u16),
                TypeKeyEvent::Vk(0x0D),
                TypeKeyEvent::Unicode(b'd' as u16),
            ]
        );
    }

    #[test]
    fn identifies_extended_navigation_keys() {
        assert!(is_extended_vk(0x26)); // Up
        assert!(is_extended_vk(0x2C)); // PrintScreen
        assert!(is_extended_vk(0x2E)); // Delete
        assert!(is_extended_vk(0x24)); // Home
        assert!(is_extended_vk(0xA3)); // RControl
        assert!(!is_extended_vk(b'A' as u16));
        assert!(!is_extended_vk(0x0D)); // Return
    }
}
