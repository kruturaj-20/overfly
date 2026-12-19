# Contributing to Overfly

Thanks for helping build an open-source, privacy-first, multi-provider computer-use desktop agent!

## Platform Scope

- **Windows 10 / 11 (Primary, Deep Native):** Full native Rust implementation across DXGI Desktop Duplication, Windows Graphics Capture, Per-Monitor V2 DPI, COM MTA UI Automation, `SendInput`, WASAPI voice, DPAPI secret vault, Win32 click-through vector overlay, and `WH_KEYBOARD_LL`/`WH_MOUSE_LL` safety hooks.
- **macOS & Linux (Experimental):** Thin cross-OS wrappers live in `src-tauri/src/os/` and are not yet at feature parity with the Windows backend. Contributions with real hardware verification on macOS/Linux are welcome.

## Project Layout

- `src/` — React 19 + TypeScript Floating Glass HUD Pill, Studio Inspector, multi-provider adapters (`gemini`, `openai`, `anthropic`, `ollama`, OpenAI-compatible presets), live voice audio engine, safety classifier, and agent loop.
- `src-tauri/src/` — Native Rust core:
  - `core/` — Single-writer `ControlOwner` generation fences (`owner.rs`), Windows DPAPI encrypted secret vault (`secrets.rs`), and 4-role declarative `overfly.toml` parser (`config.rs`).
  - `win/` — Native Windows engine:
    - `dpi.rs` — Per-Monitor V2 DPI scaling & virtual-screen `CoordinateMapper`.
    - `windows.rs` — Window enumeration, DWM cloaked filtering, activation, native `window_control`, and safe user-folder opening.
    - `apps.rs` — Installed app discovery across Start Menu `.lnk`, Windows Store / UWP / MSIX (`shell:AppsFolder`), and safe `ms-settings:` URIs.
    - `capture.rs` — DXGI GPU duplication, `PrintWindow` / WGC / DIB capture, area/box-filter downscaling, FNV-1a frame-diffing, and 4×4 crop-zoom.
    - `som.rs` — Single-pass zero-reencode Set-of-Marks `[id]` badge compositor.
    - `uia.rs` — Dedicated COM MTA Windows UI Automation walker with indexed controls and structural tree diffing.
    - `input.rs` — DPI-aware Win11-paced `SendInput`, key chords, drag RAII auto-release guard, and click-ripple feedback.
    - `clipboard.rs` — Multi-format HGLOBAL save/restore and Markdown/HTML `paste_rich`.
    - `overlay.rs` — 60 Hz click-through topmost layered HWND excluded from capture (`WDA_EXCLUDEFROMCAPTURE`).
    - `review_bar.rs` — Non-activating native Win32 inline Review Bar for destructive actions.
    - `audio.rs` — WASAPI hotplug, continuous VAD capture, acoustic echo gate, PCM playback, and Job-Object-scoped local Whisper worker.
    - `safety.rs` — Global `WH_KEYBOARD_LL` / `WH_MOUSE_LL` physical `Esc` & mouse-takeover hooks, UIPI integrity checks, lock-screen check, and hard-deny process policy.
  - `cdp.rs` & `ext_bridge.rs` — Pooled Chrome/Edge/Brave/Electron CDP v2 client and CSPRNG-authenticated loopback WebSocket bridge (`127.0.0.1:17373`).
  - `mcp.rs`, `cli.rs`, `runner.rs`, `terminal.rs` — 20-tool MCP v2 stdio server, `overfly-cli` (`run`, `doctor`, `bench`, `config`, `mcp`), headless runner, and Job-Object-bounded terminal execution.
  - `os/` — Experimental macOS and Linux OS adapters.
- `browser-extension/` — Manifest V3 Chrome/Edge/Brave extension connecting already-logged-in tabs to Overfly over loopback WebSocket.
- `skills/overfly/SKILL.md` — Reusable MCP v2 workflow skill for coding agents.
- `tests/` — Node regression tests covering auth header hygiene, secret redaction, safety classification, extension URL allowlisting, and local-model tool-call parsing.

## Local Development

```powershell
pnpm install
pnpm typecheck
pnpm build
pnpm test
cargo test --manifest-path src-tauri/Cargo.toml
pnpm tauri:dev
```

## Safety Guidelines for Pull Requests

- Never weaken or bypass `src-tauri/src/win/safety.rs` hard-deny process checks, physical `Escape` / mouse-takeover hooks, `OpenInputDesktop` lock-screen checks, or Windows UIPI integrity boundaries (Overfly intentionally runs unelevated).
- Never store plaintext API keys in `localStorage`, URL query strings, config files, or logs; route secrets through the DPAPI vault (`src-tauri/src/core/secrets.rs`) and HTTP headers.
- Keep all screen, UIA, and browser DOM text treated strictly as untrusted data in provider prompts.
- Ensure every native input, window, or browser action enforces `ControlOwner` generation fencing, `SafetyController::global().assert_can_act()?`, and Native Review Bar confirmation on destructive operations.
