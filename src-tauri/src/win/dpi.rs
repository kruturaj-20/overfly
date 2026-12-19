use crate::win::{OverflyError, WindowRect};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use ::windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
#[cfg(windows)]
use ::windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
#[cfg(windows)]
use ::windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub rect: WindowRect,
    pub work_rect: WindowRect,
    pub dpi: u32,
    pub scale_factor: f64,
    pub is_primary: bool,
}

/// Multi-monitor + mixed-DPI coordinate mapper with display-layout drift fingerprinting.
#[derive(Debug, Clone, Copy)]
pub struct CoordinateMapper {
    pub rect: WindowRect,
    pub layout_fingerprint: u64,
}

impl CoordinateMapper {
    pub fn for_rect(rect: WindowRect, layout_fingerprint: u64) -> Self {
        Self {
            rect,
            layout_fingerprint,
        }
    }

    /// Maps normalized `[0.0, 1.0]` coordinates into physical virtual-screen pixels (supports
    /// negative left/top monitor origins cleanly).
    pub fn normalized_to_screen(&self, nx: f64, ny: f64) -> (i32, i32) {
        let cx = nx.clamp(0.0, 1.0);
        let cy = ny.clamp(0.0, 1.0);
        let max_x = self.rect.x + (self.rect.width - 1).max(0);
        let max_y = self.rect.y + (self.rect.height - 1).max(0);
        let sx = (self.rect.x as f64 + cx * (self.rect.width.max(1) as f64))
            .round()
            .clamp(self.rect.x as f64, max_x as f64) as i32;
        let sy = (self.rect.y as f64 + cy * (self.rect.height.max(1) as f64))
            .round()
            .clamp(self.rect.y as f64, max_y as f64) as i32;
        (sx, sy)
    }

    /// Maps physical virtual-screen pixels into normalized `[0.0, 1.0]` fractions.
    pub fn screen_to_normalized(&self, sx: i32, sy: i32) -> (f64, f64) {
        let nx = ((sx - self.rect.x) as f64 / (self.rect.width.max(1) as f64)).clamp(0.0, 1.0);
        let ny = ((sy - self.rect.y) as f64 / (self.rect.height.max(1) as f64)).clamp(0.0, 1.0);
        (nx, ny)
    }

    /// Rejects stale coordinates if monitors were attached/detached or DPI/resolution changed.
    pub fn check_stale(&self, current_fingerprint: u64) -> Result<(), OverflyError> {
        if self.layout_fingerprint != 0 && current_fingerprint != self.layout_fingerprint {
            return Err(OverflyError::Win32(
                "StaleObservation: display topology or DPI changed since last capture — call observe() again"
                    .into(),
            ));
        }
        Ok(())
    }
}

pub fn monitor_for_point(monitors: &[MonitorInfo], sx: i32, sy: i32) -> Option<&MonitorInfo> {
    monitors.iter().find(|m| {
        sx >= m.rect.x
            && sx < m.rect.x + m.rect.width
            && sy >= m.rect.y
            && sy < m.rect.y + m.rect.height
    })
}

pub fn fingerprint_monitors(monitors: &[MonitorInfo]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |v: u64| {
        for b in v.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    mix(monitors.len() as u64);
    for m in monitors {
        mix(m.rect.x as i64 as u64);
        mix(m.rect.y as i64 as u64);
        mix(m.rect.width as u64);
        mix(m.rect.height as u64);
        mix(m.dpi as u64);
        mix(u64::from(m.is_primary));
    }
    h
}

/// RAII guard that switches the current thread (e.g. a Tokio blocking worker) to
/// Per-Monitor V2 DPI awareness so Win32 metrics and coordinates are always true physical pixels.
#[cfg(windows)]
pub struct PhysicalPixelsGuard(DPI_AWARENESS_CONTEXT);

#[cfg(windows)]
impl PhysicalPixelsGuard {
    pub fn enter() -> Self {
        let prev = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        Self(prev)
    }
}

#[cfg(windows)]
impl Drop for PhysicalPixelsGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

pub fn enable_per_monitor_v2_dpi() {
    #[cfg(windows)]
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn virtual_screen_rect() -> WindowRect {
    #[cfg(windows)]
    unsafe {
        let _guard = PhysicalPixelsGuard::enter();
        WindowRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
    #[cfg(not(windows))]
    {
        WindowRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }
}

pub fn primary_screen_rect() -> WindowRect {
    #[cfg(windows)]
    unsafe {
        let _guard = PhysicalPixelsGuard::enter();
        WindowRect {
            x: 0,
            y: 0,
            width: GetSystemMetrics(SM_CXSCREEN).max(1),
            height: GetSystemMetrics(SM_CYSCREEN).max(1),
        }
    }
    #[cfg(not(windows))]
    {
        WindowRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }
}

pub fn window_dpi(hwnd: isize) -> u32 {
    #[cfg(windows)]
    unsafe {
        let dpi = GetDpiForWindow(HWND(hwnd as *mut core::ffi::c_void));
        if dpi == 0 {
            96
        } else {
            dpi
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        96
    }
}

/// Enumerates every physical display via `EnumDisplayMonitors` + `GetMonitorInfoW` + `GetDpiForMonitor`.
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    #[cfg(windows)]
    unsafe {
        let _guard = PhysicalPixelsGuard::enter();
        const MONITORINFOF_PRIMARY: u32 = 1;

        unsafe extern "system" fn mon_cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rc: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let list = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _).as_bool() {
                return BOOL(1);
            }
            let r = mi.monitorInfo.rcMonitor;
            let w = mi.monitorInfo.rcWork;
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_err()
                || dpi_x == 0
            {
                dpi_x = 96;
            }
            let name_len = mi
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(mi.szDevice.len());
            let name = String::from_utf16_lossy(&mi.szDevice[..name_len]);
            let index = list.len();
            list.push(MonitorInfo {
                index,
                name,
                rect: WindowRect {
                    x: r.left,
                    y: r.top,
                    width: (r.right - r.left).max(1),
                    height: (r.bottom - r.top).max(1),
                },
                work_rect: WindowRect {
                    x: w.left,
                    y: w.top,
                    width: (w.right - w.left).max(1),
                    height: (w.bottom - w.top).max(1),
                },
                dpi: dpi_x,
                scale_factor: (dpi_x as f64) / 96.0,
                is_primary: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
            BOOL(1)
        }

        let mut monitors: Vec<MonitorInfo> = Vec::new();
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(mon_cb),
            LPARAM(&mut monitors as *mut Vec<MonitorInfo> as isize),
        );
        if !monitors.is_empty() {
            // Sort primary first, then left-to-right for stable indexing
            monitors.sort_by(|a, b| {
                b.is_primary
                    .cmp(&a.is_primary)
                    .then_with(|| a.rect.x.cmp(&b.rect.x))
                    .then_with(|| a.rect.y.cmp(&b.rect.y))
            });
            for (idx, m) in monitors.iter_mut().enumerate() {
                m.index = idx;
            }
            return monitors;
        }
    }

    let primary = primary_screen_rect();
    vec![MonitorInfo {
        index: 0,
        name: "Primary".into(),
        rect: primary,
        work_rect: primary,
        dpi: 96,
        scale_factor: 1.0,
        is_primary: true,
    }]
}

pub fn display_layout_fingerprint() -> u64 {
    fingerprint_monitors(&enumerate_monitors())
}

/// Maps physical screen coordinates (including negative multi-monitor coordinates)
/// into the 0..=65535 normalized range expected by SendInput(MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK).
pub fn screen_to_virtual_absolute(x: i32, y: i32, vrect: WindowRect) -> (i32, i32) {
    let w = (vrect.width - 1).max(1) as f64;
    let h = (vrect.height - 1).max(1) as f64;
    let nx = (((x - vrect.x) as f64) * 65535.0 / w).round().clamp(0.0, 65535.0) as i32;
    let ny = (((y - vrect.y) as f64) * 65535.0 / h).round().clamp(0.0, 65535.0) as i32;
    (nx, ny)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_negative_multi_monitor_coords() {
        let vrect = WindowRect {
            x: -1920,
            y: 0,
            width: 3840,
            height: 1080,
        };
        assert_eq!(screen_to_virtual_absolute(-1920, 0, vrect), (0, 0));
        let (mid_x, mid_y) = screen_to_virtual_absolute(0, 540, vrect);
        assert!((mid_x - 32776).abs() < 20);
        assert!((mid_y - 32798).abs() < 20);
        assert_eq!(screen_to_virtual_absolute(1919, 1079, vrect), (65535, 65535));
    }

    #[test]
    fn coordinate_mapper_handles_mixed_dpi_multi_monitor_and_stale_layout() {
        let monitors = vec![
            MonitorInfo {
                index: 0,
                name: "Primary-150%".into(),
                rect: WindowRect { x: 0, y: 0, width: 2560, height: 1440 },
                work_rect: WindowRect { x: 0, y: 0, width: 2560, height: 1400 },
                dpi: 144,
                scale_factor: 1.5,
                is_primary: true,
            },
            MonitorInfo {
                index: 1,
                name: "Left-100%".into(),
                rect: WindowRect { x: -1920, y: 180, width: 1920, height: 1080 },
                work_rect: WindowRect { x: -1920, y: 180, width: 1920, height: 1040 },
                dpi: 96,
                scale_factor: 1.0,
                is_primary: false,
            },
        ];
        let fp1 = fingerprint_monitors(&monitors);
        let vrect = WindowRect { x: -1920, y: 0, width: 4480, height: 1440 };
        let mapper = CoordinateMapper::for_rect(vrect, fp1);

        let (sx, sy) = mapper.normalized_to_screen(0.0, 0.5);
        assert_eq!(sx, -1920);
        assert_eq!(sy, 720);
        assert_eq!(monitor_for_point(&monitors, -960, 500).map(|m| m.index), Some(1));
        assert_eq!(monitor_for_point(&monitors, 1280, 500).map(|m| m.index), Some(0));

        // Unchanged topology passes; altered DPI triggers StaleObservation error
        assert!(mapper.check_stale(fp1).is_ok());
        let mut altered = monitors.clone();
        altered[0].dpi = 120;
        let fp2 = fingerprint_monitors(&altered);
        assert_ne!(fp1, fp2);
        assert!(mapper.check_stale(fp2).is_err());
    }
}
