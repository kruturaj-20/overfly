//! Cross-OS Chrome / Edge / Brave / Electron DevTools Protocol (CDP) Auto-Bridge (v2).
//!
//! Works identically on Windows, macOS, and Linux with zero extra crate dependencies:
//! - Auto-discovers any Chromium/Electron debug port (`OVERFLY_CDP_PORT`, `9222`, `9223`, `9229`)
//! - Maintains a persistent RFC 6455 WebSocket connection pool with automatic reconnect
//! - Inspects visible interactive DOM nodes across open Shadow DOM & same-origin `<iframe>`s
//!   with ZERO DOM attribute mutation (`Symbol.for('overfly.cdp.nodes')`) + `Accessibility.getFullAXTree`
//! - Dispatches real trusted browser input (`Input.dispatchMouseEvent`, `Input.insertText`,
//!   `Input.dispatchKeyEvent` — `event.isTrusted === true`!)
//! - Uses a persistent user profile (`~/.overfly/cdp-profile`) so logins & sessions survive restarts.

use base64::Engine;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;

static CDP_POOL: Lazy<AsyncMutex<HashMap<String, CdpWsClient>>> =
    Lazy::new(|| AsyncMutex::new(HashMap::new()));

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpTab {
    pub id: String,
    pub title: String,
    pub url: String,
    pub ws_url: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpElement {
    pub index: usize,
    pub tag: String,
    pub role: String,
    pub text: String,
    pub placeholder: Option<String>,
    pub href: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpPageSnapshot {
    pub port: u16,
    pub tab_id: String,
    pub title: String,
    pub url: String,
    pub elements: Vec<CdpElement>,
    pub text_excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpStatus {
    pub connected: bool,
    pub port: Option<u16>,
    pub tab_count: usize,
    pub active_title: Option<String>,
    pub active_url: Option<String>,
}

fn candidate_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    if let Ok(env_port) = std::env::var("OVERFLY_CDP_PORT") {
        if let Ok(p) = env_port.trim().parse::<u16>() {
            if p > 0 {
                ports.push(p);
            }
        }
    }
    for p in [9222u16, 9223, 9229] {
        if !ports.contains(&p) {
            ports.push(p);
        }
    }
    ports
}

async fn fetch_tabs_on_port(port: u16) -> Result<Vec<CdpTab>, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(120))
        .timeout(Duration::from_millis(260))
        .build()
        .map_err(|e| format!("CDP HTTP client error: {e}"))?;

    let url = format!("http://127.0.0.1:{port}/json/list");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("CDP port {port} unreachable: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("CDP port {port} returned {}", resp.status()));
    }
    let items: Vec<Value> = resp
        .json()
        .await
        .map_err(|e| format!("Invalid CDP JSON on port {port}: {e}"))?;

    let mut tabs = Vec::new();
    for item in items {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "page" {
            continue;
        }
        let ws = item
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if ws.is_empty() {
            continue;
        }
        let tab_url = item
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if tab_url.starts_with("devtools://") || tab_url.starts_with("chrome-extension://") {
            continue;
        }
        tabs.push(CdpTab {
            id: item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            url: tab_url,
            ws_url: ws,
            port,
        });
    }
    Ok(tabs)
}

/// Probes the connected Overfly Browser Extension first (`127.0.0.1:17373`), then local
/// Chrome/Edge/Electron remote-debugging ports (`<150 ms` when closed).
pub async fn probe_cdp() -> CdpStatus {
    if let Some(ext_status) = crate::ext_bridge::probe_extension().await {
        return ext_status;
    }
    for port in candidate_ports() {
        if let Ok(tabs) = fetch_tabs_on_port(port).await {
            if !tabs.is_empty() {
                let first = &tabs[0];
                return CdpStatus {
                    connected: true,
                    port: Some(port),
                    tab_count: tabs.len(),
                    active_title: Some(first.title.clone()),
                    active_url: Some(first.url.clone()),
                };
            }
        }
    }
    CdpStatus {
        connected: false,
        port: None,
        tab_count: 0,
        active_title: None,
        active_url: None,
    }
}

pub async fn list_tabs() -> Result<Vec<CdpTab>, String> {
    if crate::ext_bridge::is_extension_connected().await {
        if let Ok(tabs) = crate::ext_bridge::list_tabs().await {
            if !tabs.is_empty() {
                return Ok(tabs);
            }
        }
    }
    for port in candidate_ports() {
        if let Ok(tabs) = fetch_tabs_on_port(port).await {
            if !tabs.is_empty() {
                return Ok(tabs);
            }
        }
    }
    Err("No browser connected. Load the Overfly Chrome/Edge extension (browser-extension/) OR launch Chrome with CDP (--remote-debugging-port=9222).".into())
}

/// Strictly validates that a browser URL uses `http://` or `https://` with no whitespace or
/// control characters (rejects `javascript:`, `file://`, `chrome://`, `edge://`, `data:`, etc.).
pub fn validate_http_url(raw_url: &str) -> Result<&str, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Invalid URL: empty or contains whitespace/control characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("Only http:// and https:// URLs are allowed".into());
    }
    Ok(trimmed)
}

async fn resolve_tab(tab_id: Option<&str>) -> Result<CdpTab, String> {
    let tabs = list_tabs().await?;
    if let Some(wanted) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
        return tabs
            .into_iter()
            .find(|t| t.id == wanted)
            .ok_or_else(|| {
                format!("Browser tab '{wanted}' not found — call browser_list_tabs to list open tabs")
            });
    }
    tabs.into_iter()
        .find(|t| !t.url.starts_with("chrome://") && !t.url.starts_with("edge://"))
        .ok_or_else(|| "No active web tab found on CDP".to_string())
}

async fn resolve_tab_any(tab_id: Option<&str>) -> Result<CdpTab, String> {
    let tabs = list_tabs().await?;
    if let Some(wanted) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
        return tabs
            .into_iter()
            .find(|t| t.id == wanted)
            .ok_or_else(|| {
                format!("Browser tab '{wanted}' not found — call browser_list_tabs to list open tabs")
            });
    }
    if let Some(web) = tabs
        .iter()
        .find(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
    {
        return Ok(web.clone());
    }
    tabs.into_iter()
        .next()
        .ok_or_else(|| "No browser tabs open on CDP".to_string())
}

// =============================================================================
// Minimal, zero-dependency RFC 6455 WebSocket client + SHA-1 for localhost CDP
// =============================================================================

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub fn ws_accept_key(client_key: &str) -> String {
    let combined = format!("{client_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = sha1_digest(combined.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(digest)
}

pub(crate) fn encode_ws_masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask: [u8; 4] = [0x4F, 0x76, 0x66, 0x33]; // "Ovf3"
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    frame
}

fn parse_ws_url(ws_url: &str) -> Result<(String, String), String> {
    let rest = ws_url
        .strip_prefix("ws://")
        .ok_or_else(|| format!("Unsupported CDP WebSocket URL: {ws_url}"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    Ok((host_port.to_string(), path.to_string()))
}

struct CdpWsClient {
    stream: TcpStream,
    next_id: u64,
}

impl CdpWsClient {
    async fn connect(ws_url: &str) -> Result<Self, String> {
        let (host_port, path) = parse_ws_url(ws_url)?;
        let mut stream = tokio::time::timeout(
            Duration::from_millis(1200),
            TcpStream::connect(&host_port),
        )
        .await
        .map_err(|_| format!("Timed out connecting to CDP {host_port}"))?
        .map_err(|e| format!("Failed connecting to CDP {host_port}: {e}"))?;

        let client_key = "b3ZlcmZseS1jZHAtdjM=";
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {client_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("CDP WS handshake write failed: {e}"))?;

        // Read HTTP 101 header line-by-line until \r\n\r\n
        let mut header_buf = Vec::with_capacity(512);
        let mut byte = [0u8; 1];
        loop {
            tokio::time::timeout(Duration::from_millis(1200), stream.read_exact(&mut byte))
                .await
                .map_err(|_| "CDP WS handshake timed out".to_string())?
                .map_err(|e| format!("CDP WS handshake read failed: {e}"))?;
            header_buf.push(byte[0]);
            if header_buf.ends_with(b"\r\n\r\n") || header_buf.len() > 8192 {
                break;
            }
        }
        let header_str = String::from_utf8_lossy(&header_buf);
        if !header_str.contains("101") {
            return Err(format!(
                "CDP WebSocket rejected upgrade: {}",
                header_str.lines().next().unwrap_or("")
            ));
        }
        let expected_accept = ws_accept_key(client_key);
        if !header_str.contains(&expected_accept) {
            return Err("CDP WebSocket handshake failed Sec-WebSocket-Accept validation".into());
        }

        Ok(Self { stream, next_id: 1 })
    }

    async fn send_command(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({ "id": id, "method": method, "params": params }).to_string();
        let frame = encode_ws_masked_frame(0x1, payload.as_bytes());
        self.stream
            .write_all(&frame)
            .await
            .map_err(|e| format!("CDP send failed: {e}"))?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(format!("CDP command '{method}' timed out"));
            }
            let text = tokio::time::timeout(remaining, self.read_text_message())
                .await
                .map_err(|_| format!("CDP command '{method}' timed out"))??;

            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if val.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = val.get("error") {
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("CDP error");
                    return Err(format!("CDP {method}: {msg}"));
                }
                return Ok(val.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    async fn read_text_message(&mut self) -> Result<String, String> {
        let mut assembled = Vec::new();
        loop {
            let mut hdr = [0u8; 2];
            self.stream
                .read_exact(&mut hdr)
                .await
                .map_err(|e| format!("CDP read failed: {e}"))?;
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0F;
            let masked = (hdr[1] & 0x80) != 0;
            let mut payload_len = (hdr[1] & 0x7F) as u64;

            if payload_len == 126 {
                let mut b = [0u8; 2];
                self.stream
                    .read_exact(&mut b)
                    .await
                    .map_err(|e| format!("CDP len16 read failed: {e}"))?;
                payload_len = u16::from_be_bytes(b) as u64;
            } else if payload_len == 127 {
                let mut b = [0u8; 8];
                self.stream
                    .read_exact(&mut b)
                    .await
                    .map_err(|e| format!("CDP len64 read failed: {e}"))?;
                payload_len = u64::from_be_bytes(b);
            }

            if payload_len > 16 * 1024 * 1024 {
                return Err("CDP frame exceeded 16 MB limit".into());
            }

            let mut mask = [0u8; 4];
            if masked {
                self.stream
                    .read_exact(&mut mask)
                    .await
                    .map_err(|e| format!("CDP mask read failed: {e}"))?;
            }

            let mut body = vec![0u8; payload_len as usize];
            if payload_len > 0 {
                self.stream
                    .read_exact(&mut body)
                    .await
                    .map_err(|e| format!("CDP body read failed: {e}"))?;
            }
            if masked {
                for (i, b) in body.iter_mut().enumerate() {
                    *b ^= mask[i & 3];
                }
            }

            match opcode {
                0x8 => return Err("CDP connection closed by browser".into()),
                0x9 => {
                    // Respond to ping with masked pong
                    let pong = encode_ws_masked_frame(0xA, &body);
                    let _ = self.stream.write_all(&pong).await;
                    continue;
                }
                0xA => continue,
                0x1 | 0x0 => {
                    assembled.extend_from_slice(&body);
                    if fin {
                        return String::from_utf8(assembled)
                            .map_err(|e| format!("CDP UTF-8 error: {e}"));
                    }
                }
                _ => continue,
            }
        }
    }
}

/// Sends a batch of CDP commands over a pooled persistent WebSocket connection to `ws_url`,
/// automatically reconnecting once if a cached socket was closed by Chrome.
async fn send_cdp_batch(ws_url: &str, commands: &[(&str, Value)]) -> Result<Vec<Value>, String> {
    for attempt in 0..2 {
        let mut client = {
            let mut pool = CDP_POOL.lock().await;
            pool.remove(ws_url)
        };
        let from_cache = client.is_some();
        if client.is_none() {
            client = Some(CdpWsClient::connect(ws_url).await?);
        }
        let mut ws = client.expect("client initialized");

        let mut results = Vec::with_capacity(commands.len());
        let mut failed: Option<String> = None;
        for (method, params) in commands {
            match ws.send_command(method, params.clone()).await {
                Ok(v) => results.push(v),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }

        if let Some(err) = failed {
            if from_cache && attempt == 0 {
                // Cached socket went stale (tab reloaded/restarted) — reconnect transparently once
                continue;
            }
            return Err(err);
        }

        let mut pool = CDP_POOL.lock().await;
        if pool.len() >= 8 {
            pool.clear();
        }
        pool.insert(ws_url.to_string(), ws);
        return Ok(results);
    }
    Err("CDP connection failed after reconnect retry".into())
}

async fn send_cdp(ws_url: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut out = send_cdp_batch(ws_url, &[(method, params)]).await?;
    Ok(out.pop().unwrap_or(Value::Null))
}

async fn eval_json(ws_url: &str, expression: &str) -> Result<Value, String> {
    let res = send_cdp(
        ws_url,
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": true,
        }),
    )
    .await?;
    if let Some(exc) = res.get("exceptionDetails") {
        let msg = exc
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("Page script exception");
        return Err(format!("CDP script error: {msg}"));
    }
    Ok(res
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

fn build_trusted_click_commands(cx: f64, cy: f64) -> Vec<(&'static str, Value)> {
    vec![
        (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseMoved",
                "x": cx,
                "y": cy,
                "button": "none",
                "buttons": 0,
                "clickCount": 0,
            }),
        ),
        (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": cx,
                "y": cy,
                "button": "left",
                "buttons": 1,
                "clickCount": 1,
            }),
        ),
        (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": cx,
                "y": cy,
                "button": "left",
                "buttons": 0,
                "clickCount": 1,
            }),
        ),
    ]
}

fn build_trusted_clear_commands() -> Vec<(&'static str, Value)> {
    vec![
        (
            "Input.dispatchKeyEvent",
            json!({
                "type": "rawKeyDown",
                "key": "a",
                "code": "KeyA",
                "windowsVirtualKeyCode": 65,
                "nativeVirtualKeyCode": 65,
                "modifiers": 2,
            }),
        ),
        (
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": "a",
                "code": "KeyA",
                "windowsVirtualKeyCode": 65,
                "nativeVirtualKeyCode": 65,
                "modifiers": 2,
            }),
        ),
        (
            "Input.dispatchKeyEvent",
            json!({
                "type": "rawKeyDown",
                "key": "Backspace",
                "code": "Backspace",
                "windowsVirtualKeyCode": 8,
                "nativeVirtualKeyCode": 8,
            }),
        ),
        (
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": "Backspace",
                "code": "Backspace",
                "windowsVirtualKeyCode": 8,
                "nativeVirtualKeyCode": 8,
            }),
        ),
    ]
}

fn build_trusted_type_commands(text: &str, submit: bool) -> Vec<(&'static str, Value)> {
    let mut cmds = Vec::new();
    if !text.is_empty() {
        cmds.push(("Input.insertText", json!({ "text": text })));
    }
    if submit {
        // Chromium requires rawKeyDown -> char -> keyUp for trusted Enter <form> submission!
        cmds.push((
            "Input.dispatchKeyEvent",
            json!({
                "type": "rawKeyDown",
                "key": "Enter",
                "code": "Enter",
                "windowsVirtualKeyCode": 13,
                "nativeVirtualKeyCode": 13,
                "text": "\r",
                "unmodifiedText": "\r",
            }),
        ));
        cmds.push((
            "Input.dispatchKeyEvent",
            json!({
                "type": "char",
                "key": "Enter",
                "code": "Enter",
                "windowsVirtualKeyCode": 13,
                "nativeVirtualKeyCode": 13,
                "text": "\r",
                "unmodifiedText": "\r",
            }),
        ));
        cmds.push((
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": "Enter",
                "code": "Enter",
                "windowsVirtualKeyCode": 13,
                "nativeVirtualKeyCode": 13,
            }),
        ));
    }
    cmds
}

const INSPECT_DOM_JS: &str = r#"(() => {
  const INTERACTIVE = 'a[href], button, input, textarea, select, [role="button"], [role="link"], [role="textbox"], [role="searchbox"], [role="tab"], [role="menuitem"], [role="checkbox"], [role="switch"], [contenteditable="true"], [tabindex]:not([tabindex="-1"])';
  const REGISTRY_KEY = Symbol.for('overfly.cdp.nodes');
  const refs = [];
  const collected = [];
  const seen = new Set();

  function walkRoot(root, win, offX, offY, depth) {
    if (!root || collected.length >= 120 || depth > 5) return;
    let nodes = [];
    try { nodes = root.querySelectorAll(INTERACTIVE); } catch { return; }
    for (const el of nodes) {
      if (collected.length >= 120) break;
      if (seen.has(el)) continue;
      seen.add(el);
      const rect = el.getBoundingClientRect();
      if (rect.width < 6 || rect.height < 6) continue;
      const vx = offX + rect.left;
      const vy = offY + rect.top;
      if (vy + rect.height < 0 || vy > window.innerHeight + 80) continue;
      if (vx + rect.width < 0 || vx > window.innerWidth + 80) continue;
      const st = win.getComputedStyle(el);
      if (st.visibility === 'hidden' || st.display === 'none' || Number(st.opacity) === 0) continue;

      const idx = collected.length;
      refs.push({ el, frameWin: win });
      const text = (
        el.getAttribute('aria-label') ||
        el.innerText ||
        el.value ||
        el.getAttribute('title') ||
        el.getAttribute('placeholder') ||
        ''
      ).replace(/\s+/g, ' ').trim().slice(0, 80);
      collected.push({
        index: idx,
        tag: (el.tagName || '').toLowerCase(),
        role: (el.getAttribute('role') || el.getAttribute('type') || el.tagName || '').toLowerCase(),
        text,
        placeholder: el.getAttribute('placeholder') || null,
        href: el.getAttribute('href') ? String(el.getAttribute('href')).slice(0, 120) : null,
        x: Math.round(vx + rect.width / 2),
        y: Math.round(vy + rect.height / 2),
        width: Math.round(rect.width),
        height: Math.round(rect.height),
      });
    }
    try {
      for (const host of root.querySelectorAll('*')) {
        if (collected.length >= 120) break;
        if (host.shadowRoot) {
          walkRoot(host.shadowRoot, win, offX, offY, depth + 1);
        }
        if (host.tagName === 'IFRAME') {
          try {
            const subDoc = host.contentDocument;
            const subWin = host.contentWindow;
            if (subDoc && subWin) {
              const fRect = host.getBoundingClientRect();
              if (fRect.width >= 10 && fRect.height >= 10) {
                walkRoot(subDoc, subWin, offX + fRect.left, offY + fRect.top, depth + 1);
              }
            }
          } catch {}
        }
      }
    } catch {}
  }

  walkRoot(document, window, 0, 0, 0);
  globalThis[REGISTRY_KEY] = refs;
  const bodyText = (document.body && document.body.innerText ? document.body.innerText : '')
    .replace(/\s+\n/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim()
    .slice(0, 2600);
  return {
    title: document.title || '',
    url: location.href || '',
    elements: collected,
    text_excerpt: bodyText,
  };
})()"#;

fn build_locate_node_js(index: usize, select_text: bool) -> String {
    let select_block = if select_text {
        r#"
          if (typeof el.focus === 'function') el.focus();
          if (el.isContentEditable) {
            try {
              const range = el.ownerDocument.createRange();
              range.selectNodeContents(el);
              const sel = entry.frameWin.getSelection();
              sel?.removeAllRanges();
              sel?.addRange(range);
            } catch {}
          } else if (typeof el.select === 'function') {
            try { el.select(); } catch {}
          }
        "#
    } else {
        ""
    };
    format!(
        r#"(() => {{
          const refs = globalThis[Symbol.for('overfly.cdp.nodes')];
          const entry = Array.isArray(refs) ? refs[{index}] : null;
          if (!entry || !entry.el || !entry.el.isConnected) {{
            return {{ ok: false, error: 'Element cdp:{index} not found or detached — call browser_inspect again' }};
          }}
          const el = entry.el;
          el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
          let offX = 0, offY = 0, curWin = entry.frameWin || window;
          try {{
            while (curWin && curWin !== window && curWin.frameElement) {{
              const fr = curWin.frameElement.getBoundingClientRect();
              offX += fr.left;
              offY += fr.top;
              curWin = curWin.parent;
            }}
          }} catch {{}}
          const rect = el.getBoundingClientRect();
          if (rect.width <= 0 || rect.height <= 0) {{
            return {{ ok: false, error: 'Element cdp:{index} is hidden or zero-sized' }};
          }}
          {select_block}
          const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.getAttribute('placeholder') || el.tagName || '').replace(/\s+/g, ' ').trim().slice(0, 60);
          return {{
            ok: true,
            x: offX + rect.left + rect.width / 2,
            y: offY + rect.top + rect.height / 2,
            label
          }};
        }})()"#
    )
}

/// Best-effort bounded `Accessibility.getFullAXTree` summary appended to `text_excerpt` when
/// DOM text is sparse (e.g. canvas/ARIA web apps).
async fn fetch_ax_landmark_summary(ws_url: &str) -> Option<String> {
    let res = send_cdp(ws_url, "Accessibility.getFullAXTree", json!({ "depth": 5 })).await.ok()?;
    let nodes = res.get("nodes").and_then(Value::as_array)?;
    let mut hints = Vec::new();
    for node in nodes.iter().take(160) {
        if node.get("ignored").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let role = node
            .get("role")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !matches!(
            role,
            "button" | "link" | "textbox" | "searchbox" | "tab" | "menuitem" | "heading" | "dialog"
        ) {
            continue;
        }
        let name = node
            .get("name")
            .and_then(|n| n.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !name.is_empty() {
            hints.push(format!("{role}: \"{}\"", name.chars().take(48).collect::<String>()));
            if hints.len() >= 18 {
                break;
            }
        }
    }
    if hints.is_empty() {
        None
    } else {
        Some(format!("AX landmarks: {}", hints.join(" | ")))
    }
}

fn assert_tab_url_scriptable(url: &str) -> Result<(), String> {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(());
    }
    Err(format!(
        "Blocked browser DOM inspection/interaction on non-web URL '{}': only http:// and https:// pages are allowed",
        url.chars().take(80).collect::<String>()
    ))
}

/// Inspects the active browser tab via connected Overfly Extension or pooled CDP, returning
/// all visible interactive DOM nodes (including open Shadow DOM + same-origin `<iframe>`s,
/// with zero DOM mutation) + page text.
pub async fn inspect_page(tab_id: Option<&str>) -> Result<CdpPageSnapshot, String> {
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::inspect_page(tab_id).await;
    }
    let tab = resolve_tab_any(tab_id).await?;
    assert_tab_url_scriptable(&tab.url)?;
    let val = eval_json(&tab.ws_url, INSPECT_DOM_JS).await?;
    let elements: Vec<CdpElement> = serde_json::from_value(
        val.get("elements").cloned().unwrap_or_else(|| json!([])),
    )
    .unwrap_or_default();
    let mut text_excerpt = val
        .get("text_excerpt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if elements.len() < 12 || text_excerpt.len() < 120 {
        if let Some(ax_summary) = fetch_ax_landmark_summary(&tab.ws_url).await {
            if !text_excerpt.is_empty() {
                text_excerpt.push_str("\n\n");
            }
            text_excerpt.push_str(&ax_summary);
        }
    }
    Ok(CdpPageSnapshot {
        port: tab.port,
        tab_id: tab.id,
        title: val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&tab.title)
            .to_string(),
        url: val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(&tab.url)
            .to_string(),
        elements,
        text_excerpt,
    })
}

/// Clicks an interactive DOM element previously indexed by `inspect_page` using REAL trusted
/// CDP `Input.dispatchMouseEvent` (`mouseMoved -> mousePressed -> mouseReleased`, `isTrusted === true`).
pub async fn click_element(index: usize, tab_id: Option<&str>) -> Result<String, String> {
    crate::win::safety::SafetyController::global()
        .assert_can_act()
        .map_err(|e| e.to_string())?;
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::click_element(index, tab_id).await;
    }
    let tab = resolve_tab_any(tab_id).await?;
    assert_tab_url_scriptable(&tab.url)?;
    let val = eval_json(&tab.ws_url, &build_locate_node_js(index, false)).await?;
    if val.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("CDP click failed")
            .to_string());
    }
    let cx = val.get("x").and_then(Value::as_f64).ok_or("Missing x coordinate")?;
    let cy = val.get("y").and_then(Value::as_f64).ok_or("Missing y coordinate")?;
    let label = val.get("label").and_then(Value::as_str).unwrap_or("element");

    let click_cmds = build_trusted_click_commands(cx, cy);
    send_cdp_batch(&tab.ws_url, &click_cmds).await?;
    Ok(format!(
        "Trusted-clicked DOM element [cdp:{index}] \"{label}\" at ({:.0}, {:.0})",
        cx, cy
    ))
}

/// Switches the active browser tab by `tab_id` via the connected Overfly Browser Extension or
/// native CDP (`/json/activate/{id}` + `Page.bringToFront`).
pub async fn switch_tab(tab_id: &str) -> Result<String, String> {
    crate::win::safety::SafetyController::global()
        .assert_can_act()
        .map_err(|e| e.to_string())?;
    let trimmed = tab_id.trim();
    if trimmed.is_empty() {
        return Err("switch_tab requires a non-empty tab_id".into());
    }
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::switch_tab(trimmed).await;
    }
    let tab = resolve_tab_any(Some(trimmed)).await?;
    if let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(200))
        .timeout(Duration::from_millis(500))
        .build()
    {
        let _ = client
            .get(format!("http://127.0.0.1:{}/json/activate/{}", tab.port, tab.id))
            .send()
            .await;
    }
    let _ = send_cdp(&tab.ws_url, "Page.bringToFront", json!({})).await;
    Ok(format!(
        "Switched to browser tab {} (\"{}\" — {})",
        tab.id, tab.title, tab.url
    ))
}

/// Opens a new browser tab to a strict `http://` or `https://` URL via the connected Overfly
/// Browser Extension or native CDP (`Target.createTarget` with `/json/new` fallback).
pub async fn new_tab(url: &str) -> Result<CdpTab, String> {
    crate::win::safety::SafetyController::global()
        .assert_can_act()
        .map_err(|e| e.to_string())?;
    let trimmed = validate_http_url(url)?;
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::new_tab(trimmed).await;
    }
    let existing = list_tabs().await?;
    let port = existing
        .first()
        .map(|t| t.port)
        .ok_or_else(|| "No browser connected on CDP".to_string())?;

    let mut created_id: Option<String> = None;
    if let Some(first) = existing.first() {
        if let Ok(res) = send_cdp(
            &first.ws_url,
            "Target.createTarget",
            json!({ "url": trimmed }),
        )
        .await
        {
            if let Some(id) = res.get("targetId").and_then(Value::as_str) {
                if !id.is_empty() {
                    created_id = Some(id.to_string());
                }
            }
        }
    }

    if created_id.is_none() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(250))
            .timeout(Duration::from_millis(1200))
            .build()
            .map_err(|e| format!("CDP HTTP client error: {e}"))?;
        let new_url = format!("http://127.0.0.1:{port}/json/new?{trimmed}");
        let resp = match client.put(&new_url).send().await {
            Ok(r) if r.status().is_success() => r,
            _ => client
                .get(&new_url)
                .send()
                .await
                .map_err(|e| format!("CDP new_tab failed: {e}"))?,
        };
        if !resp.status().is_success() {
            return Err(format!("CDP /json/new returned HTTP {}", resp.status()));
        }
        if let Ok(val) = resp.json::<Value>().await {
            created_id = val.get("id").and_then(Value::as_str).map(ToOwned::to_owned);
        }
    }

    tokio::time::sleep(Duration::from_millis(180)).await;
    let tabs = fetch_tabs_on_port(port).await?;
    let tab = if let Some(ref cid) = created_id {
        tabs.iter()
            .find(|t| t.id == *cid)
            .cloned()
            .or_else(|| tabs.iter().find(|t| t.url == trimmed).cloned())
            .or_else(|| tabs.into_iter().next())
    } else {
        tabs.iter()
            .find(|t| t.url == trimmed)
            .cloned()
            .or_else(|| tabs.into_iter().next())
    }
    .ok_or_else(|| "Opened tab could not be located via CDP".to_string())?;

    let _ = send_cdp(&tab.ws_url, "Page.bringToFront", json!({})).await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(2400);
    while tokio::time::Instant::now() < deadline {
        if let Ok(state) = eval_json(&tab.ws_url, "document.readyState").await {
            if state.as_str() == Some("complete") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    Ok(tab)
}

/// Focuses a DOM input/textarea/contenteditable via real trusted click, optionally clears
/// existing text (select-all + Backspace) when `clear` is `true`, and inserts text via CDP
/// `Input.insertText` (works in React, ProseMirror, Monaco, Gmail, Slack) with optional trusted
/// `Enter` `Input.dispatchKeyEvent`.
pub async fn type_into_element(
    index: usize,
    text: &str,
    submit: bool,
    clear: bool,
    tab_id: Option<&str>,
) -> Result<String, String> {
    crate::win::safety::SafetyController::global()
        .assert_can_act()
        .map_err(|e| e.to_string())?;
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::type_into_element(index, text, submit, clear, tab_id).await;
    }
    let tab = resolve_tab_any(tab_id).await?;
    assert_tab_url_scriptable(&tab.url)?;
    let val = eval_json(&tab.ws_url, &build_locate_node_js(index, clear)).await?;
    if val.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("CDP type failed")
            .to_string());
    }
    let cx = val.get("x").and_then(Value::as_f64).ok_or("Missing x coordinate")?;
    let cy = val.get("y").and_then(Value::as_f64).ok_or("Missing y coordinate")?;

    let mut cmds = build_trusted_click_commands(cx, cy);
    if clear {
        // Select-all + Backspace so typing replaces cleanly rather than appending to pre-filled inputs
        cmds.push((
            "Runtime.evaluate",
            json!({
                "expression": build_locate_node_js(index, true),
                "returnByValue": true,
            }),
        ));
        cmds.extend(build_trusted_clear_commands());
    }
    cmds.extend(build_trusted_type_commands(text, submit));
    send_cdp_batch(&tab.ws_url, &cmds).await?;

    Ok(format!(
        "Trusted-typed into [cdp:{index}]{}{}",
        if clear { " (cleared first)" } else { "" },
        if submit { " and pressed Enter" } else { "" }
    ))
}

/// Navigates the active browser tab directly via CDP `Page.navigate` and waits cleanly for
/// document readiness (up to 3.2 s) instead of returning on an unloaded blank page.
pub async fn navigate(url: &str, tab_id: Option<&str>) -> Result<String, String> {
    crate::win::safety::SafetyController::global()
        .assert_can_act()
        .map_err(|e| e.to_string())?;
    let trimmed = validate_http_url(url)?;
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::navigate(trimmed, tab_id).await;
    }
    let tab = resolve_tab_any(tab_id).await?;
    let _ = send_cdp_batch(
        &tab.ws_url,
        &[
            ("Page.enable", json!({})),
            ("Page.navigate", json!({ "url": trimmed })),
        ],
    )
    .await?;

    // Event-driven readiness poll (returns immediately once readyState hits complete)
    let deadline = tokio::time::Instant::now() + Duration::from_millis(3200);
    tokio::time::sleep(Duration::from_millis(160)).await;
    while tokio::time::Instant::now() < deadline {
        if let Ok(state) = eval_json(&tab.ws_url, "document.readyState").await {
            if state.as_str() == Some("complete") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    Ok(format!("Navigated browser tab to {trimmed}"))
}

/// Reads clean visible page text + title + URL from the active CDP or Extension tab.
pub async fn read_page_text(tab_id: Option<&str>) -> Result<String, String> {
    if crate::ext_bridge::is_extension_connected().await {
        return crate::ext_bridge::read_page_text(tab_id).await;
    }
    let tab = resolve_tab(tab_id).await.or(resolve_tab_any(tab_id).await)?;
    assert_tab_url_scriptable(&tab.url)?;
    let val = eval_json(
        &tab.ws_url,
        r#"(() => ({
            title: document.title || '',
            url: location.href || '',
            text: (document.body?.innerText || '').replace(/\n{3,}/g, '\n\n').trim().slice(0, 6000)
        }))()"#,
    )
    .await?;
    let title = val.get("title").and_then(Value::as_str).unwrap_or("");
    let url = val.get("url").and_then(Value::as_str).unwrap_or("");
    let text = val.get("text").and_then(Value::as_str).unwrap_or("");
    Ok(format!("Title: {title}\nURL: {url}\n\n{text}"))
}

/// Resolves a persistent profile folder (`~/.overfly/cdp-profile`) so cookies, logins, and
/// extensions survive reboots instead of resetting inside OS temp storage.
pub fn resolve_persistent_cdp_profile() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    match home {
        Some(h) => h.join(".overfly").join("cdp-profile"),
        None => std::env::temp_dir().join("overfly-cdp-profile"),
    }
}

/// Launches Chrome / Edge / Brave with `--remote-debugging-port=9222` using Overfly's
/// persistent profile directory so CDP attaches reliably even if normal Chrome is already open.
pub fn launch_browser_with_cdp(
    browser: Option<&str>,
    start_url: Option<&str>,
) -> Result<String, String> {
    let profile_dir = resolve_persistent_cdp_profile();
    let _ = std::fs::create_dir_all(&profile_dir);
    let profile_arg = format!("--user-data-dir={}", profile_dir.display());
    let url = start_url
        .map(str::trim)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .unwrap_or("https://www.google.com");

    let preferred = browser.unwrap_or("chrome").trim().to_ascii_lowercase();

    #[cfg(target_os = "windows")]
    let candidates: Vec<&str> = match preferred.as_str() {
        "edge" | "msedge" => vec![
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            "msedge.exe",
        ],
        "brave" => vec![
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
            "brave.exe",
        ],
        _ => vec![
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            "chrome.exe",
        ],
    };

    #[cfg(target_os = "macos")]
    let candidates: Vec<&str> = match preferred.as_str() {
        "edge" | "msedge" => vec![
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ],
        "brave" => vec![
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ],
        _ => vec![
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ],
    };

    #[cfg(target_os = "linux")]
    let candidates: Vec<&str> = match preferred.as_str() {
        "edge" | "msedge" => vec!["microsoft-edge", "microsoft-edge-stable"],
        "brave" => vec!["brave-browser", "brave"],
        _ => vec!["google-chrome", "chromium", "chromium-browser", "microsoft-edge"],
    };

    for exe in candidates {
        if (exe.contains('\\') || exe.starts_with('/')) && !std::path::Path::new(exe).exists() {
            continue;
        }
        if std::process::Command::new(exe)
            .args([
                "--remote-debugging-port=9222",
                &profile_arg,
                "--no-first-run",
                "--no-default-browser-check",
                url,
            ])
            .spawn()
            .is_ok()
        {
            return Ok(format!(
                "Launched browser with CDP enabled on port 9222 ({url})"
            ));
        }
    }

    Err("Could not find Chrome, Edge, or Brave executable to launch with CDP.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_websocket_accept_key_matches_official_vector() {
        // Official RFC 6455 Section 1.3 test vector
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn encodes_masked_ws_frames_for_small_and_medium_payloads() {
        let small = encode_ws_masked_frame(0x1, b"hello");
        assert_eq!(small[0], 0x81);
        assert_eq!(small[1], 0x80 | 5);
        assert_eq!(small.len(), 2 + 4 + 5);

        let medium = encode_ws_masked_frame(0x1, &vec![b'a'; 300]);
        assert_eq!(medium[0], 0x81);
        assert_eq!(medium[1], 0x80 | 126);
        assert_eq!(u16::from_be_bytes([medium[2], medium[3]]), 300);
        assert_eq!(medium.len(), 4 + 4 + 300);
    }

    #[test]
    fn builds_trusted_cdp_input_and_avoids_dom_mutation() {
        assert!(
            !INSPECT_DOM_JS.contains("data-overfly-id"),
            "CDP inspection must never mutate target webpage DOM attributes"
        );
        assert!(INSPECT_DOM_JS.contains("IFRAME"));

        let clicks = build_trusted_click_commands(320.5, 180.0);
        assert_eq!(clicks.len(), 3);
        assert_eq!(clicks[0].0, "Input.dispatchMouseEvent");
        assert_eq!(clicks[0].1["type"], "mouseMoved");
        assert_eq!(clicks[1].1["type"], "mousePressed");
        assert_eq!(clicks[2].1["type"], "mouseReleased");

        let typed = build_trusted_type_commands("hello", true);
        assert_eq!(typed.len(), 4);
        assert_eq!(typed[0].0, "Input.insertText");
        assert_eq!(typed[0].1["text"], "hello");
        assert_eq!(typed[1].0, "Input.dispatchKeyEvent");
        assert_eq!(typed[1].1["type"], "rawKeyDown");
        assert_eq!(typed[1].1["windowsVirtualKeyCode"], 13);
        assert_eq!(typed[2].1["type"], "char");
        assert_eq!(typed[3].1["type"], "keyUp");

        let clear_cmds = build_trusted_clear_commands();
        assert_eq!(clear_cmds.len(), 4);
        assert_eq!(clear_cmds[0].1["key"], "a");
        assert_eq!(clear_cmds[0].1["modifiers"], 2);
        assert_eq!(clear_cmds[2].1["key"], "Backspace");

        assert!(validate_http_url("https://example.com/path?q=1").is_ok());
        assert!(validate_http_url("http://127.0.0.1:3000").is_ok());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///C:/Windows/win.ini").is_err());
        assert!(validate_http_url("chrome://settings").is_err());
        assert!(validate_http_url("https://bad url.com").is_err());

        let profile = resolve_persistent_cdp_profile();
        assert!(profile.to_string_lossy().contains("overfly"));
    }
}
