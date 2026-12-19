//! Zero-flicker native Win32 layered popup menu (`WS_EX_LAYERED` + `UpdateLayeredWindow`)
//! for Overfly's `⋯` overflow button.
//!
//! Because this menu lives in its own pre-warmed Win32 popup HWND, clicking `⋯` NEVER resizes
//! or moves the main WebView2 command bar HWND — eliminating Chromium DirectComposition
//! swapchain resize flicker on Windows 11 completely.

use crate::win::dpi::PhysicalPixelsGuard;
use crate::win::overlay::WDA_EXCLUDEFROMCAPTURE;
use fontdue::{Font, FontSettings};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

#[cfg(windows)]
use ::windows::core::PCWSTR;
#[cfg(windows)]
use ::windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
#[cfg(windows)]
use ::windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
#[cfg(windows)]
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use ::windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
#[cfg(windows)]
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowRect, LoadCursorW,
    PostMessageW, RegisterClassW, SetCursor, SetForegroundWindow, SetWindowDisplayAffinity,
    SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, MSG, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, ULW_ALPHA, WA_INACTIVE, WM_ACTIVATE, WM_APP,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_SETCURSOR,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

#[cfg(windows)]
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Settings,
    Inspector,
    Quit,
}

impl MenuAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            MenuAction::Settings => "settings",
            MenuAction::Inspector => "inspector",
            MenuAction::Quit => "quit",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ThemePalette {
    bg: (u8, u8, u8, u8),
    border: (u8, u8, u8, u8),
    hover: (u8, u8, u8, u8),
    sep: (u8, u8, u8, u8),
    text: (u8, u8, u8),
    muted: (u8, u8, u8),
    danger: (u8, u8, u8),
    radius: f32,
    item_radius: f32,
    shadow_alpha: u8,
}

fn palette_for_theme(theme: &str) -> ThemePalette {
    match theme {
        "spotlight" => ThemePalette {
            bg: (252, 252, 254, 250),
            border: (206, 206, 212, 255),
            hover: (236, 236, 241, 255),
            sep: (226, 226, 232, 255),
            text: (29, 29, 31),
            muted: (110, 110, 115),
            danger: (217, 48, 37),
            radius: 12.0,
            item_radius: 7.0,
            shadow_alpha: 38,
        },
        "fluent" => ThemePalette {
            bg: (32, 32, 32, 252),
            border: (60, 60, 60, 255),
            hover: (48, 48, 48, 255),
            sep: (46, 46, 46, 255),
            text: (255, 255, 255),
            muted: (158, 158, 158),
            danger: (255, 107, 107),
            radius: 8.0,
            item_radius: 5.0,
            shadow_alpha: 88,
        },
        "nothing" => ThemePalette {
            bg: (10, 10, 10, 254),
            border: (58, 58, 58, 255),
            hover: (26, 26, 26, 255),
            sep: (38, 38, 38, 255),
            text: (240, 240, 236),
            muted: (122, 122, 117),
            danger: (215, 25, 33),
            radius: 4.0,
            item_radius: 3.0,
            shadow_alpha: 96,
        },
        _ => ThemePalette {
            // Raycast / Linear default
            bg: (13, 13, 15, 252),
            border: (44, 47, 52, 255),
            hover: (26, 28, 32, 255),
            sep: (32, 34, 38, 255),
            text: (244, 244, 246),
            muted: (139, 141, 148),
            danger: (229, 83, 75),
            radius: 10.0,
            item_radius: 6.5,
            shadow_alpha: 96,
        },
    }
}

#[derive(Debug, Clone, Copy)]
struct RectI {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl RectI {
    fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy)]
struct MenuLayout {
    total_w: i32,
    total_h: i32,
    card: RectI,
    scale: f32,
    rows: [RectI; 3],
    sep_y: i32,
}

fn compute_menu_layout(scale: f32) -> MenuLayout {
    let s = scale.clamp(1.0, 3.0);
    let shadow_pad = (6.0 * s).round() as i32;
    let card_w = (206.0 * s).round() as i32;
    let inner_pad = (5.0 * s).round() as i32;
    let row_h = (32.0 * s).round() as i32;
    let row_gap = (2.0 * s).round() as i32;
    let sep_space = (9.0 * s).round() as i32;

    let card_h = inner_pad * 2 + row_h * 3 + row_gap + sep_space;
    let total_w = card_w + shadow_pad * 2;
    let total_h = card_h + shadow_pad * 2;

    let card = RectI {
        x: shadow_pad,
        y: shadow_pad,
        w: card_w,
        h: card_h,
    };

    let row_x = card.x + inner_pad;
    let row_w = card_w - inner_pad * 2;
    let y0 = card.y + inner_pad;
    let y1 = y0 + row_h + row_gap;
    let sep_y = y1 + row_h + (sep_space / 2);
    let y2 = y1 + row_h + sep_space;

    MenuLayout {
        total_w,
        total_h,
        card,
        scale: s,
        rows: [
            RectI { x: row_x, y: y0, w: row_w, h: row_h },
            RectI { x: row_x, y: y1, w: row_w, h: row_h },
            RectI { x: row_x, y: y2, w: row_w, h: row_h },
        ],
        sep_y,
    }
}

fn hit_test_row(layout: &MenuLayout, x: i32, y: i32) -> Option<usize> {
    for (idx, r) in layout.rows.iter().enumerate() {
        if r.contains(x, y) {
            return Some(idx);
        }
    }
    None
}

fn row_action(idx: usize) -> MenuAction {
    match idx {
        0 => MenuAction::Settings,
        1 => MenuAction::Inspector,
        _ => MenuAction::Quit,
    }
}

struct ActiveMenu {
    theme: String,
    dst_x: i32,
    dst_y: i32,
    layout: MenuLayout,
    hovered: Option<usize>,
    opened_at: Instant,
    reply: Option<mpsc::Sender<Option<MenuAction>>>,
}

static MENU_STATE: Lazy<Mutex<Option<ActiveMenu>>> = Lazy::new(|| Mutex::new(None));
static MENU_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_CLOSED_EPOCH_MS: AtomicU64 = AtomicU64::new(0);
static EPOCH_START: Lazy<Instant> = Lazy::new(Instant::now);

static MENU_FONT: Lazy<Option<Font>> = Lazy::new(|| {
    for path in [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                return Some(font);
            }
        }
    }
    None
});

#[cfg(windows)]
const WM_MENU_OPEN: u32 = WM_APP + 21;
#[cfg(windows)]
const WM_MENU_REDRAW: u32 = WM_APP + 22;

fn now_ms() -> u64 {
    (EPOCH_START.elapsed().as_millis() as u64) + 1
}

pub fn ensure_popup_menu_thread() {
    #[cfg(windows)]
    {
        if MENU_HWND.load(Ordering::SeqCst) != 0 {
            return;
        }
        std::thread::Builder::new()
            .name("overfly-popup-menu".into())
            .spawn(|| unsafe {
                let _dpi = PhysicalPixelsGuard::enter();
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let class_name: Vec<u16> = "OverflyPopupMenuClass\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(popup_menu_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let hwnd = match CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    hinst,
                    None,
                ) {
                    Ok(h) => h,
                    Err(_) => return,
                };
                if crate::win::overlay::should_exclude_from_capture() {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
                MENU_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .ok();
    }
}

/// Shows the zero-flicker native layered popup menu anchored right-aligned to `anchor_hwnd`,
/// blocking on the worker thread until the user selects an option or dismisses it.
pub fn show_menu_blocking(anchor_hwnd: isize, theme: &str) -> Option<String> {
    #[cfg(not(windows))]
    {
        let _ = (anchor_hwnd, theme);
        return None;
    }

    #[cfg(windows)]
    {
        ensure_popup_menu_thread();
        for _ in 0..15 {
            if MENU_HWND.load(Ordering::SeqCst) != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }

        // Toggle debounce: if the user just clicked the `⋯` button to dismiss the open menu
        // (< 170ms ago), don't immediately reopen it! (0 = never closed yet.)
        let last_closed = LAST_CLOSED_EPOCH_MS.load(Ordering::SeqCst);
        if last_closed != 0 && now_ms().saturating_sub(last_closed) < 170 {
            return None;
        }

        // If already open, close it and return None (toggle off).
        {
            let mut g = MENU_STATE.lock();
            if let Some(mut existing) = g.take() {
                if let Some(tx) = existing.reply.take() {
                    let _ = tx.send(None);
                }
                LAST_CLOSED_EPOCH_MS.store(now_ms(), Ordering::SeqCst);
                drop(g);
                post_msg(WM_MENU_REDRAW);
                return None;
            }
        }

        let (dst_x, dst_y, layout) = compute_anchor_position(anchor_hwnd);
        let (tx, rx) = mpsc::channel();
        {
            let mut g = MENU_STATE.lock();
            *g = Some(ActiveMenu {
                theme: theme.to_string(),
                dst_x,
                dst_y,
                layout,
                hovered: None,
                opened_at: Instant::now(),
                reply: Some(tx),
            });
        }
        post_msg(WM_MENU_OPEN);

        let choice = rx.recv_timeout(Duration::from_secs(120)).ok().flatten();
        // Ensure hidden
        {
            let mut g = MENU_STATE.lock();
            *g = None;
        }
        post_msg(WM_MENU_REDRAW);
        choice.map(|a| a.as_str().to_string())
    }
}

#[cfg(windows)]
fn post_msg(msg_id: u32) {
    unsafe {
        let raw = MENU_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            let _ = PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                msg_id,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[cfg(windows)]
fn compute_anchor_position(anchor_hwnd: isize) -> (i32, i32, MenuLayout) {
    unsafe {
        let bar_hwnd = HWND(anchor_hwnd as *mut core::ffi::c_void);
        let mut bar_rect = RECT::default();
        let _ = GetWindowRect(bar_hwnd, &mut bar_rect);

        let hmon = MonitorFromWindow(bar_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let has_mon = GetMonitorInfoW(hmon, &mut mi).as_bool();
        let work = if has_mon {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 }
        };

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 96
        {
            (dpi_x as f32 / 96.0).clamp(1.0, 3.0)
        } else {
            1.0
        };

        let layout = compute_menu_layout(scale);
        let gap = (4.0 * scale).round() as i32;
        let shadow_pad = layout.card.x;

        // Right-align visible card right edge cleanly with the bar's right edge
        let desired_x = bar_rect.right - layout.card.w - shadow_pad - (2.0 * scale).round() as i32;
        let min_x = work.left + 4 - shadow_pad;
        let max_x = (work.right - layout.card.w - 4 - shadow_pad).max(min_x);
        let dst_x = desired_x.clamp(min_x, max_x);

        // Open below if room; otherwise open cleanly above the bar
        let below_card_y = bar_rect.bottom + gap;
        let above_card_y = bar_rect.top - gap - layout.card.h;
        let card_y = if below_card_y + layout.card.h <= work.bottom - 4 {
            below_card_y
        } else {
            above_card_y.max(work.top + 4)
        };
        let dst_y = card_y - shadow_pad;

        (dst_x, dst_y, layout)
    }
}

#[cfg(windows)]
fn resolve_menu(hwnd: HWND, action: Option<MenuAction>) {
    let tx = {
        let mut g = MENU_STATE.lock();
        g.take().and_then(|mut m| m.reply.take())
    };
    LAST_CLOSED_EPOCH_MS.store(now_ms(), Ordering::SeqCst);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    if let Some(sender) = tx {
        let _ = sender.send(action);
    }
}

#[cfg(windows)]
unsafe extern "system" fn popup_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MENU_OPEN => {
            render_and_present(hwnd, true);
            return LRESULT(0);
        }
        WM_MENU_REDRAW => {
            render_and_present(hwnd, false);
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            let active_state = (wparam.0 & 0xFFFF) as u32;
            if active_state == WA_INACTIVE {
                let should_close = {
                    let g = MENU_STATE.lock();
                    g.as_ref()
                        .map(|m| m.opened_at.elapsed() >= Duration::from_millis(140))
                        .unwrap_or(false)
                };
                if should_close {
                    resolve_menu(hwnd, None);
                }
            }
            return LRESULT(0);
        }
        WM_KILLFOCUS => {
            let should_close = {
                let g = MENU_STATE.lock();
                g.as_ref()
                    .map(|m| m.opened_at.elapsed() >= Duration::from_millis(140))
                    .unwrap_or(false)
            };
            if should_close {
                resolve_menu(hwnd, None);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                resolve_menu(hwnd, None);
                return LRESULT(0);
            }
            if vk == VK_DOWN.0 || vk == VK_UP.0 {
                let changed = {
                    let mut g = MENU_STATE.lock();
                    if let Some(m) = g.as_mut() {
                        let next = match (m.hovered, vk == VK_DOWN.0) {
                            (None, true) => 0,
                            (None, false) => 2,
                            (Some(i), true) => (i + 1) % 3,
                            (Some(i), false) => (i + 2) % 3,
                        };
                        m.hovered = Some(next);
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    render_and_present(hwnd, false);
                }
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                let selected = {
                    let g = MENU_STATE.lock();
                    g.as_ref().and_then(|m| m.hovered).map(row_action)
                };
                if let Some(act) = selected {
                    resolve_menu(hwnd, Some(act));
                }
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);

            let changed = {
                let mut g = MENU_STATE.lock();
                if let Some(m) = g.as_mut() {
                    let next = hit_test_row(&m.layout, x, y);
                    if m.hovered != next {
                        m.hovered = next;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if changed {
                render_and_present(hwnd, false);
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            let changed = {
                let mut g = MENU_STATE.lock();
                if let Some(m) = g.as_mut() {
                    if m.hovered.is_some() {
                        m.hovered = None;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if changed {
                render_and_present(hwnd, false);
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            let over_item = {
                let g = MENU_STATE.lock();
                g.as_ref().and_then(|m| m.hovered).is_some()
            };
            if let Ok(cur) = LoadCursorW(None, if over_item { IDC_HAND } else { IDC_ARROW }) {
                SetCursor(cur);
            }
            return LRESULT(1);
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = {
                let g = MENU_STATE.lock();
                g.as_ref().and_then(|m| hit_test_row(&m.layout, x, y)).map(row_action)
            };
            resolve_menu(hwnd, hit);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn make_paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p.anti_alias = true;
    p
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 1.0 || h <= 1.0 {
        return None;
    }
    let r = radius.min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

fn measure_text(text: &str, px: f32) -> (i32, i32) {
    if let Some(font) = MENU_FONT.as_ref() {
        let mut w = 0.0_f32;
        for ch in text.chars() {
            w += font.metrics(ch, px).advance_width;
        }
        let h = font
            .horizontal_line_metrics(px)
            .map(|m| (m.ascent - m.descent).ceil() as i32)
            .unwrap_or((px * 1.15).ceil() as i32);
        (w.ceil() as i32, h)
    } else {
        ((text.chars().count() as i32) * 7, 14)
    }
}

fn draw_text(pixmap: &mut Pixmap, x: i32, y: i32, text: &str, px: f32, rgb: (u8, u8, u8)) {
    let Some(font) = MENU_FONT.as_ref() else {
        return;
    };
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let dst = pixmap.data_mut();
    let ascent = font
        .horizontal_line_metrics(px)
        .map(|m| m.ascent)
        .unwrap_or(px * 0.8);
    let baseline = y as f32 + ascent;
    let mut cx = x as f32;

    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let gx0 = (cx + metrics.xmin as f32).round() as i32;
        let gy0 = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;
        for row in 0..metrics.height {
            let dy = gy0 + row as i32;
            if dy < 0 || dy >= ph {
                continue;
            }
            for col in 0..metrics.width {
                let dx = gx0 + col as i32;
                if dx < 0 || dx >= pw {
                    continue;
                }
                let cov = bitmap[row * metrics.width + col];
                if cov == 0 {
                    continue;
                }
                let a = cov as u32;
                let inv_a = 255 - a;
                let idx = ((dy as usize) * (pw as usize) + (dx as usize)) * 4;
                let sr = (rgb.0 as u32 * a + 127) / 255;
                let sg = (rgb.1 as u32 * a + 127) / 255;
                let sb = (rgb.2 as u32 * a + 127) / 255;
                dst[idx] = (sr + (dst[idx] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 1] = (sg + (dst[idx + 1] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 2] = (sb + (dst[idx + 2] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 3] = (a + (dst[idx + 3] as u32 * inv_a + 127) / 255).min(255) as u8;
            }
        }
        cx += metrics.advance_width;
    }
}

#[cfg(windows)]
unsafe fn render_and_present(hwnd: HWND, focus_window: bool) {
    let snapshot = {
        let g = MENU_STATE.lock();
        g.as_ref()
            .map(|m| (m.theme.clone(), m.dst_x, m.dst_y, m.layout, m.hovered))
    };

    let Some((theme, dst_x, dst_y, layout, hovered)) = snapshot else {
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    };

    let pal = palette_for_theme(&theme);
    let s = layout.scale;
    let w = layout.total_w as u32;
    let h = layout.total_h as u32;
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return;
    };

    // Subtle 2-layer baked ambient shadow (atomic with card — zero DWM shadow flicker!)
    let c = layout.card;
    if let Some(sh2) = rounded_rect(
        c.x as f32 - 1.5 * s,
        c.y as f32 + 2.0 * s,
        c.w as f32 + 3.0 * s,
        c.h as f32 + 3.0 * s,
        (pal.radius + 2.0) * s,
    ) {
        pixmap.fill_path(
            &sh2,
            &make_paint(0, 0, 0, pal.shadow_alpha / 3),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    if let Some(sh1) = rounded_rect(
        c.x as f32 - 0.5 * s,
        c.y as f32 + 1.0 * s,
        c.w as f32 + 1.0 * s,
        c.h as f32 + 1.5 * s,
        (pal.radius + 1.0) * s,
    ) {
        pixmap.fill_path(
            &sh1,
            &make_paint(0, 0, 0, pal.shadow_alpha / 2),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Crisp card fill + 1px hairline border
    if let Some(card_path) = rounded_rect(
        c.x as f32 + 0.5,
        c.y as f32 + 0.5,
        c.w as f32 - 1.0,
        c.h as f32 - 1.0,
        pal.radius * s,
    ) {
        pixmap.fill_path(
            &card_path,
            &make_paint(pal.bg.0, pal.bg.1, pal.bg.2, pal.bg.3),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
        let stroke = Stroke {
            width: (1.0 * s).max(1.0),
            ..Default::default()
        };
        pixmap.stroke_path(
            &card_path,
            &make_paint(pal.border.0, pal.border.1, pal.border.2, pal.border.3),
            &stroke,
            Transform::identity(),
            None,
        );
    }

    // Separator hairline
    let mut sep_pb = PathBuilder::new();
    sep_pb.move_to((c.x + (8.0 * s).round() as i32) as f32, layout.sep_y as f32 + 0.5);
    sep_pb.line_to(
        (c.x + c.w - (8.0 * s).round() as i32) as f32,
        layout.sep_y as f32 + 0.5,
    );
    if let Some(sep_path) = sep_pb.finish() {
        let stroke = Stroke {
            width: (1.0 * s).max(1.0),
            ..Default::default()
        };
        pixmap.stroke_path(
            &sep_path,
            &make_paint(pal.sep.0, pal.sep.1, pal.sep.2, pal.sep.3),
            &stroke,
            Transform::identity(),
            None,
        );
    }

    let items: [(&str, &str, bool); 3] = [
        ("Settings & Themes", "Ctrl+,", false),
        ("Inspector & Log", "Ctrl+I", false),
        ("Quit Overfly", "Alt+F4", true),
    ];

    let label_px = 13.0 * s;
    let kbd_px = 11.0 * s;
    let pad_x = (10.0 * s).round() as i32;

    for (idx, (label, kbd, is_danger)) in items.iter().enumerate() {
        let r = layout.rows[idx];
        if hovered == Some(idx) {
            if let Some(hp) = rounded_rect(
                r.x as f32,
                r.y as f32,
                r.w as f32,
                r.h as f32,
                pal.item_radius * s,
            ) {
                pixmap.fill_path(
                    &hp,
                    &make_paint(pal.hover.0, pal.hover.1, pal.hover.2, pal.hover.3),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
        let fg = if *is_danger { pal.danger } else { pal.text };
        let (_, lh) = measure_text(label, label_px);
        let ly = r.y + (r.h - lh) / 2;
        draw_text(&mut pixmap, r.x + pad_x, ly, label, label_px, fg);

        let (kw, kh) = measure_text(kbd, kbd_px);
        let ky = r.y + (r.h - kh) / 2;
        draw_text(
            &mut pixmap,
            r.x + r.w - pad_x - kw,
            ky,
            kbd,
            kbd_px,
            pal.muted,
        );
    }

    // Upload premultiplied BGRA atomically via UpdateLayeredWindow
    let screen_dc = GetDC(None);
    let mem_dc = CreateCompatibleDC(screen_dc);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: layout.total_w,
            biHeight: -layout.total_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
    if let Ok(hbm) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
        if !bits_ptr.is_null() {
            let src = pixmap.data();
            let dst = core::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len());
            for (s_px, d_px) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                d_px[0] = s_px[2]; // B
                d_px[1] = s_px[1]; // G
                d_px[2] = s_px[0]; // R
                d_px[3] = s_px[3]; // A
            }
            let old_obj = SelectObject(mem_dc, hbm);
            let pt_dst = POINT { x: dst_x, y: dst_y };
            let pt_src = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: layout.total_w,
                cy: layout.total_h,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                Some(&pt_dst),
                Some(&size),
                mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old_obj);
        }
        let _ = DeleteObject(hbm);
    }
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);

    if focus_window {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            dst_x,
            dst_y,
            layout.total_w,
            layout.total_h,
            SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_menu_layout_and_hit_testing_are_exact() {
        let layout = compute_menu_layout(1.25);
        assert!(layout.total_w > 240);
        assert!(layout.total_h > 120);
        for i in 0..3 {
            let r = layout.rows[i];
            assert_eq!(hit_test_row(&layout, r.x + r.w / 2, r.y + r.h / 2), Some(i));
        }
        assert_eq!(hit_test_row(&layout, 0, 0), None);
        assert_eq!(row_action(0).as_str(), "settings");
        assert_eq!(row_action(1).as_str(), "inspector");
        assert_eq!(row_action(2).as_str(), "quit");
        assert_eq!(palette_for_theme("spotlight").text, (29, 29, 31));
        assert_eq!(palette_for_theme("nothing").danger, (215, 25, 33));
    }
}
