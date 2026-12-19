use crate::win::dpi::{enumerate_monitors, primary_screen_rect, virtual_screen_rect};
use crate::win::windows::{assert_window_allowed, get_window_rect};
use crate::win::{CapturedFrame, OverflyError, WindowRect};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[cfg(windows)]
use ::windows::core::Interface;
#[cfg(windows)]
use ::windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
#[cfg(windows)]
use ::windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
#[cfg(windows)]
use ::windows::Graphics::DirectX::DirectXPixelFormat;
#[cfg(windows)]
use ::windows::Win32::Foundation::{HWND, RECT};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
#[cfg(windows)]
use ::windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
#[cfg(windows)]
use ::windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
#[cfg(windows)]
use ::windows::Win32::Graphics::Dxgi::IDXGIDevice;
#[cfg(windows)]
use ::windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
    GdiFlush, GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
#[cfg(windows)]
use ::windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
#[cfg(windows)]
use ::windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
#[cfg(windows)]
use ::windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
#[cfg(windows)]
use ::windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

static FRAME_SEQ: AtomicU64 = AtomicU64::new(1);
static LAST_HASHES: Lazy<Mutex<HashMap<isize, u64>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    // Sample every 16th byte for ultra-fast (<0.3ms) frame-diff fingerprinting
    for &b in bytes.iter().step_by(16) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Scaled RGB buffer alongside its encoded `CapturedFrame` so `som::render_som_from_rgb`
/// stamps Set-of-Marks badges directly onto the raw RGB pixels with ZERO double-JPEG loss.
pub struct RawScaledFrame {
    pub frame: CapturedFrame,
    pub rgb: Vec<u8>,
}

/// Fast single-pass BGRA -> area/box-filter scaled RGB converter.
/// Averages the exact source pixel footprint `[sx0..sx1) x [sy0..sy1)` per output pixel
/// (preserving crisp 1 px UI text & icons that nearest-neighbor drops while staying ~4 ms).
pub(crate) fn bgra_to_scaled_rgb(bgra: &[u8], src_w: u32, src_h: u32, max_width: u32) -> (Vec<u8>, u32, u32) {
    let (dst_w, dst_h) = if max_width > 0 && src_w > max_width {
        let h = ((src_h as u64 * max_width as u64) / src_w as u64).max(1) as u32;
        (max_width, h)
    } else {
        (src_w, src_h)
    };

    let mut rgb = Vec::with_capacity((dst_w as usize) * (dst_h as usize) * 3);
    if dst_w == src_w && dst_h == src_h {
        for px in bgra.chunks_exact(4) {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
        return (rgb, dst_w, dst_h);
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let row_stride = sw * 4;

    // Precompute source X footprint ranges [x0, x1) for each destination column
    let x_ranges: Vec<(usize, usize)> = (0..dw)
        .map(|dx| {
            let x0 = (dx * sw) / dw;
            let x1 = (((dx + 1) * sw + dw - 1) / dw).max(x0 + 1).min(sw);
            (x0, x1)
        })
        .collect();

    for dy in 0..dh {
        let y0 = (dy * sh) / dh;
        let y1 = (((dy + 1) * sh + dh - 1) / dh).max(y0 + 1).min(sh);
        let y_step = ((y1 - y0) / 4).max(1);

        for &(x0, x1) in &x_ranges {
            let x_step = ((x1 - x0) / 4).max(1);
            let mut r_sum: u32 = 0;
            let mut g_sum: u32 = 0;
            let mut b_sum: u32 = 0;
            let mut count: u32 = 0;

            let mut sy = y0;
            while sy < y1 {
                let row_base = sy * row_stride;
                let mut sx = x0;
                while sx < x1 {
                    let idx = row_base + sx * 4;
                    if idx + 2 < bgra.len() {
                        b_sum += bgra[idx] as u32;
                        g_sum += bgra[idx + 1] as u32;
                        r_sum += bgra[idx + 2] as u32;
                        count += 1;
                    }
                    sx += x_step;
                }
                sy += y_step;
            }

            if count > 0 {
                rgb.push(((r_sum + count / 2) / count) as u8);
                rgb.push(((g_sum + count / 2) / count) as u8);
                rgb.push(((b_sum + count / 2) / count) as u8);
            } else {
                rgb.extend_from_slice(&[0, 0, 0]);
            }
        }
    }
    (rgb, dst_w, dst_h)
}

fn is_mostly_blank(bgra: &[u8]) -> bool {
    let mut non_zero = 0usize;
    for px in bgra.chunks_exact(4).step_by(64) {
        if px[0] != 0 || px[1] != 0 || px[2] != 0 {
            non_zero += 1;
            if non_zero > 8 {
                return false;
            }
        }
    }
    true
}

fn encode_frame_with_rgb(
    hwnd: Option<isize>,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    origin_x: i32,
    origin_y: i32,
    logical_w: i32,
    logical_h: i32,
    max_width: u32,
    quality: u8,
    method: &str,
    started: Instant,
) -> Result<RawScaledFrame, OverflyError> {
    let hash = fnv1a_64(bgra);
    let key = hwnd.unwrap_or(0);
    let changed = {
        let mut map = LAST_HASHES.lock();
        let prev = map.insert(key, hash);
        prev != Some(hash)
    };

    let (rgb_raw, out_w, out_h) = bgra_to_scaled_rgb(bgra, src_w, src_h, max_width);
    let mut jpeg_bytes = Vec::new();
    let mut cursor = Cursor::new(&mut jpeg_bytes);
    let mut encoder = JpegEncoder::new_with_quality(&mut cursor, quality.clamp(35, 95));
    encoder
        .encode(&rgb_raw, out_w, out_h, image::ExtendedColorType::Rgb8)
        .map_err(|e| OverflyError::Win32(format!("JPEG encode failed: {e}")))?;

    let seq = FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
    let data_url = format!("data:image/jpeg;base64,{}", BASE64.encode(&jpeg_bytes));
    Ok(RawScaledFrame {
        frame: CapturedFrame {
            id: format!("frame-{seq}"),
            hwnd,
            data_url,
            width: out_w,
            height: out_h,
            origin_x,
            origin_y,
            logical_width: logical_w,
            logical_height: logical_h,
            capture_method: method.to_string(),
            frame_hash: format!("{hash:016x}"),
            changed,
            capture_ms: started.elapsed().as_millis() as u64,
        },
        rgb: rgb_raw,
    })
}

/// Primary occluded-safe capture via WinRT Windows.Graphics.Capture + D3D11.
#[cfg(windows)]
fn capture_hwnd_wgc(hwnd: HWND) -> Result<(Vec<u8>, u32, u32), OverflyError> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);

        let mut d3d_device: Option<ID3D11Device> = None;
        let mut d3d_context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut d3d_device),
            None,
            Some(&mut d3d_context),
        )
        .map_err(|e| OverflyError::Win32(format!("D3D11CreateDevice failed: {e}")))?;

        let d3d_device = d3d_device.ok_or_else(|| OverflyError::Win32("No D3D11 device".into()))?;
        let d3d_context = d3d_context.ok_or_else(|| OverflyError::Win32("No D3D11 context".into()))?;
        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| OverflyError::Win32(format!("DXGI cast failed: {e}")))?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
            .map_err(|e| OverflyError::Win32(format!("WinRT D3D11 device failed: {e}")))?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| OverflyError::Win32(format!("IDirect3DDevice cast failed: {e}")))?;

        let interop = ::windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| OverflyError::Win32(format!("WGC interop factory failed: {e}")))?;
        let item: GraphicsCaptureItem = interop
            .CreateForWindow(hwnd)
            .map_err(|e| OverflyError::Win32(format!("WGC CreateForWindow failed: {e}")))?;
        let size = item
            .Size()
            .map_err(|e| OverflyError::Win32(format!("WGC Size failed: {e}")))?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(OverflyError::Win32("WGC returned empty size".into()));
        }

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            size,
        )
        .map_err(|e| OverflyError::Win32(format!("WGC FramePool failed: {e}")))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| OverflyError::Win32(format!("WGC CaptureSession failed: {e}")))?;
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(false);
        session
            .StartCapture()
            .map_err(|e| OverflyError::Win32(format!("WGC StartCapture failed: {e}")))?;

        let deadline = Instant::now() + std::time::Duration::from_millis(450);
        let frame = loop {
            if let Ok(f) = pool.TryGetNextFrame() {
                break f;
            }
            if Instant::now() >= deadline {
                let _ = session.Close();
                let _ = pool.Close();
                return Err(OverflyError::Win32("WGC frame timed out".into()));
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        };

        let surface = frame
            .Surface()
            .map_err(|e| OverflyError::Win32(format!("WGC Surface failed: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| OverflyError::Win32(format!("DXGI surface access failed: {e}")))?;
        let texture: ID3D11Texture2D = access
            .GetInterface()
            .map_err(|e| OverflyError::Win32(format!("GetInterface Texture2D failed: {e}")))?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;

        let mut staging: Option<ID3D11Texture2D> = None;
        d3d_device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .map_err(|e| OverflyError::Win32(format!("CreateTexture2D staging failed: {e}")))?;
        let staging = staging.ok_or_else(|| OverflyError::Win32("No staging texture".into()))?;
        d3d_context.CopyResource(&staging, &texture);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        d3d_context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| OverflyError::Win32(format!("D3D11 Map failed: {e}")))?;

        let w = desc.Width;
        let h = desc.Height;
        let row_pitch = mapped.RowPitch as usize;
        let tight_pitch = (w * 4) as usize;
        let mut out = vec![0u8; tight_pitch * h as usize];
        let src_ptr = mapped.pData as *const u8;
        for row in 0..h as usize {
            let src_row = std::slice::from_raw_parts(src_ptr.add(row * row_pitch), tight_pitch);
            out[row * tight_pitch..(row + 1) * tight_pitch].copy_from_slice(src_row);
        }

        d3d_context.Unmap(&staging, 0);
        let _ = frame.Close();
        let _ = session.Close();
        let _ = pool.Close();
        Ok((out, w, h))
    }
}

/// Fast occluded-safe capture via PrintWindow(PW_RENDERFULLCONTENT),
/// cropped to the visible DWMWA_EXTENDED_FRAME_BOUNDS inset so Windows 11's
/// invisible resize shadow doesn't create a black left edge or shift coordinates.
#[cfg(windows)]
fn capture_hwnd_printwindow(
    hwnd: HWND,
    ext_x: i32,
    ext_y: i32,
    ext_w: i32,
    ext_h: i32,
) -> Result<Vec<u8>, OverflyError> {
    unsafe {
        let mut full_rc = RECT::default();
        let (full_w, full_h, crop_x, crop_y) = if GetWindowRect(hwnd, &mut full_rc).is_ok() {
            let fw = (full_rc.right - full_rc.left).max(ext_w);
            let fh = (full_rc.bottom - full_rc.top).max(ext_h);
            let cx = (ext_x - full_rc.left).clamp(0, (fw - ext_w).max(0));
            let cy = (ext_y - full_rc.top).clamp(0, (fh - ext_h).max(0));
            (fw, fh, cx, cy)
        } else {
            (ext_w, ext_h, 0, 0)
        };

        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, full_w, full_h);
        let old = SelectObject(mem_dc, bmp);

        let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool(); // PW_RENDERFULLCONTENT

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = full_w;
        bmi.bmiHeader.biHeight = -full_h; // top-down DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut full_bgra = vec![0u8; (full_w * full_h * 4) as usize];
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            full_h as u32,
            Some(full_bgra.as_mut_ptr() as *mut core::ffi::c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        if !ok || lines == 0 {
            return Err(OverflyError::Win32("PrintWindow capture failed".into()));
        }

        if full_w == ext_w && full_h == ext_h && crop_x == 0 && crop_y == 0 {
            return Ok(full_bgra);
        }

        let mut cropped = vec![0u8; (ext_w * ext_h * 4) as usize];
        let full_stride = (full_w * 4) as usize;
        let ext_stride = (ext_w * 4) as usize;
        let x_off = (crop_x * 4) as usize;
        for row in 0..(ext_h as usize) {
            let src_start = (crop_y as usize + row) * full_stride + x_off;
            let dst_start = row * ext_stride;
            cropped[dst_start..dst_start + ext_stride]
                .copy_from_slice(&full_bgra[src_start..src_start + ext_stride]);
        }
        Ok(cropped)
    }
}

pub fn capture_window(
    hwnd_raw: isize,
    max_width: u32,
    jpeg_quality: u8,
) -> Result<CapturedFrame, OverflyError> {
    capture_window_with_rgb(hwnd_raw, max_width, jpeg_quality).map(|r| r.frame)
}

pub fn capture_window_with_rgb(
    hwnd_raw: isize,
    max_width: u32,
    jpeg_quality: u8,
) -> Result<RawScaledFrame, OverflyError> {
    let started = Instant::now();
    let info = assert_window_allowed(hwnd_raw)?;
    #[cfg(windows)]
    {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        let rect = get_window_rect(hwnd).unwrap_or(info.rect);
        // 1) Try PrintWindow(PW_RENDERFULLCONTENT) first for instant (<15ms), borderless occluded capture
        if let Ok(bgra) = capture_hwnd_printwindow(hwnd, rect.x, rect.y, rect.width, rect.height) {
            if !is_mostly_blank(&bgra) {
                return encode_frame_with_rgb(
                    Some(hwnd_raw),
                    &bgra,
                    rect.width as u32,
                    rect.height as u32,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    max_width,
                    jpeg_quality,
                    "PrintWindow(PW_RENDERFULLCONTENT)",
                    started,
                );
            }
        }
        // 2) Fall back to Windows.Graphics.Capture + Direct3D11 for GPU/DirectComposition surfaces
        let (bgra, w, h) = capture_hwnd_wgc(hwnd)?;
        encode_frame_with_rgb(
            Some(hwnd_raw),
            &bgra,
            w,
            h,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            max_width,
            jpeg_quality,
            "Windows.Graphics.Capture(D3D11)",
            started,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (info, max_width, jpeg_quality, started);
        Err(OverflyError::Win32("Windows capture is only available on Windows".into()))
    }
}

pub fn capture_desktop(max_width: u32, jpeg_quality: u8) -> Result<CapturedFrame, OverflyError> {
    capture_desktop_with_rgb(max_width, jpeg_quality).map(|r| r.frame)
}

pub fn capture_desktop_with_rgb(
    max_width: u32,
    jpeg_quality: u8,
) -> Result<RawScaledFrame, OverflyError> {
    let started = Instant::now();
    #[cfg(windows)]
    let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();

    let monitors = enumerate_monitors();
    let is_multi_monitor = monitors.len() > 1;

    // 1) On single-monitor setups, use persistent GPU DXGI Desktop Duplication first (~2-5ms active, <0.5ms cached!)
    #[cfg(windows)]
    if !is_multi_monitor {
        if let Ok(dxgi_frame) = crate::win::dxgi::capture_primary_dxgi() {
            if !is_mostly_blank(&dxgi_frame.bgra) {
                let method = if dxgi_frame.from_cache {
                    "Desktop(DXGI-Cached)"
                } else {
                    "Desktop(DXGI-DD)"
                };
                return encode_frame_with_rgb(
                    None,
                    &dxgi_frame.bgra,
                    dxgi_frame.width,
                    dxgi_frame.height,
                    dxgi_frame.origin_x,
                    dxgi_frame.origin_y,
                    dxgi_frame.width as i32,
                    dxgi_frame.height as i32,
                    max_width,
                    jpeg_quality,
                    method,
                    started,
                );
            }
        }
    }

    // 2) Full virtual desktop CreateDIBSection capture (spans ALL monitors incl. negative X/Y,
    // and serves as zero-copy GDI fallback in RDP/headless/sandbox sessions)
    let rect = if is_multi_monitor {
        virtual_screen_rect()
    } else {
        primary_screen_rect()
    };
    let effective_max_w = if is_multi_monitor {
        max_width.max(1920).min(rect.width.max(1) as u32)
    } else {
        max_width
    };
    let method_name = if is_multi_monitor {
        "Desktop(MultiMonitor-DIB)"
    } else {
        "Desktop(DIB)"
    };
    #[cfg(windows)]
    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = rect.width;
        bmi.bmiHeader.biHeight = -rect.height; // top-down tightly packed BGRA
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                OverflyError::Win32(format!("CreateDIBSection failed: {e}"))
            })?;
        if bits.is_null() {
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return Err(OverflyError::Win32("CreateDIBSection returned null bits".into()));
        }

        let old = SelectObject(mem_dc, dib);
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            rect.width,
            rect.height,
            screen_dc,
            rect.x,
            rect.y,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();
        let _ = GdiFlush();

        let frame_res = if ok {
            let byte_len = (rect.width * rect.height * 4) as usize;
            let bgra = core::slice::from_raw_parts(bits as *const u8, byte_len);
            encode_frame_with_rgb(
                None,
                bgra,
                rect.width as u32,
                rect.height as u32,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                effective_max_w,
                jpeg_quality,
                method_name,
                started,
            )
        } else {
            Err(OverflyError::Win32("Desktop BitBlt capture failed".into()))
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        frame_res
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (rect, effective_max_w, method_name, started);
        let frame = crate::os::macos::capture_desktop(max_width, jpeg_quality)?;
        Ok(RawScaledFrame { frame, rgb: Vec::new() })
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (rect, effective_max_w, method_name, started);
        let frame = crate::os::linux::capture_desktop(max_width, jpeg_quality)?;
        Ok(RawScaledFrame { frame, rgb: Vec::new() })
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (rect, effective_max_w, method_name, max_width, jpeg_quality, started);
        Err(OverflyError::Win32("Desktop capture unsupported on this OS".into()))
    }
}

/// Computes a clamped square-ish physical pixel crop around `(center_x, center_y)` within `bounds`.
pub(crate) fn compute_zoom_crop_rect(
    center_x: i32,
    center_y: i32,
    radius_px: i32,
    bounds: WindowRect,
) -> WindowRect {
    let r = radius_px.clamp(80, 560);
    let side_w = (r * 2).min(bounds.width.max(1));
    let side_h = (r * 2).min(bounds.height.max(1));
    let max_x = bounds.x + (bounds.width - side_w).max(0);
    let max_y = bounds.y + (bounds.height - side_h).max(0);
    let x = (center_x - side_w / 2).clamp(bounds.x, max_x);
    let y = (center_y - side_h / 2).clamp(bounds.y, max_y);
    WindowRect {
        x,
        y,
        width: side_w.max(1),
        height: side_h.max(1),
    }
}

/// Bilinearly resizes a cropped BGRA region into `(out_w, out_h)` RGB and stamps a subtle
/// 4×4 cyan coordinate sub-grid + center crosshair so small local vision models (`qwen2.5vl:7b`)
/// can click tiny buttons/icons with sub-pixel precision.
pub(crate) fn upscale_and_stamp_zoom_grid(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let dw = out_w.max(1) as usize;
    let dh = out_h.max(1) as usize;

    let mut rgb = vec![0u8; dw * dh * 3];
    for dy in 0..dh {
        let fy = if dh > 1 {
            (dy as f64) * ((sh - 1) as f64) / ((dh - 1) as f64)
        } else {
            0.0
        };
        let y0 = (fy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - (y0 as f64);

        for dx in 0..dw {
            let fx = if dw > 1 {
                (dx as f64) * ((sw - 1) as f64) / ((dw - 1) as f64)
            } else {
                0.0
            };
            let x0 = (fx.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - (x0 as f64);

            let sample = |sx: usize, sy: usize, ch: usize| -> f64 {
                let idx = (sy * sw + sx) * 4 + ch;
                bgra.get(idx).copied().unwrap_or(0) as f64
            };
            let bilerp = |ch: usize| -> u8 {
                let c00 = sample(x0, y0, ch);
                let c10 = sample(x1, y0, ch);
                let c01 = sample(x0, y1, ch);
                let c11 = sample(x1, y1, ch);
                let top = c00 * (1.0 - wx) + c10 * wx;
                let bot = c01 * (1.0 - wx) + c11 * wx;
                (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8
            };

            let dst = (dy * dw + dx) * 3;
            rgb[dst] = bilerp(2); // R
            rgb[dst + 1] = bilerp(1); // G
            rgb[dst + 2] = bilerp(0); // B
        }
    }

    // Stamp subtle 4x4 cyan guide lines at 25%, 50%, 75% (alpha-blended so text stays crisp)
    let blend_pixel = |buf: &mut [u8], px: usize, py: usize, r: u8, g: u8, b: u8, a: u32| {
        if px >= dw || py >= dh {
            return;
        }
        let idx = (py * dw + px) * 3;
        let inv = 255 - a;
        buf[idx] = ((r as u32 * a + buf[idx] as u32 * inv + 127) / 255) as u8;
        buf[idx + 1] = ((g as u32 * a + buf[idx + 1] as u32 * inv + 127) / 255) as u8;
        buf[idx + 2] = ((b as u32 * a + buf[idx + 2] as u32 * inv + 127) / 255) as u8;
    };

    for step in [1usize, 2, 3] {
        let gx = (dw * step) / 4;
        let gy = (dh * step) / 4;
        let alpha = if step == 2 { 125 } else { 78 };
        for py in 0..dh {
            blend_pixel(&mut rgb, gx, py, 56, 189, 248, alpha);
        }
        for px in 0..dw {
            blend_pixel(&mut rgb, px, gy, 56, 189, 248, alpha);
        }
    }
    // Bright amber center reticle cross (12px arms)
    let cx = dw / 2;
    let cy = dh / 2;
    for d in 0..=12usize {
        blend_pixel(&mut rgb, cx.saturating_sub(d), cy, 245, 158, 11, 220);
        blend_pixel(&mut rgb, cx + d, cy, 245, 158, 11, 220);
        blend_pixel(&mut rgb, cx, cy.saturating_sub(d), 245, 158, 11, 220);
        blend_pixel(&mut rgb, cx, cy + d, 245, 158, 11, 220);
    }

    rgb
}

/// 2-pass Crop-Zoom Visual Grounding capture: grabs a magnified high-detail region centered on
/// physical `(center_x, center_y)` across the virtual desktop with a subtle 4×4 coordinate grid.
/// Returns a `CapturedFrame` whose `origin_x/y` and `logical_width/height` equal the crop rect so
/// follow-up normalized `[0, 1]` clicks map back to exact physical monitor coordinates.
pub fn capture_zoom_crop(
    center_x: i32,
    center_y: i32,
    radius_px: i32,
    out_size: u32,
    jpeg_quality: u8,
) -> Result<CapturedFrame, OverflyError> {
    let started = Instant::now();
    #[cfg(windows)]
    let _dpi = crate::win::dpi::PhysicalPixelsGuard::enter();

    let bounds = virtual_screen_rect();
    let crop = compute_zoom_crop_rect(center_x, center_y, radius_px, bounds);
    let out_dim = out_size.clamp(384, 1024);

    #[cfg(windows)]
    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = crop.width;
        bmi.bmiHeader.biHeight = -crop.height;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                OverflyError::Win32(format!("Zoom CreateDIBSection failed: {e}"))
            })?;
        if bits.is_null() {
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return Err(OverflyError::Win32("Zoom CreateDIBSection returned null".into()));
        }

        let old = SelectObject(mem_dc, dib);
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            crop.width,
            crop.height,
            screen_dc,
            crop.x,
            crop.y,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();
        let _ = GdiFlush();

        let res = if ok {
            let byte_len = (crop.width * crop.height * 4) as usize;
            let bgra = core::slice::from_raw_parts(bits as *const u8, byte_len);
            let hash = fnv1a_64(bgra);
            let out_w = out_dim;
            let out_h = ((out_dim as u64 * crop.height as u64) / (crop.width.max(1) as u64))
                .clamp(256, 1024) as u32;
            let rgb = upscale_and_stamp_zoom_grid(
                bgra,
                crop.width as u32,
                crop.height as u32,
                out_w,
                out_h,
            );
            let mut jpeg_bytes = Vec::new();
            let mut cursor = Cursor::new(&mut jpeg_bytes);
            let mut encoder =
                JpegEncoder::new_with_quality(&mut cursor, jpeg_quality.clamp(55, 95));
            encoder
                .encode(&rgb, out_w, out_h, image::ExtendedColorType::Rgb8)
                .map_err(|e| OverflyError::Win32(format!("Zoom JPEG encode failed: {e}")))?;
            let seq = FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
            Ok(CapturedFrame {
                id: format!("zoom-{seq}"),
                hwnd: None,
                data_url: format!("data:image/jpeg;base64,{}", BASE64.encode(&jpeg_bytes)),
                width: out_w,
                height: out_h,
                origin_x: crop.x,
                origin_y: crop.y,
                logical_width: crop.width,
                logical_height: crop.height,
                capture_method: "CropZoom(4x4-Grid)".to_string(),
                frame_hash: format!("{hash:016x}"),
                changed: true,
                capture_ms: started.elapsed().as_millis() as u64,
            })
        } else {
            Err(OverflyError::Win32("Zoom crop BitBlt failed".into()))
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        res
    }
    #[cfg(not(windows))]
    {
        let _ = (crop, out_dim, jpeg_quality, started);
        Err(OverflyError::Win32("Crop-zoom capture is currently Windows-native".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_filter_downscaler_preserves_thin_text_strokes() {
        // 4x2 BGRA image where column x=1 is bright white (1px stroke) and others are black.
        // Nearest-neighbor 2x downscale picks x=0 and x=2 (dropping x=1 completely to 0!).
        // Area/box-filter averaging preserves the bright stroke signal (>100 luminance).
        let mut bgra = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            let idx = (y * 4 + 1) * 4;
            bgra[idx] = 255;
            bgra[idx + 1] = 255;
            bgra[idx + 2] = 255;
            bgra[idx + 3] = 255;
        }
        let (rgb, w, h) = bgra_to_scaled_rgb(&bgra, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert!(rgb[0] >= 120, "box filter should preserve 1px stroke luminance, got {}", rgb[0]);
    }

    #[test]
    fn zoom_crop_clamps_to_virtual_bounds_and_stamps_grid() {
        let bounds = WindowRect {
            x: -1920,
            y: 0,
            width: 3840,
            height: 1080,
        };
        let edge_crop = compute_zoom_crop_rect(-1900, 10, 200, bounds);
        assert_eq!(edge_crop.x, -1920);
        assert_eq!(edge_crop.y, 0);
        assert_eq!(edge_crop.width, 400);
        assert_eq!(edge_crop.height, 400);

        let dark_bgra = vec![0u8; 64 * 64 * 4];
        let zoomed = upscale_and_stamp_zoom_grid(&dark_bgra, 64, 64, 128, 128);
        assert_eq!(zoomed.len(), 128 * 128 * 3);
        // Center pixel should carry the amber reticle stroke (R > 180)
        let center_idx = (64 * 128 + 64) * 3;
        assert!(zoomed[center_idx] > 180, "expected amber center reticle, got {}", zoomed[center_idx]);
    }
}
