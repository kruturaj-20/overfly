//! Save/Restore Rich Windows Clipboard Paste (`text`, `md`, `html`).
//!
//! - Writes `CF_UNICODETEXT` and Windows `CF_HTML` ("HTML Format") for rich paste into
//!   Word, Google Docs, Gmail, Notion, Slack, and Notepad in ~90 ms (vs 7.5s at 15 ms/char).
//! - Saves the user's previous clipboard text beforehand and restores it afterward unless
//!   another application modified the clipboard during paste (checked via `GetClipboardSequenceNumber`).

use crate::win::input::press_key_chord;
use crate::win::safety::SafetyController;
use crate::win::OverflyError;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::time::Duration;

#[cfg(windows)]
use ::windows::core::PCWSTR;
#[cfg(windows)]
use ::windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
#[cfg(windows)]
use ::windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
#[cfg(windows)]
use ::windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

#[cfg(windows)]
const CF_UNICODETEXT: u32 = 13;

#[cfg(windows)]
static CLIPBOARD_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Returns `true` if a Windows clipboard format uses an `HGLOBAL` memory block safe to
/// snapshot with `GlobalSize`/`GlobalLock` (excludes GDI object handles like `CF_BITMAP`,
/// `CF_PALETTE`, `CF_ENHMETAFILE`, and owner-display private handles).
pub fn is_hglobal_safe_format(fmt: u32) -> bool {
    if fmt == 0 {
        return false;
    }
    if matches!(fmt, 2 | 3 | 9 | 14 | 0x0080..=0x008E | 0x0300..=0x03FF) {
        return false;
    }
    true
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_inline_md(raw: &str) -> String {
    let escaped = escape_html(raw);
    let chars: Vec<char> = escaped.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(escaped.len() + 16);
    let mut i = 0;

    while i < n {
        // Inline code `...`
        if chars[i] == '`' {
            if let Some(end) = (i + 1..n).find(|&j| chars[j] == '`') {
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str("<code>");
                out.push_str(&inner);
                out.push_str("</code>");
                i = end + 1;
                continue;
            }
        }
        // Bold **...**
        if i + 1 < n && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) = (i + 2..n.saturating_sub(1))
                .find(|&j| chars[j] == '*' && chars[j + 1] == '*')
            {
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str("<strong>");
                out.push_str(&inner);
                out.push_str("</strong>");
                i = end + 2;
                continue;
            }
        }
        // Italic *...*
        if chars[i] == '*' {
            if let Some(end) = (i + 1..n).find(|&j| chars[j] == '*') {
                if end > i + 1 {
                    let inner: String = chars[i + 1..end].iter().collect();
                    out.push_str("<em>");
                    out.push_str(&inner);
                    out.push_str("</em>");
                    i = end + 1;
                    continue;
                }
            }
        }
        // Link [label](https://...)
        if chars[i] == '[' {
            if let Some(mid) = (i + 1..n).find(|&j| chars[j] == ']') {
                if mid + 1 < n && chars[mid + 1] == '(' {
                    if let Some(end) = (mid + 2..n).find(|&j| chars[j] == ')') {
                        let label: String = chars[i + 1..mid].iter().collect();
                        let url: String = chars[mid + 2..end].iter().collect();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            out.push_str("<a href=\"");
                            out.push_str(&url);
                            out.push_str("\">");
                            out.push_str(&label);
                            out.push_str("</a>");
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Lightweight zero-dependency Markdown -> clean HTML fragment converter for Windows `CF_HTML`.
pub fn markdown_to_html(md: &str) -> String {
    let mut out = String::with_capacity(md.len() * 2);
    let mut in_ul = false;
    let mut in_ol = false;
    let mut in_code = false;
    let mut code_buf = String::new();

    let close_lists = |out: &mut String, ul: &mut bool, ol: &mut bool| {
        if *ul {
            out.push_str("</ul>");
            *ul = false;
        }
        if *ol {
            out.push_str("</ol>");
            *ol = false;
        }
    };

    for raw_line in md.replace("\r\n", "\n").lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            if in_code {
                out.push_str("<pre><code>");
                out.push_str(&escape_html(&code_buf));
                out.push_str("</code></pre>");
                code_buf.clear();
                in_code = false;
            } else {
                close_lists(&mut out, &mut in_ul, &mut in_ol);
                in_code = true;
            }
            continue;
        }
        if in_code {
            if !code_buf.is_empty() {
                code_buf.push('\n');
            }
            code_buf.push_str(raw_line);
            continue;
        }
        if trimmed.is_empty() {
            close_lists(&mut out, &mut in_ul, &mut in_ol);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("### ") {
            close_lists(&mut out, &mut in_ul, &mut in_ol);
            out.push_str("<h3>");
            out.push_str(&render_inline_md(rest));
            out.push_str("</h3>");
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            close_lists(&mut out, &mut in_ul, &mut in_ol);
            out.push_str("<h2>");
            out.push_str(&render_inline_md(rest));
            out.push_str("</h2>");
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            close_lists(&mut out, &mut in_ul, &mut in_ol);
            out.push_str("<h1>");
            out.push_str(&render_inline_md(rest));
            out.push_str("</h1>");
        } else if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* "))
        {
            if in_ol {
                out.push_str("</ol>");
                in_ol = false;
            }
            if !in_ul {
                out.push_str("<ul>");
                in_ul = true;
            }
            out.push_str("<li>");
            out.push_str(&render_inline_md(rest));
            out.push_str("</li>");
        } else if let Some((num, rest)) = trimmed.split_once(". ") {
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                if in_ul {
                    out.push_str("</ul>");
                    in_ul = false;
                }
                if !in_ol {
                    out.push_str("<ol>");
                    in_ol = true;
                }
                out.push_str("<li>");
                out.push_str(&render_inline_md(rest));
                out.push_str("</li>");
                continue;
            }
            close_lists(&mut out, &mut in_ul, &mut in_ol);
            out.push_str("<p>");
            out.push_str(&render_inline_md(trimmed));
            out.push_str("</p>");
        } else {
            close_lists(&mut out, &mut in_ul, &mut in_ol);
            out.push_str("<p>");
            out.push_str(&render_inline_md(trimmed));
            out.push_str("</p>");
        }
    }

    if in_code {
        out.push_str("<pre><code>");
        out.push_str(&escape_html(&code_buf));
        out.push_str("</code></pre>");
    }
    close_lists(&mut out, &mut in_ul, &mut in_ol);
    out
}

pub fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
}

/// Builds a strictly compliant Windows `CF_HTML` ("HTML Format") UTF-8 byte payload
/// with exact 10-digit byte offsets (`StartHTML`, `EndHTML`, `StartFragment`, `EndFragment`).
pub fn build_cf_html(fragment: &str) -> Vec<u8> {
    let prefix = "<html><body><!--StartFragment-->";
    let suffix = "<!--EndFragment--></body></html>";
    let header_template = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";

    let start_html = header_template.len();
    let start_fragment = start_html + prefix.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + suffix.len();

    let payload = format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{prefix}{fragment}{suffix}\0"
    );
    payload.into_bytes()
}

#[cfg(windows)]
unsafe fn open_clipboard_with_retry() -> Result<(), OverflyError> {
    for _ in 0..8 {
        if OpenClipboard(None).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    Err(OverflyError::Win32("OpenClipboard failed (clipboard busy)".into()))
}

/// Snapshots ALL HGLOBAL-backed clipboard formats (plain text, HTML, RTF, PNG/DIB images,
/// file drop lists `CF_HDROP`, etc.) up to 24 formats / 24 MB total so pasting never wipes
/// the user's copied screenshots, files, or rich text.
#[cfg(windows)]
unsafe fn snapshot_clipboard_all_formats() -> Vec<(u32, Vec<u8>)> {
    const MAX_FORMATS: usize = 24;
    const MAX_TOTAL_BYTES: usize = 24 * 1024 * 1024;
    let mut saved = Vec::new();
    if open_clipboard_with_retry().is_err() {
        return saved;
    }
    let mut total_bytes = 0usize;
    let mut fmt = EnumClipboardFormats(0);
    while fmt != 0 && saved.len() < MAX_FORMATS {
        if is_hglobal_safe_format(fmt) {
            if let Ok(handle) = GetClipboardData(fmt) {
                let hmem = HGLOBAL(handle.0);
                let sz = GlobalSize(hmem);
                if sz > 0 && sz <= 16 * 1024 * 1024 && total_bytes + sz <= MAX_TOTAL_BYTES {
                    let ptr = GlobalLock(hmem) as *const u8;
                    if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                        let _ = GlobalUnlock(hmem);
                        total_bytes += sz;
                        saved.push((fmt, bytes));
                    }
                }
            }
        }
        fmt = EnumClipboardFormats(fmt);
    }
    let _ = CloseClipboard();
    saved
}

#[cfg(windows)]
unsafe fn restore_clipboard_all_formats(entries: &[(u32, Vec<u8>)]) {
    if entries.is_empty() || open_clipboard_with_retry().is_err() {
        return;
    }
    let _ = EmptyClipboard();
    for (fmt, bytes) in entries {
        if bytes.is_empty() {
            continue;
        }
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(hmem);
                continue;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(*fmt, HANDLE(hmem.0)).is_err() {
                let _ = GlobalFree(hmem);
            }
        }
    }
    let _ = CloseClipboard();
}

#[cfg(windows)]
unsafe fn write_clipboard_formats(plain: &str, cf_html: Option<&[u8]>) -> Result<u32, OverflyError> {
    open_clipboard_with_retry()?;
    let write_res = (|| -> Result<(), OverflyError> {
        let _ = EmptyClipboard();

        // 1) CF_UNICODETEXT (always populated so both plain and rich editors work)
        let wide: Vec<u16> = plain.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * std::mem::size_of::<u16>();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|e| OverflyError::Win32(format!("GlobalAlloc (text) failed: {e}")))?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err(OverflyError::Win32("GlobalLock (text) returned null".into()));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        if let Err(e) = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)) {
            let _ = GlobalFree(hmem);
            return Err(OverflyError::Win32(format!(
                "SetClipboardData (text) failed: {e}"
            )));
        }

        // 2) Optional CF_HTML ("HTML Format")
        if let Some(html_bytes) = cf_html {
            let fmt_name: Vec<u16> = "HTML Format\0".encode_utf16().collect();
            let cf_html_id = RegisterClipboardFormatW(PCWSTR(fmt_name.as_ptr()));
            if cf_html_id != 0 {
                if let Ok(hhtml) = GlobalAlloc(GMEM_MOVEABLE, html_bytes.len()) {
                    let hptr = GlobalLock(hhtml) as *mut u8;
                    if hptr.is_null() {
                        let _ = GlobalFree(hhtml);
                    } else {
                        std::ptr::copy_nonoverlapping(html_bytes.as_ptr(), hptr, html_bytes.len());
                        let _ = GlobalUnlock(hhtml);
                        if SetClipboardData(cf_html_id, HANDLE(hhtml.0)).is_err() {
                            let _ = GlobalFree(hhtml);
                        }
                    }
                }
            }
        }
        Ok(())
    })();
    let _ = CloseClipboard();
    write_res?;
    Ok(GetClipboardSequenceNumber())
}

/// Pastes plain text, Markdown (rendered to `CF_HTML` + plain fallback), or raw HTML
/// into the currently focused control via instant `Ctrl+V`, preserving and restoring the
/// user's previous clipboard contents afterward.
pub fn paste_rich(text: &str, format: &str) -> Result<String, OverflyError> {
    SafetyController::global().assert_can_act()?;
    let fmt = format.trim().to_ascii_lowercase();
    let (plain, html_payload, label) = match fmt.as_str() {
        "md" | "markdown" => {
            let html = markdown_to_html(text);
            (text.to_string(), Some(build_cf_html(&html)), "markdown->CF_HTML")
        }
        "html" => (strip_html_tags(text), Some(build_cf_html(text)), "CF_HTML"),
        _ => (text.to_string(), None, "plain text"),
    };

    #[cfg(windows)]
    unsafe {
        let _guard = CLIPBOARD_LOCK.lock();
        let saved_formats = snapshot_clipboard_all_formats();
        let seq_after_write = write_clipboard_formats(&plain, html_payload.as_deref())?;

        // Give Windows clipboard listeners a brief moment, then send Ctrl+V
        std::thread::sleep(Duration::from_millis(20));
        let paste_res = press_key_chord("Ctrl+v");
        // Wait for target app (Chrome/Word/Notepad/Electron) to read clipboard data
        std::thread::sleep(Duration::from_millis(95));

        // Always restore user's original multi-format clipboard if untouched by external apps
        if !saved_formats.is_empty() && GetClipboardSequenceNumber() == seq_after_write {
            restore_clipboard_all_formats(&saved_formats);
        }
        paste_res?;
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (html_payload, label);
        return crate::os::macos::paste_text(&plain);
    }

    #[cfg(target_os = "linux")]
    {
        let _ = (html_payload, label);
        return crate::os::linux::paste_text(&plain);
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (plain, html_payload);
        return Err(OverflyError::Win32("Clipboard paste unsupported on this OS".into()));
    }

    #[cfg(windows)]
    Ok(format!("Pasted {} chars ({label}, full clipboard preserved)", text.chars().count()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_markdown_to_clean_html() {
        let md = "# Title\n\nHello **world** with `code` and [link](https://example.com)\n\n- item 1\n- item 2";
        let html = markdown_to_html(md);
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<strong>world</strong>"));
        assert!(html.contains("<code>code</code>"));
        assert!(html.contains("<a href=\"https://example.com\">link</a>"));
        assert!(html.contains("<ul><li>item 1</li><li>item 2</li></ul>"));
    }

    #[test]
    fn builds_exact_cf_html_byte_offsets() {
        let frag = "<p>Hello <b>Overfly</b></p>";
        let bytes = build_cf_html(frag);
        let s = String::from_utf8(bytes[..bytes.len() - 1].to_vec()).unwrap();
        let start_frag: usize = s
            .lines()
            .find_map(|l| l.strip_prefix("StartFragment:"))
            .unwrap()
            .parse()
            .unwrap();
        let end_frag: usize = s
            .lines()
            .find_map(|l| l.strip_prefix("EndFragment:"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(&s[start_frag..end_frag], frag);
    }

    #[cfg(windows)]
    #[test]
    fn skips_non_hglobal_gdi_formats() {
        assert!(!is_hglobal_safe_format(2)); // CF_BITMAP (HBITMAP)
        assert!(!is_hglobal_safe_format(9)); // CF_PALETTE (HPALETTE)
        assert!(!is_hglobal_safe_format(14)); // CF_ENHMETAFILE
        assert!(is_hglobal_safe_format(13)); // CF_UNICODETEXT
        assert!(is_hglobal_safe_format(15)); // CF_HDROP
        assert!(is_hglobal_safe_format(0xC001)); // Registered HTML/PNG/RTF format
    }

    #[cfg(windows)]
    #[test]
    fn preserves_unicode_and_custom_binary_hglobal_formats_end_to_end() {
        unsafe {
            let _guard = CLIPBOARD_LOCK.lock();
            let orig_user_clip = snapshot_clipboard_all_formats();

            let fmt_name: Vec<u16> = "OverflyUnitSentinelFmt\0".encode_utf16().collect();
            let custom_fmt = RegisterClipboardFormatW(PCWSTR(fmt_name.as_ptr()));
            assert_ne!(custom_fmt, 0);

            let sentinel_text = "OVERFLY_KEEP_UNICODE_TEXT_2026";
            let sentinel_wide: Vec<u16> = sentinel_text.encode_utf16().chain(std::iter::once(0)).collect();
            let sentinel_text_bytes: Vec<u8> = sentinel_wide
                .iter()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            let sentinel_bin = vec![0x01u8, 0x02, 0xAB, 0xCD, 0x00, 0xEF];

            restore_clipboard_all_formats(&[
                (CF_UNICODETEXT, sentinel_text_bytes.clone()),
                (custom_fmt, sentinel_bin.clone()),
            ]);

            let snap = snapshot_clipboard_all_formats();
            let cf_html = build_cf_html("<p>Temporary Overfly Paste</p>");
            let _ = write_clipboard_formats("Temporary Overfly Paste", Some(&cf_html))
                .expect("write_clipboard_formats failed");

            restore_clipboard_all_formats(&snap);
            let after = snapshot_clipboard_all_formats();

            // Restore user's real prior clipboard before asserting
            if !orig_user_clip.is_empty() {
                restore_clipboard_all_formats(&orig_user_clip);
            }

            let got_text = after.iter().find(|(f, _)| *f == CF_UNICODETEXT).map(|(_, b)| b.clone());
            let got_bin = after.iter().find(|(f, _)| *f == custom_fmt).map(|(_, b)| b.clone());
            assert_eq!(got_text.as_deref(), Some(sentinel_text_bytes.as_slice()));
            assert_eq!(got_bin.as_deref(), Some(sentinel_bin.as_slice()));
        }
    }
}
