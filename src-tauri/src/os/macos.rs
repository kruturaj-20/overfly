//! Native macOS desktop automation backend (`screencapture`, JXA `System Events`, `open`, `pbcopy`).

use crate::win::{CapturedFrame, MouseButton, OverflyError, UiTreeSnapshot, WindowInfo, WindowRect};
use base64::Engine;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

fn run_osascript(script: &str, jxa: bool) -> Result<String, OverflyError> {
    let mut cmd = Command::new("osascript");
    if jxa {
        cmd.args(["-l", "JavaScript"]);
    }
    let out = cmd
        .args(["-e", script])
        .output()
        .map_err(|e| OverflyError::Win32(format!("osascript failed: {e}")))?;
    if !out.status.success() {
        return Err(OverflyError::Win32(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn list_windows() -> Result<Vec<WindowInfo>, OverflyError> {
    let jxa = r#"
      const se = Application('System Events');
      const procs = se.applicationProcesses.whose({ backgroundOnly: false })();
      const out = [];
      for (const p of procs) {
        try {
          const name = p.name();
          const pid = p.unixId();
          const front = p.frontmost();
          const wins = p.windows();
          for (let i = 0; i < wins.length; i++) {
            const w = wins[i];
            const pos = w.position();
            const sz = w.size();
            out.push({
              hwnd: pid * 1000 + i,
              pid,
              exe_name: name,
              title: w.name() || name,
              rect: { x: pos[0], y: pos[1], width: sz[0], height: sz[1] },
              dpi: 144,
              is_minimized: false,
              is_foreground: front && i === 0,
              blocked_reason: null
            });
          }
        } catch {}
      }
      JSON.stringify(out);
    "#;
    let raw = run_osascript(jxa, true)?;
    serde_json::from_str(&raw).map_err(|e| OverflyError::Win32(format!("Parse macOS windows: {e}")))
}

pub fn activate_window(hwnd: isize) -> Result<WindowInfo, OverflyError> {
    let wins = list_windows()?;
    let target = wins
        .into_iter()
        .find(|w| w.hwnd == hwnd)
        .ok_or(OverflyError::InvalidWindow(hwnd))?;
    let script = format!(
        "tell application \"System Events\" to set frontmost of (first process whose unix id is {}) to true",
        target.pid
    );
    let _ = run_osascript(&script, false);
    Ok(target)
}

pub fn open_url_with_browser(url: &str, browser: Option<&str>) -> Result<String, OverflyError> {
    let mut cmd = Command::new("open");
    if let Some(b) = browser {
        let app = match b.trim().to_ascii_lowercase().as_str() {
            "chrome" | "google chrome" => Some("Google Chrome"),
            "edge" | "msedge" | "microsoft edge" => Some("Microsoft Edge"),
            "brave" => Some("Brave Browser"),
            "firefox" => Some("Firefox"),
            "safari" => Some("Safari"),
            _ => None,
        };
        if let Some(app_name) = app {
            cmd.args(["-a", app_name]);
        }
    }
    cmd.arg(url)
        .spawn()
        .map_err(|e| OverflyError::Win32(format!("macOS open URL failed: {e}")))?;
    Ok(format!("Opened {url}"))
}

pub fn launch_app(name: &str) -> Result<String, OverflyError> {
    crate::win::safety::SafetyController::global().assert_can_act()?;
    let safe_name = crate::os::validate_macos_launch_app(name)?;
    Command::new("open")
        .args(["-a", &safe_name])
        .spawn()
        .map_err(|e| OverflyError::Win32(format!("macOS launch '{safe_name}' failed: {e}")))?;
    Ok(format!("Launched {safe_name}"))
}

pub fn capture_desktop(max_width: u32, quality: u8) -> Result<CapturedFrame, OverflyError> {
    let started = Instant::now();
    let path = crate::os::unique_private_capture_path("overfly_macos_capture", "jpg")?;
    let _cleanup = crate::os::TempFileGuard(path.clone());
    let status = Command::new("screencapture")
        .args(["-x", "-t", "jpg", &path.to_string_lossy()])
        .status()
        .map_err(|e| OverflyError::Win32(format!("screencapture failed: {e}")))?;
    if !status.success() {
        return Err(OverflyError::Win32("screencapture exited with error".into()));
    }
    let bytes = std::fs::read(&path)
        .map_err(|e| OverflyError::Win32(format!("Read macOS capture failed: {e}")))?;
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
        id: format!("macos-{}", started.elapsed().as_nanos()),
        hwnd: None,
        data_url,
        width: scaled.width(),
        height: scaled.height(),
        origin_x: 0,
        origin_y: 0,
        logical_width: lw,
        logical_height: lh,
        capture_method: "macOS(screencapture)".into(),
        frame_hash: format!("{:016x}", out.len()),
        changed: true,
        capture_ms: started.elapsed().as_millis() as u64,
    })
}

pub fn click_point(x: i32, y: i32, button: MouseButton, count: u8) -> Result<(), OverflyError> {
    let action = match (button, count) {
        (MouseButton::Right, _) => format!("rc:{x},{y}"),
        (_, 2) => format!("dc:{x},{y}"),
        _ => format!("c:{x},{y}"),
    };
    if Command::new("cliclick").arg(&action).status().map(|s| s.success()).unwrap_or(false) {
        return Ok(());
    }
    let jxa = format!(
        "ObjC.import('CoreGraphics');\
         const pt = $.CGPointMake({x}, {y});\
         const down = $.CGEventCreateMouseEvent(null, $.kCGEventLeftMouseDown, pt, $.kCGMouseButtonLeft);\
         const up = $.CGEventCreateMouseEvent(null, $.kCGEventLeftMouseUp, pt, $.kCGMouseButtonLeft);\
         $.CGEventPost($.kCGHIDEventTap, down); $.CGEventPost($.kCGHIDEventTap, up);"
    );
    let _ = run_osascript(&jxa, true)?;
    Ok(())
}

pub fn type_text(text: &str) -> Result<(), OverflyError> {
    crate::win::safety::SafetyController::global().assert_can_act()?;
    let out = Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "tell application \"System Events\" to keystroke (item 1 of argv)",
            "-e",
            "end run",
            "--",
            text,
        ])
        .output()
        .map_err(|e| OverflyError::Win32(format!("osascript type_text failed: {e}")))?;
    if !out.status.success() {
        return Err(OverflyError::Win32(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

pub fn paste_text(text: &str) -> Result<String, OverflyError> {
    let prev = Command::new("pbpaste").output().ok().map(|o| o.stdout);
    let mut child = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| OverflyError::Win32(format!("pbcopy failed: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    let _ = run_osascript(
        "tell application \"System Events\" to keystroke \"v\" using command down",
        false,
    );
    std::thread::sleep(std::time::Duration::from_millis(80));
    if let Some(orig) = prev {
        if let Ok(mut c) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
            if let Some(mut s) = c.stdin.take() {
                let _ = s.write_all(&orig);
            }
            let _ = c.wait();
        }
    }
    Ok(format!("Pasted {} chars via macOS clipboard", text.len()))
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
        width: 1440,
        height: 900,
    }
}
