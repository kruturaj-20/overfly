//! Native Linux desktop automation backend (`grim`/`scrot`, `wmctrl`/`xdotool`, `xdg-open`, `wl-copy`/`xclip`).

use crate::win::{CapturedFrame, MouseButton, OverflyError, UiTreeSnapshot, WindowInfo, WindowRect};
use base64::Engine;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

pub fn list_windows() -> Result<Vec<WindowInfo>, OverflyError> {
    let out = Command::new("wmctrl")
        .args(["-lGp"])
        .output()
        .map_err(|e| OverflyError::Win32(format!("wmctrl unavailable on Linux: {e}")))?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut windows = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 8 {
            continue;
        }
        let hwnd = isize::from_str_radix(parts[0].trim_start_matches("0x"), 16).unwrap_or(0);
        let pid = parts[2].parse::<u32>().unwrap_or(0);
        let x = parts[3].parse::<i32>().unwrap_or(0);
        let y = parts[4].parse::<i32>().unwrap_or(0);
        let w = parts[5].parse::<i32>().unwrap_or(0);
        let h = parts[6].parse::<i32>().unwrap_or(0);
        let title = parts[8..].join(" ");
        if w <= 0 || h <= 0 || title.is_empty() {
            continue;
        }
        let exe_name = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "linux-app".into());
        windows.push(WindowInfo {
            hwnd,
            pid,
            exe_name,
            title,
            rect: WindowRect {
                x,
                y,
                width: w,
                height: h,
            },
            dpi: 96,
            is_minimized: false,
            is_foreground: false,
            blocked_reason: None,
        });
    }
    Ok(windows)
}

pub fn activate_window(hwnd: isize) -> Result<WindowInfo, OverflyError> {
    let _ = Command::new("xdotool")
        .args(["windowactivate", "--sync", &hwnd.to_string()])
        .status();
    let wins = list_windows().unwrap_or_default();
    wins.into_iter()
        .find(|w| w.hwnd == hwnd)
        .ok_or(OverflyError::InvalidWindow(hwnd))
}

pub fn open_url_with_browser(url: &str, browser: Option<&str>) -> Result<String, OverflyError> {
    if let Some(b) = browser {
        let exe = match b.trim().to_ascii_lowercase().as_str() {
            "chrome" | "google chrome" => Some("google-chrome"),
            "edge" | "msedge" | "microsoft edge" => Some("microsoft-edge"),
            "brave" => Some("brave-browser"),
            "firefox" => Some("firefox"),
            _ => None,
        };
        if let Some(cmd) = exe {
            if Command::new(cmd).arg(url).spawn().is_ok() {
                return Ok(format!("Opened {url} in {cmd}"));
            }
        }
    }
    Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map_err(|e| OverflyError::Win32(format!("xdg-open failed: {e}")))?;
    Ok(format!("Opened {url}"))
}

pub fn launch_app(name: &str) -> Result<String, OverflyError> {
    crate::win::safety::SafetyController::global().assert_can_act()?;
    let exe = crate::os::validate_linux_launch_app(name)?;
    let mut cmd = Command::new(&exe);
    if exe == "xdg-open" {
        cmd.arg(".");
    }
    cmd.spawn()
        .map_err(|e| OverflyError::Win32(format!("Linux launch '{exe}' failed: {e}")))?;
    Ok(format!("Launched {exe}"))
}

pub fn capture_desktop(max_width: u32, quality: u8) -> Result<CapturedFrame, OverflyError> {
    let started = Instant::now();
    let path = crate::os::unique_private_capture_path("overfly_linux_capture", "png")?;
    let _cleanup = crate::os::TempFileGuard(path.clone());
    let path_str = path.to_string_lossy().to_string();

    let captured = Command::new("grim")
        .arg(&path_str)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        || Command::new("scrot")
            .args(["-o", &path_str])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        || Command::new("import")
            .args(["-window", "root", &path_str])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

    if !captured {
        return Err(OverflyError::Win32(
            "No Linux screenshot tool found (install grim for Wayland or scrot for X11)".into(),
        ));
    }

    let bytes = std::fs::read(&path)
        .map_err(|e| OverflyError::Win32(format!("Read Linux capture failed: {e}")))?;
    drop(_cleanup);
    let img = image::load_from_memory(&bytes)
        .map_err(|e| OverflyError::Win32(format!("Decode capture failed: {e}")))?
        .to_rgb8();
    let (lw, lh) = (img.width() as i32, img.height() as i32);
    let scaled = if max_width > 0 && img.width() > max_width {
        let nh = ((img.height() as u64 * max_width as u64) / img.width() as u64).max(1) as u32;
        image::imageops::resize(&img, max_width, nh, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut out = Vec::new();
    let mut cur = std::io::Cursor::new(&mut out);
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cur, quality.clamp(35, 95));
    enc.encode(
        scaled.as_raw(),
        scaled.width(),
        scaled.height(),
        image::ExtendedColorType::Rgb8,
    )
    .map_err(|e| OverflyError::Win32(format!("JPEG encode failed: {e}")))?;
    let data_url = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&out)
    );
    Ok(CapturedFrame {
        id: format!("linux-{}", started.elapsed().as_nanos()),
        hwnd: None,
        data_url,
        width: scaled.width(),
        height: scaled.height(),
        origin_x: 0,
        origin_y: 0,
        logical_width: lw,
        logical_height: lh,
        capture_method: "Linux(grim/scrot)".into(),
        frame_hash: format!("{:016x}", out.len()),
        changed: true,
        capture_ms: started.elapsed().as_millis() as u64,
    })
}

pub fn click_point(x: i32, y: i32, button: MouseButton, count: u8) -> Result<(), OverflyError> {
    let btn = match button {
        MouseButton::Left => "1",
        MouseButton::Middle => "2",
        MouseButton::Right => "3",
    };
    let status = Command::new("xdotool")
        .args([
            "mousemove",
            &x.to_string(),
            &y.to_string(),
            "click",
            "--repeat",
            &count.max(1).to_string(),
            btn,
        ])
        .status()
        .map_err(|e| OverflyError::Win32(format!("xdotool click failed: {e}")))?;
    if !status.success() {
        return Err(OverflyError::Win32("xdotool exited with error".into()));
    }
    Ok(())
}

pub fn type_text(text: &str) -> Result<(), OverflyError> {
    Command::new("xdotool")
        .args(["type", "--delay", "6", "--clearmodifiers", "--", text])
        .status()
        .map_err(|e| OverflyError::Win32(format!("xdotool type failed: {e}")))?;
    Ok(())
}

pub fn paste_text(text: &str) -> Result<String, OverflyError> {
    let copied = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .spawn()
        .or_else(|_| {
            Command::new("xclip")
                .args(["-selection", "clipboard"])
                .stdin(Stdio::piped())
                .spawn()
        })
        .map_err(|e| OverflyError::Win32(format!("Linux clipboard tool unavailable: {e}")))?;
    let mut child = copied;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    let _ = Command::new("xdotool").args(["key", "ctrl+v"]).status();
    Ok(format!("Pasted {} chars via Linux clipboard", text.len()))
}

pub fn get_ui_tree(hwnd: isize) -> Result<UiTreeSnapshot, OverflyError> {
    let started = Instant::now();
    Ok(UiTreeSnapshot {
        hwnd,
        elements: Vec::new(),
        formatted_tree: String::new(),
        diff_summary: None,
        focused_element: None,
        capture_ms: started.elapsed().as_millis() as u64,
    })
}

pub fn screen_rect() -> WindowRect {
    WindowRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }
}
