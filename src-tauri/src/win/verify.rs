//! Adaptive post-action UI settling & <5 ms 3-signal local action verifier.
//! Checks: (1) foreground HWND change, (2) foreground window title change, and
//! (3) 160x160 click-ROI pixel patch hash change — giving deterministic local
//! confirmation at zero VLM cost.

use crate::win::dpi::{virtual_screen_rect, PhysicalPixelsGuard};
use crate::win::windows::get_foreground_window;
use crate::win::{ActionBaseline, ActionVerification};
use std::time::{Duration, Instant};

#[cfg(windows)]
use ::windows::Win32::Graphics::Dwm::DwmFlush;
#[cfg(windows)]
use ::windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    SRCCOPY,
};

const ROI_SIZE: i32 = 160;

fn fnv1a_64_strided(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes.iter().step_by(4) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Captures a tiny `160x160` screen patch centered on `(cx, cy)` and hashes it (<1.5 ms).
pub fn hash_screen_roi(cx: i32, cy: i32) -> u64 {
    #[cfg(windows)]
    unsafe {
        let _dpi = PhysicalPixelsGuard::enter();
        let screen = virtual_screen_rect();
        let half = ROI_SIZE / 2;
        let x0 = (cx - half).clamp(screen.x, (screen.x + screen.width - ROI_SIZE).max(screen.x));
        let y0 = (cy - half).clamp(screen.y, (screen.y + screen.height - ROI_SIZE).max(screen.y));
        let w = ROI_SIZE.min(screen.width).max(1);
        let h = ROI_SIZE.min(screen.height).max(1);

        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return 0;
        };
        if bits.is_null() {
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return 0;
        }

        let old = SelectObject(mem_dc, dib);
        let ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x0, y0, SRCCOPY | CAPTUREBLT).is_ok();
        let _ = GdiFlush();

        let hash = if ok {
            let slice = core::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            fnv1a_64_strided(slice)
        } else {
            0
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        hash
    }
    #[cfg(not(windows))]
    {
        let _ = (cx, cy);
        0
    }
}

/// Captures a fast (<2 ms) pre-action baseline for 3-signal local verification.
pub fn capture_action_baseline(roi_x: i32, roi_y: i32) -> ActionBaseline {
    let fg = get_foreground_window();
    ActionBaseline {
        hwnd: fg.as_ref().map(|w| w.hwnd).unwrap_or(0),
        title: fg.as_ref().map(|w| w.title.clone()).unwrap_or_default(),
        roi_x,
        roi_y,
        roi_hash: hash_screen_roi(roi_x, roi_y),
        focused_element: None,
    }
}

/// Adaptively waits for UI settling (`DwmFlush` + polling up to `max_wait_ms`) and verifies
/// whether the action caused a real OS/visual change using 3 zero-cost local signals:
/// foreground window switch, title change, or click-ROI pixel change.
pub fn settle_and_verify(baseline: &ActionBaseline, max_wait_ms: u64) -> ActionVerification {
    let started = Instant::now();
    let cap = Duration::from_millis(max_wait_ms.clamp(120, 1500));

    #[cfg(windows)]
    unsafe {
        let _ = DwmFlush();
    }
    std::thread::sleep(Duration::from_millis(65));

    let mut signals = Vec::new();
    let mut latest_title: Option<String> = None;

    loop {
        signals.clear();
        if let Some(fg) = get_foreground_window() {
            latest_title = Some(fg.title.clone());
            if baseline.hwnd != 0 && fg.hwnd != baseline.hwnd {
                signals.push(format!("focus_changed({})", fg.exe_name));
            } else if !baseline.title.is_empty() && fg.title != baseline.title {
                signals.push("title_changed".to_string());
            }
        }

        let curr_hash = hash_screen_roi(baseline.roi_x, baseline.roi_y);
        if baseline.roi_hash != 0 && curr_hash != 0 && curr_hash != baseline.roi_hash {
            signals.push("roi_pixels_changed".to_string());
        }

        if !signals.is_empty() {
            // Brief quiet tick so animations/transitions finish before follow-up capture
            std::thread::sleep(Duration::from_millis(55));
            return ActionVerification {
                verdict: "confirmed".to_string(),
                signals,
                settle_ms: started.elapsed().as_millis() as u64,
                active_window_title: latest_title,
            };
        }

        if started.elapsed() >= cap {
            return ActionVerification {
                verdict: "no_visible_change".to_string(),
                signals: Vec::new(),
                settle_ms: started.elapsed().as_millis() as u64,
                active_window_title: latest_title,
            };
        }

        std::thread::sleep(Duration::from_millis(45));
    }
}

/// Full-desktop RGBA snapshot used by the inline review gate to verify that the screen
/// has NOT drifted (`abs_diff <= 8` per channel) between presenting `Confirm` and clicking it.
#[derive(Debug, Clone)]
pub struct RgbaDriftSnapshot {
    pub hwnd: isize,
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct DriftCheckResult {
    pub drifted: bool,
    pub reason: Option<String>,
    pub max_channel_diff: u8,
}

pub const MAX_CONFIRM_CHANNEL_DRIFT: u8 = 8;

/// Captures a fast full-desktop BGRA snapshot (`CreateDIBSection` + `BitBlt`, strided 4x down)
/// for deterministic pixel-level confirmation drift checking.
pub fn capture_confirm_snapshot() -> RgbaDriftSnapshot {
    let fg = get_foreground_window();
    let hwnd = fg.as_ref().map(|w| w.hwnd).unwrap_or(0);
    let title = fg.as_ref().map(|w| w.title.clone()).unwrap_or_default();

    #[cfg(windows)]
    unsafe {
        let _dpi = PhysicalPixelsGuard::enter();
        let screen = virtual_screen_rect();
        let w = screen.width.max(1);
        let h = screen.height.max(1);

        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return RgbaDriftSnapshot {
                hwnd,
                title,
                width: 0,
                height: 0,
                pixels: Vec::new(),
            };
        };
        if bits.is_null() {
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return RgbaDriftSnapshot {
                hwnd,
                title,
                width: 0,
                height: 0,
                pixels: Vec::new(),
            };
        }

        let old = SelectObject(mem_dc, dib);
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            screen_dc,
            screen.x,
            screen.y,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();
        let _ = GdiFlush();

        // Sample every 2nd pixel in both axes (exact RGB channels, 4x smaller memory, <3 ms)
        let mut sampled = Vec::new();
        let sw = (w + 1) / 2;
        let sh = (h + 1) / 2;
        if ok {
            let raw = core::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            sampled.reserve((sw * sh * 3) as usize);
            let stride = (w * 4) as usize;
            for row in (0..h as usize).step_by(2) {
                let row_off = row * stride;
                for col in (0..w as usize).step_by(2) {
                    let off = row_off + col * 4;
                    sampled.push(raw[off + 2]);
                    sampled.push(raw[off + 1]);
                    sampled.push(raw[off]);
                }
            }
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        RgbaDriftSnapshot {
            hwnd,
            title,
            width: if ok { sw } else { 0 },
            height: if ok { sh } else { 0 },
            pixels: sampled,
        }
    }
    #[cfg(not(windows))]
    {
        RgbaDriftSnapshot {
            hwnd,
            title,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }
}

/// Checks whether the active window OR screen pixels drifted beyond `max_channel_drift` (default 8)
/// between showing `Confirm action?` and the user physically clicking `Confirm`.
/// Tolerates tiny isolated cursor/clock noise (<0.15% of pixels) while immediately blocking
/// popups, dialogs, page jumps, or button shifts.
pub fn check_confirm_drift(
    before: &RgbaDriftSnapshot,
    after: &RgbaDriftSnapshot,
    max_channel_drift: u8,
) -> DriftCheckResult {
    if before.hwnd != 0 && after.hwnd != 0 && before.hwnd != after.hwnd {
        return DriftCheckResult {
            drifted: true,
            reason: Some(format!(
                "Active window changed from '{}' to '{}' during confirmation",
                before.title, after.title
            )),
            max_channel_diff: 255,
        };
    }
    if before.pixels.is_empty() || after.pixels.is_empty() {
        return DriftCheckResult {
            drifted: false,
            reason: None,
            max_channel_diff: 0,
        };
    }
    if before.width != after.width || before.height != after.height || before.pixels.len() != after.pixels.len() {
        return DriftCheckResult {
            drifted: true,
            reason: Some("Display geometry changed during confirmation".into()),
            max_channel_diff: 255,
        };
    }

    let total_pixels = before.pixels.len() / 3;
    let mut max_diff: u8 = 0;
    let mut changed_pixels: usize = 0;
    for (a, b) in before.pixels.chunks_exact(3).zip(after.pixels.chunks_exact(3)) {
        let d = a[0]
            .abs_diff(b[0])
            .max(a[1].abs_diff(b[1]))
            .max(a[2].abs_diff(b[2]));
        if d > max_diff {
            max_diff = d;
        }
        if d > max_channel_drift {
            changed_pixels += 1;
        }
    }

    // Allow tiny incidental noise (e.g. taskbar clock/caret blink <= 0.15% of pixels),
    // but block any meaningful dialog/scroll/layout shift.
    let changed_ratio = changed_pixels as f64 / total_pixels.max(1) as f64;
    if changed_pixels > 0 && changed_ratio > 0.0015 {
        return DriftCheckResult {
            drifted: true,
            reason: Some(format!(
                "Screen pixels drifted ({:.2}% changed, max delta {max_diff}) before confirmation",
                changed_ratio * 100.0
            )),
            max_channel_diff: max_diff,
        };
    }

    DriftCheckResult {
        drifted: false,
        reason: None,
        max_channel_diff: max_diff,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_differ_on_changed_pixels() {
        let a = vec![10u8; 256];
        let mut b = a.clone();
        b[64] = 250;
        assert_ne!(fnv1a_64_strided(&a), fnv1a_64_strided(&b));
    }

    #[test]
    fn confirm_drift_blocks_window_switch_and_large_pixel_shift() {
        let before = RgbaDriftSnapshot {
            hwnd: 100,
            title: "Chrome".into(),
            width: 10,
            height: 10,
            pixels: vec![100u8; 300],
        };
        // Within abs_diff <= 8 passes
        let subtle = RgbaDriftSnapshot {
            pixels: vec![106u8; 300],
            ..before.clone()
        };
        assert!(!check_confirm_drift(&before, &subtle, MAX_CONFIRM_CHANNEL_DRIFT).drifted);

        // Large visual shift triggers drift block
        let shifted = RgbaDriftSnapshot {
            pixels: vec![150u8; 300],
            ..before.clone()
        };
        assert!(check_confirm_drift(&before, &shifted, MAX_CONFIRM_CHANNEL_DRIFT).drifted);

        // Foreground window change triggers drift block
        let switched = RgbaDriftSnapshot {
            hwnd: 200,
            title: "Other App".into(),
            ..before.clone()
        };
        assert!(check_confirm_drift(&before, &switched, MAX_CONFIRM_CHANNEL_DRIFT).drifted);
    }
}
