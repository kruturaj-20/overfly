# Security & Safety Model

Because a computer-use agent can observe the screen and synthesize mouse/keyboard input, Overfly enforces multiple independent safety boundaries in native Rust code so prompt injection from untrusted screen, UIA, or web content cannot escalate privileges or override human control.

## Native Rust Safety Boundaries (`src-tauri/src/win/safety.rs`)

1. **Physical Escape Kill-Switch (`WH_KEYBOARD_LL`)**
   - Distinguishes physical hardware presses from software `SendInput` using `LLKHF_INJECTED`.
   - Pressing physical `Esc` sets an atomic kill flag immediately, halts in-flight GUI/CLI/MCP actions, releases any held mouse buttons or keys, and clears active desktop overlays.
2. **Physical Human Takeover (`WH_MOUSE_LL`)**
   - Moving the physical mouse beyond a jitter threshold (>25 px) while Act Mode is active pauses automation and immediately returns control to the user.
3. **Single-Writer Generation Fencing (`core/owner.rs`)**
   - Every active session holds a monotonic `ControlOwner` generation token; stale clicks, stale `observation_id` frames, or out-of-band `session_stop` signals cancel in-flight actions atomically.
4. **Intentional UIPI Boundary & Hard-Deny Targets (Non-Overridable by Model)**
   - **Windows UIPI (User Interface Privilege Isolation):** Overfly intentionally runs as a standard **unelevated** user process and never requests Administrator elevation. Windows UIPI blocks input synthesis into elevated admin windows and UAC prompts, and Overfly additionally rejects elevated target processes proactively.
   - **Hard-Denied Targets:**
     - Interactive terminal & shell windows (`cmd.exe`, `powershell.exe`, `pwsh.exe`, `windowsterminal.exe`, `conhost.exe`) by default
     - Password managers (`1password.exe`, `bitwarden.exe`, `keepass.exe`, `keepassxc.exe`)
     - Security, elevation & lock UI (`consent.exe`, `credentialuibroker.exe`, `sechealthui.exe`, `lockapp.exe`)
     - Overfly's own process ID (prevents the model from modifying safety settings)
     - System `Win` / `Meta` / `Super` key chords
5. **Lock-Screen Guard (`OpenInputDesktop`)**
   - Every input call verifies that the active input desktop is `"Default"` before synthesizing OS events.
6. **Native Win32 Inline Review Bar (`win/review_bar.rs`)**
   - Destructive or high-impact actions (`Delete`, `Purchase`, `Transfer`, `Uninstall`, `window_control(close)`, shell commands, and risky browser clicks) require physical human confirmation via a non-activating native Win32 Review Bar outside the WebView.
7. **Capture-Excluded Overlays & HUD (`WDA_EXCLUDEFROMCAPTURE`)**
   - Overfly's floating pill, vector overlay, popup menu, and Review Bar exclude themselves from screen capture by default so HUD chrome never leaks into model observations or creates feedback loops. (Opt-in `OVERFLY_ALLOW_SCREEN_RECORDING=1` exists strictly for intentional local demo recording.)

## Secrets, Network, Terminal & Browser Isolation

- **Encrypted Local Secret Vault (`core/secrets.rs`):** API keys are encrypted via Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) at `%USERPROFILE%\.overfly\secrets.dpapi` (`0600` permissions on experimental Unix builds). Zero plaintext keys are persisted in `localStorage`, logs, or error strings, and Gemini REST calls send keys exclusively via the `x-goog-api-key` header (never `?key=` query strings).
- **SSRF & Redirect-Hardened Native HTTP Proxy (`src-tauri/src/lib.rs`):** Provider requests allow strictly `http://` and `https://`, block cloud metadata and link-local IP ranges (`169.254.0.0/16`, `fe80::/10`, `0.0.0.0`), strip `Authorization` / `x-api-key` / `x-goog-api-key` on cross-origin redirects, and cap response/stream buffer sizes.
- **Hardened Loopback Extension Bridge (`ext_bridge.rs` & `browser-extension/`):** Binds strictly to `127.0.0.1:17373`, generates session tokens via OS CSPRNG (`BCryptGenRandom` / `/dev/urandom`), enforces `chrome-extension://` / `edge-extension://` `Origin` validation, caps HTTP header/body and WebSocket frame sizes with read timeouts, enforces strict `http://`/`https://` navigation allowlisting (blocking `javascript:`, `file://`, `chrome://`, `edge://`), and detaches `chrome.debugger` cleanly on error or tab close.
- **Bounded Terminal & Process-Tree Cleanup (`terminal.rs`, `win/audio.rs`):** Rejects writes/execution inside `C:\Windows` and `C:\Program Files`, blocks obfuscated destructive shell invocations (`-EncodedCommand`, `iex`, `Remove-Item -Recurse -Force C:\`, `Stop-Computer`, `reg delete`), and binds spawned workers to Windows Job Objects so zero orphan child processes survive app exit.
- **Untrusted Data Treatment & Strict WebView2 CSP:** All captured screen pixels, UIA labels, and web DOM text are framed strictly as untrusted data, and WebView2 enforces a strict Content Security Policy in `src-tauri/tauri.conf.json`.

## Reporting a Vulnerability

Please report security issues privately via [GitHub Security Advisories](https://github.com/kruturaj-20/overfly/security/advisories/new) before disclosing exploitable bypasses publicly.
