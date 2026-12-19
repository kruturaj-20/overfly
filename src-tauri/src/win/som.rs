//! Native Set-of-Marks (SoM) visual grounding compositor.
//! Stamps high-contrast numbered `[index]` tags onto a separate LLM-bound JPEG copy of a
//! captured frame (never rendered on the user's actual desktop), allowing ANY vision model
//! to click or highlight exact UI Automation controls by ID instead of guessing raw pixels.

use crate::win::{CapturedFrame, OverflyError, UiElement};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use fontdue::{Font, FontSettings};
use image::codecs::jpeg::JpegEncoder;
use once_cell::sync::Lazy;
use std::io::Cursor;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

static SOM_FONT: Lazy<Option<Font>> = Lazy::new(|| {
    for path in [
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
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

const MAX_SOM_TAGS: usize = 60;

fn is_som_candidate(el: &UiElement) -> bool {
    if !el.is_enabled {
        return false;
    }
    if !el.actions.is_empty() {
        return true;
    }
    matches!(
        el.control_type.as_str(),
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
    )
}

fn make_paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p.anti_alias = true;
    p
}

fn measure_tag_text(text: &str, px: f32) -> (i32, i32) {
    if let Some(font) = SOM_FONT.as_ref() {
        let mut w = 0.0_f32;
        for ch in text.chars() {
            w += font.metrics(ch, px).advance_width;
        }
        (w.ceil() as i32, (px * 1.15).ceil() as i32)
    } else {
        ((text.len() as i32) * 7, 13)
    }
}

fn draw_tag_text(pixmap: &mut Pixmap, x: i32, y: i32, text: &str, px: f32, rgb: (u8, u8, u8)) {
    let Some(font) = SOM_FONT.as_ref() else {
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
                dst[idx] = ((rgb.0 as u32 * a + dst[idx] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 1] =
                    ((rgb.1 as u32 * a + dst[idx + 1] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 2] =
                    ((rgb.2 as u32 * a + dst[idx + 2] as u32 * inv_a + 127) / 255).min(255) as u8;
                dst[idx + 3] = 255;
            }
        }
        cx += metrics.advance_width;
    }
}

fn overlaps(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.0 + b.2 && a.0 + a.2 > b.0 && a.1 < b.1 + b.3 && a.1 + a.3 > b.1
}

/// Renders numbered Set-of-Marks (`[index]`) tags directly onto an already-scaled raw RGB
/// buffer with ZERO base64/JPEG decode round-trip and ZERO double-compression artifacts.
pub fn render_som_from_rgb(
    rgb_raw: &[u8],
    pw: u32,
    ph: u32,
    frame: &CapturedFrame,
    elements: &[UiElement],
    jpeg_quality: u8,
) -> Result<(String, usize), OverflyError> {
    if elements.is_empty()
        || frame.logical_width <= 0
        || frame.logical_height <= 0
        || pw == 0
        || ph == 0
        || rgb_raw.len() < (pw as usize) * (ph as usize) * 3
    {
        return Ok((frame.data_url.clone(), 0));
    }

    let Some(mut pixmap) = Pixmap::new(pw, ph) else {
        return Ok((frame.data_url.clone(), 0));
    };

    // Copy opaque RGB pixels into tiny-skia RGBA buffer
    let dst = pixmap.data_mut();
    for (d, s) in dst.chunks_exact_mut(4).zip(rgb_raw.chunks_exact(3)) {
        d[0] = s[0];
        d[1] = s[1];
        d[2] = s[2];
        d[3] = 255;
    }

    render_som_onto_pixmap(pixmap, pw, ph, frame, elements, jpeg_quality)
}

/// Renders numbered Set-of-Marks (`[index]`) tags onto a fresh JPEG copy of `frame` using
/// the exact `UiElement::index` IDs from `elements`. Returns `(som_data_url, stamped_count)`.
pub fn render_som_frame(
    frame: &CapturedFrame,
    elements: &[UiElement],
    jpeg_quality: u8,
) -> Result<(String, usize), OverflyError> {
    if elements.is_empty() || frame.logical_width <= 0 || frame.logical_height <= 0 {
        return Ok((frame.data_url.clone(), 0));
    }

    let b64 = frame
        .data_url
        .split_once(',')
        .map(|(_, data)| data)
        .unwrap_or(&frame.data_url);
    let raw_jpeg = BASE64
        .decode(b64)
        .map_err(|e| OverflyError::Win32(format!("SoM JPEG base64 decode failed: {e}")))?;
    let decoded = image::load_from_memory(&raw_jpeg)
        .map_err(|e| OverflyError::Win32(format!("SoM JPEG decode failed: {e}")))?
        .to_rgb8();

    render_som_from_rgb(
        decoded.as_raw(),
        decoded.width(),
        decoded.height(),
        frame,
        elements,
        jpeg_quality,
    )
}

fn render_som_onto_pixmap(
    mut pixmap: Pixmap,
    pw: u32,
    ph: u32,
    frame: &CapturedFrame,
    elements: &[UiElement],
    jpeg_quality: u8,
) -> Result<(String, usize), OverflyError> {

    let sx = pw as f64 / frame.logical_width as f64;
    let sy = ph as f64 / frame.logical_height as f64;
    let frame_area = (pw as f64) * (ph as f64);

    // Filter candidate elements that lie cleanly within the observed frame
    let mut candidates: Vec<(&UiElement, f32, f32, f32, f32)> = Vec::new();
    for el in elements {
        if !is_som_candidate(el) {
            continue;
        }
        let lx = ((el.rect.x - frame.origin_x) as f64) * sx;
        let ly = ((el.rect.y - frame.origin_y) as f64) * sy;
        let lw = (el.rect.width as f64) * sx;
        let lh = (el.rect.height as f64) * sy;

        if lw < 10.0 || lh < 10.0 {
            continue;
        }
        if lx + lw <= 2.0 || ly + lh <= 2.0 || lx >= (pw as f64) - 2.0 || ly >= (ph as f64) - 2.0 {
            continue;
        }
        if lw * lh > frame_area * 0.65 {
            continue;
        }

        let cx = lx.clamp(0.0, (pw - 1) as f64) as f32;
        let cy = ly.clamp(0.0, (ph - 1) as f64) as f32;
        let cw = lw.min((pw as f64) - cx as f64).max(4.0) as f32;
        let ch = lh.min((ph as f64) - cy as f64).max(4.0) as f32;
        candidates.push((el, cx, cy, cw, ch));
    }

    // Sort top-to-bottom, left-to-right for visual clarity while retaining original UIA element.index
    candidates.sort_by(|a, b| {
        let ay = (a.2 / 16.0) as i32;
        let by = (b.2 / 16.0) as i32;
        ay.cmp(&by).then_with(|| (a.1 as i32).cmp(&(b.1 as i32)))
    });
    candidates.truncate(MAX_SOM_TAGS);

    let mut placed_badges: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut stamped = 0usize;
    let font_px = if pw >= 1200 { 11.5 } else { 10.5 };

    for (el, x, y, w, h) in candidates {
        // Subtle outline around the interactive control
        let mut pb = PathBuilder::new();
        if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            pb.push_rect(rect);
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: 1.5,
                    ..Default::default()
                };
                pixmap.stroke_path(
                    &path,
                    &make_paint(56, 189, 248, 175),
                    &stroke,
                    Transform::identity(),
                    None,
                );
            }
        }

        // High-contrast compact pill badge with exact UIA index
        let label = format!("{}", el.index);
        let (tw, th) = measure_tag_text(&label, font_px);
        let bw = tw + 8;
        let bh = th + 4;
        let max_bx = (pw as i32 - bw - 1).max(0);
        let max_by = (ph as i32 - bh - 1).max(0);

        let mut bx = (x as i32).clamp(0, max_bx);
        let mut by = ((y as i32) - bh + 4).clamp(0, max_by);

        // Nudge badge slightly if it collides with an existing badge
        for attempt in 0..4 {
            let rect = (bx, by, bw, bh);
            if !placed_badges.iter().any(|&p| overlaps(p, rect)) {
                break;
            }
            if attempt % 2 == 0 {
                bx = (bx + bw + 2).min(max_bx);
            } else {
                by = (by + bh + 2).min(max_by);
            }
        }
        placed_badges.push((bx, by, bw, bh));

        if let Some(badge_rect) = tiny_skia::Rect::from_xywh(bx as f32, by as f32, bw as f32, bh as f32) {
            let mut bpb = PathBuilder::new();
            bpb.push_rect(badge_rect);
            if let Some(bpath) = bpb.finish() {
                pixmap.fill_path(
                    &bpath,
                    &make_paint(10, 15, 24, 240),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                let border = Stroke {
                    width: 1.2,
                    ..Default::default()
                };
                pixmap.stroke_path(
                    &bpath,
                    &make_paint(56, 189, 248, 245),
                    &border,
                    Transform::identity(),
                    None,
                );
            }
        }
        draw_tag_text(&mut pixmap, bx + 4, by + 2, &label, font_px, (248, 250, 252));
        stamped += 1;
    }

    if stamped == 0 {
        return Ok((frame.data_url.clone(), 0));
    }

    // Encode composited RGBA pixmap back to RGB JPEG
    let mut rgb = Vec::with_capacity((pw * ph * 3) as usize);
    for px in pixmap.data().chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    let mut jpeg_bytes = Vec::new();
    let mut cursor = Cursor::new(&mut jpeg_bytes);
    let mut encoder = JpegEncoder::new_with_quality(&mut cursor, jpeg_quality.clamp(45, 92));
    encoder
        .encode(&rgb, pw, ph, image::ExtendedColorType::Rgb8)
        .map_err(|e| OverflyError::Win32(format!("SoM JPEG encode failed: {e}")))?;

    Ok((format!("data:image/jpeg;base64,{}", BASE64.encode(&jpeg_bytes)), stamped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::WindowRect;

    #[test]
    fn stamps_numbered_som_tags_onto_jpeg_frame() {
        let mut jpeg_bytes = Vec::new();
        {
            let mut cursor = Cursor::new(&mut jpeg_bytes);
            let mut enc = JpegEncoder::new_with_quality(&mut cursor, 80);
            let raw = vec![30u8; 320 * 200 * 3];
            enc.encode(&raw, 320, 200, image::ExtendedColorType::Rgb8).unwrap();
        }
        let frame = CapturedFrame {
            id: "test-1".into(),
            hwnd: None,
            data_url: format!("data:image/jpeg;base64,{}", BASE64.encode(&jpeg_bytes)),
            width: 320,
            height: 200,
            origin_x: 0,
            origin_y: 0,
            logical_width: 640,
            logical_height: 400,
            capture_method: "test".into(),
            frame_hash: "0".into(),
            changed: true,
            capture_ms: 1,
        };
        let elements = vec![
            UiElement {
                index: 3,
                control_type: "Button".into(),
                name: "Save".into(),
                value: None,
                automation_id: None,
                rect: WindowRect {
                    x: 40,
                    y: 40,
                    width: 100,
                    height: 36,
                },
                rel_x: 90,
                rel_y: 58,
                is_enabled: true,
                is_focused: false,
                actions: vec!["Invoke".into()],
            },
            UiElement {
                index: 7,
                control_type: "Edit".into(),
                name: "Search".into(),
                value: None,
                automation_id: None,
                rect: WindowRect {
                    x: 180,
                    y: 40,
                    width: 220,
                    height: 36,
                },
                rel_x: 290,
                rel_y: 58,
                is_enabled: true,
                is_focused: false,
                actions: vec!["SetValue".into()],
            },
        ];

        let (som_url, count) = render_som_frame(&frame, &elements, 78).unwrap();
        assert_eq!(count, 2);
        assert!(som_url.starts_with("data:image/jpeg;base64,"));
        assert_ne!(som_url, frame.data_url);

        // Zero-reencode raw RGB path produces identical count with no JPEG decode step
        let raw = vec![30u8; 320 * 200 * 3];
        let (som_raw_url, raw_count) =
            render_som_from_rgb(&raw, 320, 200, &frame, &elements, 78).unwrap();
        assert_eq!(raw_count, 2);
        assert!(som_raw_url.starts_with("data:image/jpeg;base64,"));
    }
}
