//! Zero-Setup Chrome / Edge / Brave Manifest V3 Browser Extension Loopback Bridge.
//!
//! Runs a lightweight, zero-dependency RFC 6455 WebSocket + local token-authenticated HTTP
//! bridge on `127.0.0.1:17373` (overridable via `OVERFLY_EXT_BRIDGE_PORT`):
//! - **Browser Extension (`GET /ws`)**: Strictly validates the browser-enforced `Origin` header
//!   (`chrome-extension://`, `edge-extension://`, or `extension://`) so arbitrary web pages
//!   can NEVER connect or trigger CSRF.
//! - **Cross-Process Local Forwarding (`POST /api/bridge` & `GET /api/status`)**: When
//!   `overfly.exe` owns port `17373`, `overfly-cli mcp` / `doctor` / `run` seamlessly forward
//!   browser commands using the per-user random token stored in `~/.overfly/ext-bridge.json`.

use crate::cdp::{ws_accept_key, CdpPageSnapshot, CdpStatus, CdpTab};
use crate::core::secrets::{overfly_home_dir, restrict_file_to_current_user};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

pub const DEFAULT_BRIDGE_PORT: u16 = 17373;
pub const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_HTTP_BODY_BYTES: usize = 512 * 1024;
pub const MAX_WS_FRAME_BYTES: usize = 2 * 1024 * 1024;
const HTTP_HEADER_TIMEOUT: Duration = Duration::from_secs(3);
const HTTP_BODY_TIMEOUT: Duration = Duration::from_secs(5);
const WS_FRAME_CONTINUATION_TIMEOUT: Duration = Duration::from_secs(5);
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BridgeDescriptor {
    port: u16,
    token: String,
}

pub struct BridgeState {
    port: u16,
    token: String,
    next_id: AtomicU64,
    connected: AtomicBool,
    ext_tx: AsyncMutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    pending: AsyncMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
}

static GLOBAL_BRIDGE: Lazy<AsyncMutex<Option<Arc<BridgeState>>>> =
    Lazy::new(|| AsyncMutex::new(None));
static START_ATTEMPTED: AtomicBool = AtomicBool::new(false);

pub fn bridge_port() -> u16 {
    std::env::var("OVERFLY_EXT_BRIDGE_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_BRIDGE_PORT)
}

fn descriptor_path() -> PathBuf {
    overfly_home_dir().join("ext-bridge.json")
}

/// Generates a 256-bit cryptographically secure random hex token using the OS CSPRNG
/// (`BCryptGenRandom` on Windows, `/dev/urandom` on Unix).
pub fn generate_random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    #[cfg(windows)]
    {
        use ::windows::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };
        let status = unsafe {
            BCryptGenRandom(
                BCRYPT_ALG_HANDLE::default(),
                &mut bytes,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status.is_err() {
            return Err(format!("BCryptGenRandom failed: {:?}", status));
        }
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("Failed opening /dev/urandom: {e}"))?;
        f.read_exact(&mut bytes)
            .map_err(|e| format!("Failed reading /dev/urandom: {e}"))?;
    }
    #[cfg(not(any(windows, unix)))]
    {
        return Err("OS CSPRNG unsupported on this platform".into());
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Strictly allows ONLY browser-extension origins (`chrome-extension://`, `edge-extension://`,
/// `extension://`) and rejects any website (`http://`, `https://`), `file://`, or empty origin.
pub fn is_allowed_extension_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let rest = trimmed
        .strip_prefix("chrome-extension://")
        .or_else(|| trimmed.strip_prefix("edge-extension://"))
        .or_else(|| trimmed.strip_prefix("extension://"));
    match rest {
        Some(host) => {
            !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        }
        None => false,
    }
}

/// Encodes an unmasked RFC 6455 server-to-client WebSocket frame.
pub fn encode_server_ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len <= 125 {
        frame.push(len as u8);
    } else if len <= 65535 {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

async fn read_ws_frame(
    reader: &mut (impl AsyncReadExt + Unpin),
) -> Result<(u8, Vec<u8>), String> {
    let mut hdr = [0u8; 2];
    reader
        .read_exact(&mut hdr)
        .await
        .map_err(|e| format!("Extension WS read closed: {e}"))?;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7F) as u64;
    let deadline = tokio::time::Instant::now() + WS_FRAME_CONTINUATION_TIMEOUT;

    if len == 126 {
        let mut ext = [0u8; 2];
        tokio::time::timeout_at(deadline, reader.read_exact(&mut ext))
            .await
            .map_err(|_| "Extension WS frame header timed out".to_string())?
            .map_err(|e| format!("Extension WS len16 read failed: {e}"))?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        tokio::time::timeout_at(deadline, reader.read_exact(&mut ext))
            .await
            .map_err(|_| "Extension WS frame header timed out".to_string())?
            .map_err(|e| format!("Extension WS len64 read failed: {e}"))?;
        len = u64::from_be_bytes(ext);
    }
    if len > MAX_WS_FRAME_BYTES as u64 {
        return Err(format!(
            "Extension WS frame too large ({len} > {} bytes)",
            MAX_WS_FRAME_BYTES
        ));
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        tokio::time::timeout_at(deadline, reader.read_exact(&mut m))
            .await
            .map_err(|_| "Extension WS frame mask timed out".to_string())?
            .map_err(|e| format!("Extension WS mask read failed: {e}"))?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len as usize];
    if !payload.is_empty() {
        tokio::time::timeout_at(deadline, reader.read_exact(&mut payload))
            .await
            .map_err(|_| "Extension WS frame payload timed out".to_string())?
            .map_err(|e| format!("Extension WS payload read failed: {e}"))?;
    }
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Ok((opcode, payload))
}

impl BridgeState {
    fn new(port: u16, token: String) -> Arc<Self> {
        Arc::new(Self {
            port,
            token,
            next_id: AtomicU64::new(1),
            connected: AtomicBool::new(false),
            ext_tx: AsyncMutex::new(None),
            pending: AsyncMutex::new(HashMap::new()),
        })
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let tx = {
            let g = self.ext_tx.lock().await;
            g.clone()
        }
        .ok_or_else(|| "Overfly browser extension is not connected".to_string())?;

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (resp_tx, resp_rx) = oneshot::channel();
        {
            let mut p = self.pending.lock().await;
            p.insert(id, resp_tx);
        }

        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let frame = encode_server_ws_frame(0x1, payload.as_bytes());
        if tx.send(frame).is_err() {
            self.pending.lock().await.remove(&id);
            return Err("Overfly browser extension disconnected while sending request".into());
        }

        match tokio::time::timeout(Duration::from_secs(7), resp_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("Overfly browser extension closed before replying".into()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!("Overfly browser extension timed out on '{method}'"))
            }
        }
    }
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn handle_connection(mut stream: TcpStream, state: Arc<BridgeState>) {
    let mut buf = Vec::with_capacity(2048);
    let mut byte = [0u8; 1024];
    let header_deadline = tokio::time::Instant::now() + HTTP_HEADER_TIMEOUT;
    let header_end = loop {
        match tokio::time::timeout_at(header_deadline, stream.read(&mut byte)).await {
            Ok(Ok(0)) | Err(_) => return,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&byte[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    if pos > MAX_HTTP_HEADER_BYTES {
                        write_http_response(
                            &mut stream,
                            "431 Request Header Fields Too Large",
                            "text/plain",
                            "Headers too large",
                        )
                        .await;
                        return;
                    }
                    break pos;
                }
                if buf.len() > MAX_HTTP_HEADER_BYTES {
                    write_http_response(
                        &mut stream,
                        "431 Request Header Fields Too Large",
                        "text/plain",
                        "Headers too large",
                    )
                    .await;
                    return;
                }
            }
            Ok(Err(_)) => return,
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut req_parts = request_line.split_whitespace();
    let method = req_parts.next().unwrap_or("");
    let path = req_parts.next().unwrap_or("");

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if method == "GET" && (path == "/ws" || path.starts_with("/ws?")) {
        let origin = headers.get("origin").map(String::as_str).unwrap_or("");
        if !is_allowed_extension_origin(origin) {
            write_http_response(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                "Forbidden: only browser extensions may connect to Overfly Bridge",
            )
            .await;
            return;
        }
        let Some(ws_key) = headers.get("sec-websocket-key") else {
            write_http_response(&mut stream, "400 Bad Request", "text/plain", "Missing Sec-WebSocket-Key").await;
            return;
        };
        let accept = ws_accept_key(ws_key);
        let handshake = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        if stream.write_all(handshake.as_bytes()).await.is_err() {
            return;
        }

        let (mut rd, mut wr) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        {
            *state.ext_tx.lock().await = Some(tx.clone());
            state.connected.store(true, Ordering::SeqCst);
        }

        let writer_task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if wr.write_all(&frame).await.is_err() {
                    break;
                }
                let _ = wr.flush().await;
            }
        });

        let mut msg_buf = Vec::new();
        let mut missed_pongs: u8 = 0;
        loop {
            match tokio::time::timeout(WS_PING_INTERVAL, read_ws_frame(&mut rd)).await {
                Ok(Ok((opcode, payload))) => {
                    missed_pongs = 0;
                    match opcode {
                        0x1 => {
                            msg_buf.clear();
                            msg_buf.extend_from_slice(&payload);
                            if let Ok(val) = serde_json::from_slice::<Value>(&msg_buf) {
                                if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                    if let Some(waiter) = state.pending.lock().await.remove(&id) {
                                        let res =
                                            if val.get("ok").and_then(Value::as_bool) == Some(true)
                                            {
                                                Ok(val.get("result").cloned().unwrap_or(Value::Null))
                                            } else {
                                                Err(val
                                                    .get("error")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or("Extension command failed")
                                                    .to_string())
                                            };
                                        let _ = waiter.send(res);
                                    }
                                }
                            }
                        }
                        0x9 => {
                            let _ = tx.send(encode_server_ws_frame(0xA, &payload));
                        }
                        0xA => {}
                        0x8 => break,
                        _ => {}
                    }
                }
                Ok(Err(_)) => break,
                Err(_) => {
                    missed_pongs = missed_pongs.saturating_add(1);
                    if missed_pongs > 2 {
                        break;
                    }
                    if tx.send(encode_server_ws_frame(0x9, b"ping")).is_err() {
                        break;
                    }
                }
            }
        }

        writer_task.abort();
        // Only clear global sender if it's still our connection
        {
            let mut g = state.ext_tx.lock().await;
            if let Some(current) = g.as_ref() {
                if current.same_channel(&tx) {
                    *g = None;
                    state.connected.store(false, Ordering::SeqCst);
                }
            }
        }
        let mut pending = state.pending.lock().await;
        for (_, waiter) in pending.drain() {
            let _ = waiter.send(Err("Browser extension disconnected".into()));
        }
        return;
    }

    // Local cross-process RPC endpoints (require X-Overfly-Token from ~/.overfly/ext-bridge.json)
    let provided_token = headers
        .get("x-overfly-token")
        .map(String::as_str)
        .unwrap_or("");
    if !constant_time_eq(provided_token.as_bytes(), state.token.as_bytes()) {
        write_http_response(&mut stream, "401 Unauthorized", "application/json", r#"{"error":"Unauthorized"}"#).await;
        return;
    }

    if method == "GET" && path == "/api/status" {
        let body = json!({
            "connected": state.is_connected(),
            "port": state.port,
        })
        .to_string();
        write_http_response(&mut stream, "200 OK", "application/json", &body).await;
        return;
    }

    if method == "POST" && path == "/api/bridge" {
        let content_len = match headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
        {
            Some(n) if n <= MAX_HTTP_BODY_BYTES => n,
            Some(_) => {
                write_http_response(
                    &mut stream,
                    "413 Payload Too Large",
                    "application/json",
                    r#"{"ok":false,"error":"Request body exceeds 512 KiB limit"}"#,
                )
                .await;
                return;
            }
            None => 0,
        };
        let mut body_bytes = buf[(header_end + 4)..].to_vec();
        let body_deadline = tokio::time::Instant::now() + HTTP_BODY_TIMEOUT;
        while body_bytes.len() < content_len {
            let mut chunk = vec![0u8; (content_len - body_bytes.len()).min(4096)];
            match tokio::time::timeout_at(body_deadline, stream.read(&mut chunk)).await {
                Ok(Ok(0)) => break,
                Err(_) => {
                    write_http_response(
                        &mut stream,
                        "408 Request Timeout",
                        "application/json",
                        r#"{"ok":false,"error":"Request body read timed out"}"#,
                    )
                    .await;
                    return;
                }
                Ok(Ok(n)) => body_bytes.extend_from_slice(&chunk[..n]),
                Ok(Err(_)) => break,
            }
        }
        let Ok(req_val) = serde_json::from_slice::<Value>(&body_bytes[..body_bytes.len().min(content_len)]) else {
            write_http_response(&mut stream, "400 Bad Request", "application/json", r#"{"ok":false,"error":"Invalid JSON"}"#).await;
            return;
        };
        let rpc_method = req_val
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("");
        let rpc_params = req_val
            .get("params")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let resp_body = match state.call(rpc_method, rpc_params).await {
            Ok(result) => json!({ "ok": true, "result": result }).to_string(),
            Err(err) => json!({ "ok": false, "error": err }).to_string(),
        };
        write_http_response(&mut stream, "200 OK", "application/json", &resp_body).await;
        return;
    }

    write_http_response(&mut stream, "404 Not Found", "text/plain", "Not Found").await;
}

async fn start_bridge_on_addr(addr: &str) -> Result<(u16, Arc<BridgeState>), String> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed binding extension bridge on {addr}: {e}"))?;
    let actual_port = listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(DEFAULT_BRIDGE_PORT);
    let token = generate_random_token()?;
    let state = BridgeState::new(actual_port, token);
    let accept_state = state.clone();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    let st = accept_state.clone();
                    tokio::spawn(async move {
                        handle_connection(stream, st).await;
                    });
                }
                Err(_) => break,
            }
        }
    });
    Ok((actual_port, state))
}

fn write_descriptor(port: u16, token: &str) {
    let dir = overfly_home_dir();
    let _ = std::fs::create_dir_all(&dir);
    let desc = BridgeDescriptor {
        port,
        token: token.to_string(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&desc) {
        let path = descriptor_path();
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = restrict_file_to_current_user(&tmp);
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            if std::fs::rename(&tmp, &path).is_ok() {
                let _ = restrict_file_to_current_user(&path);
            }
        }
    }
}

fn read_descriptor() -> Option<BridgeDescriptor> {
    let raw = std::fs::read(descriptor_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Starts the loopback extension bridge on `127.0.0.1:17373` in the background if not already
/// bound by another Overfly process. Safe to call multiple times (idempotent).
pub fn spawn_extension_bridge() {
    if START_ATTEMPTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let port = bridge_port();
    let addr = format!("127.0.0.1:{port}");
    let launch = async move {
        if let Ok((actual_port, state)) = start_bridge_on_addr(&addr).await {
            write_descriptor(actual_port, &state.token);
            *GLOBAL_BRIDGE.lock().await = Some(state);
        }
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(launch);
    } else {
        std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async move {
                    launch.await;
                    // Keep dedicated fallback thread alive only if we bound the listener
                    if GLOBAL_BRIDGE.lock().await.is_some() {
                        std::future::pending::<()>().await;
                    }
                });
            }
        });
    }
}

async fn call_remote_bridge(method: &str, params: Value) -> Result<Value, String> {
    let desc = read_descriptor()
        .ok_or_else(|| "Overfly extension bridge is not running".to_string())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(120))
        .timeout(Duration::from_secs(7))
        .build()
        .map_err(|e| format!("Bridge HTTP client error: {e}"))?;
    let url = format!("http://127.0.0.1:{}/api/bridge", desc.port);
    let resp = client
        .post(&url)
        .header("X-Overfly-Token", &desc.token)
        .json(&json!({ "method": method, "params": params }))
        .send()
        .await
        .map_err(|e| format!("Extension bridge unreachable: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Extension bridge HTTP {}", resp.status()));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid bridge response: {e}"))?;
    if val.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(val.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Extension command failed")
            .to_string())
    }
}

async fn call_extension_rpc(method: &str, params: Value) -> Result<Value, String> {
    if let Some(state) = GLOBAL_BRIDGE.lock().await.clone() {
        if state.is_connected() {
            return state.call(method, params).await;
        }
        return Err("Overfly browser extension is not connected".into());
    }
    call_remote_bridge(method, params).await
}

pub async fn is_extension_connected() -> bool {
    if let Some(state) = GLOBAL_BRIDGE.lock().await.clone() {
        return state.is_connected();
    }
    let Some(desc) = read_descriptor() else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(100))
        .timeout(Duration::from_millis(180))
        .build()
    else {
        return false;
    };
    let url = format!("http://127.0.0.1:{}/api/status", desc.port);
    let Ok(resp) = client
        .get(&url)
        .header("X-Overfly-Token", &desc.token)
        .send()
        .await
    else {
        return false;
    };
    let Ok(val) = resp.json::<Value>().await else {
        return false;
    };
    val.get("connected").and_then(Value::as_bool) == Some(true)
}

pub async fn probe_extension() -> Option<CdpStatus> {
    if !is_extension_connected().await {
        return None;
    }
    let tabs = list_tabs().await.ok()?;
    let active = tabs
        .iter()
        .find(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
        .or_else(|| tabs.first());
    Some(CdpStatus {
        connected: true,
        port: Some(bridge_port()),
        tab_count: tabs.len(),
        active_title: active.map(|t| t.title.clone()),
        active_url: active.map(|t| t.url.clone()),
    })
}

pub async fn list_tabs() -> Result<Vec<CdpTab>, String> {
    let val = call_extension_rpc("list_tabs", json!({})).await?;
    let port = bridge_port();
    let arr = val.as_array().cloned().unwrap_or_default();
    let mut tabs = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item
            .get("id")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        tabs.push(CdpTab {
            id,
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            url: item
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            ws_url: format!("ws://127.0.0.1:{port}/ws"),
            port,
        });
    }
    Ok(tabs)
}

pub async fn switch_tab(tab_id: &str) -> Result<String, String> {
    let trimmed = tab_id.trim();
    if trimmed.is_empty() {
        return Err("switch_tab requires a non-empty tab_id".into());
    }
    let val = call_extension_rpc("switch_tab", json!({ "tab_id": trimmed })).await?;
    Ok(val
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Switched to browser tab {trimmed} via Overfly Extension")))
}

pub async fn new_tab(url: &str) -> Result<CdpTab, String> {
    let trimmed = crate::cdp::validate_http_url(url)?;
    let val = call_extension_rpc("new_tab", json!({ "url": trimmed })).await?;
    let port = bridge_port();
    let id = val
        .get("id")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default();
    if id.is_empty() {
        return Err("Browser extension did not return a tab id for new_tab".into());
    }
    Ok(CdpTab {
        id,
        title: val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        url: val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(trimmed)
            .to_string(),
        ws_url: format!("ws://127.0.0.1:{port}/ws"),
        port,
    })
}

pub async fn inspect_page(tab_id: Option<&str>) -> Result<CdpPageSnapshot, String> {
    let val = call_extension_rpc("inspect_page", json!({ "tab_id": tab_id })).await?;
    let mut snap: CdpPageSnapshot = serde_json::from_value(val)
        .map_err(|e| format!("Invalid snapshot from browser extension: {e}"))?;
    if snap.port == 0 {
        snap.port = bridge_port();
    }
    Ok(snap)
}

pub async fn click_element(index: usize, tab_id: Option<&str>) -> Result<String, String> {
    let val = call_extension_rpc(
        "click_element",
        json!({ "index": index, "tab_id": tab_id }),
    )
    .await?;
    Ok(val
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Clicked [cdp:{index}] via Overfly Browser Extension")))
}

pub async fn type_into_element(
    index: usize,
    text: &str,
    submit: bool,
    clear: bool,
    tab_id: Option<&str>,
) -> Result<String, String> {
    let val = call_extension_rpc(
        "type_into_element",
        json!({
            "index": index,
            "text": text,
            "submit": submit,
            "clear": clear,
            "tab_id": tab_id
        }),
    )
    .await?;
    Ok(val
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Typed into [cdp:{index}] via Overfly Browser Extension")))
}

pub async fn navigate(url: &str, tab_id: Option<&str>) -> Result<String, String> {
    let trimmed = crate::cdp::validate_http_url(url)?;
    let val = call_extension_rpc("navigate", json!({ "url": trimmed, "tab_id": tab_id })).await?;
    Ok(val
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Navigated tab to {trimmed} via Overfly Browser Extension")))
}

pub async fn read_page_text(tab_id: Option<&str>) -> Result<String, String> {
    let val = call_extension_rpc("read_page_text", json!({ "tab_id": tab_id })).await?;
    val.as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| "Browser extension returned empty page text".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::encode_ws_masked_frame;

    #[test]
    fn csprng_token_is_high_entropy_and_non_repeating() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..16 {
            let tok = generate_random_token().expect("OS CSPRNG token generation failed");
            assert_eq!(tok.len(), 64, "token should be 256-bit hex (64 chars)");
            assert!(
                tok.chars().all(|c| c.is_ascii_hexdigit()),
                "token must be lowercase hex"
            );
            let unique_chars: std::collections::HashSet<char> = tok.chars().collect();
            assert!(
                unique_chars.len() >= 10,
                "token entropy too low: only {} unique hex digits",
                unique_chars.len()
            );
            assert!(seen.insert(tok), "duplicate CSPRNG token detected");
        }
        assert!(constant_time_eq(b"abc123", b"abc123"));
        assert!(!constant_time_eq(b"abc123", b"abc124"));
        assert!(!constant_time_eq(b"abc123", b"abc12"));
    }

    #[tokio::test]
    async fn extension_bridge_rejects_oversized_http_body_and_oversized_headers() {
        let (port, state) = start_bridge_on_addr("127.0.0.1:0")
            .await
            .expect("bridge bind failed");

        // 1) Oversized POST /api/bridge body (> 512 KiB) returns 413 Payload Too Large
        let mut big_body = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
        let req = format!(
            "POST /api/bridge HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Overfly-Token: {}\r\nContent-Length: {}\r\n\r\n",
            state.token,
            MAX_HTTP_BODY_BYTES + 1
        );
        big_body.write_all(req.as_bytes()).await.unwrap();
        let mut resp = vec![0u8; 256];
        let n = big_body.read(&mut resp).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp[..n]);
        assert!(resp_str.starts_with("HTTP/1.1 413"), "expected 413, got {resp_str}");

        // 2) Oversized headers (> 16 KiB) return 431 Request Header Fields Too Large
        let mut big_hdr = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
        let junk = "a".repeat(MAX_HTTP_HEADER_BYTES + 256);
        let hreq = format!("GET /api/status HTTP/1.1\r\nX-Junk: {junk}\r\n\r\n");
        let _ = big_hdr.write_all(hreq.as_bytes()).await;
        let mut hresp = vec![0u8; 256];
        let m = big_hdr.read(&mut hresp).await.unwrap();
        let hresp_str = String::from_utf8_lossy(&hresp[..m]);
        assert!(hresp_str.starts_with("HTTP/1.1 431"), "expected 431, got {hresp_str}");
    }

    #[test]
    fn origin_guard_allows_only_browser_extensions() {
        assert!(is_allowed_extension_origin("chrome-extension://abcdefghijklmnop"));
        assert!(is_allowed_extension_origin("edge-extension://overfly123"));
        assert!(is_allowed_extension_origin("extension://overfly-dev"));
        assert!(!is_allowed_extension_origin(""));
        assert!(!is_allowed_extension_origin("https://evil.example.com"));
        assert!(!is_allowed_extension_origin("http://127.0.0.1:3000"));
        assert!(!is_allowed_extension_origin("chrome-extension://bad/path"));
        assert!(!is_allowed_extension_origin("file:///C:/test.html"));
    }

    #[tokio::test]
    async fn extension_bridge_ws_roundtrip_enforces_origin_and_rpc() {
        let (port, state) = start_bridge_on_addr("127.0.0.1:0")
            .await
            .expect("bridge bind failed");

        // 1) Malicious website origin MUST get HTTP 403 Forbidden
        let mut bad = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
        let bad_req = format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        bad.write_all(bad_req.as_bytes()).await.unwrap();
        let mut resp_buf = vec![0u8; 256];
        let n = bad.read(&mut resp_buf).await.unwrap();
        let bad_resp = String::from_utf8_lossy(&resp_buf[..n]);
        assert!(bad_resp.starts_with("HTTP/1.1 403"), "expected 403, got {bad_resp}");

        // 2) Valid chrome-extension:// origin upgrades cleanly to 101 and completes RPC
        let mut ext = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
        let ok_req = format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: chrome-extension://overflytest\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        ext.write_all(ok_req.as_bytes()).await.unwrap();
        let mut ok_buf = vec![0u8; 256];
        let m = ext.read(&mut ok_buf).await.unwrap();
        let ok_resp = String::from_utf8_lossy(&ok_buf[..m]);
        assert!(ok_resp.starts_with("HTTP/1.1 101"), "expected 101, got {ok_resp}");

        // Wait briefly for server to register connection
        for _ in 0..20 {
            if state.is_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(state.is_connected());

        // Simulated extension loop replies to RPC
        let ext_task = tokio::spawn(async move {
            let (opcode, payload) = read_ws_frame(&mut ext).await.unwrap();
            assert_eq!(opcode, 0x1);
            let req: Value = serde_json::from_slice(&payload).unwrap();
            let id = req["id"].as_u64().unwrap();
            assert_eq!(req["method"], "read_page_text");
            let reply = json!({
                "id": id,
                "ok": true,
                "result": "Title: Live Tab\nURL: https://example.com\n\nHello from extension"
            })
            .to_string();
            ext.write_all(&encode_ws_masked_frame(0x1, reply.as_bytes()))
                .await
                .unwrap();
            ext.flush().await.unwrap();
        });

        let result = state
            .call("read_page_text", json!({ "tab_id": null }))
            .await
            .expect("RPC over extension bridge failed");
        assert!(result.as_str().unwrap().contains("Hello from extension"));
        ext_task.await.unwrap();
    }
}
