<div align="center">
  <img src="src-tauri/icons/128x128.png" alt="Overfly" width="76" height="76" />
  <h1>Overfly</h1>
  <p>A lightweight (~7 MB) Rust + Tauri desktop and voice agent for Windows.</p>

  <p>
    <a href="https://github.com/kruturaj-20/overfly/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/kruturaj-20/overfly/ci.yml?style=flat-square&label=CI" alt="CI" /></a>
    <a href="https://github.com/kruturaj-20/overfly/releases/latest"><img src="https://img.shields.io/github/v/release/kruturaj-20/overfly?style=flat-square" alt="Release" /></a>
    <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT License" /></a>
    <a href="https://mcpservers.org/servers/kruturaj-20/overfly"><img src="https://mcpservers.org/badge.svg" alt="Listed on mcpservers.org" /></a>
  </p>

  <img src="assets/overfly-demo.gif" alt="Overfly controlling a local browser app via the floating HUD and Chrome extension bridge" width="860" />
</div>

Overfly is an open-source Windows desktop and voice agent built with Rust and Tauri v2. Instead of guessing raw screen coordinates from screenshots alone, it combines Win32 UI Automation, Set-of-Marks overlays, and a local Chrome/Edge extension bridge to work inside real desktop apps and already-logged-in browser tabs.

It works with local Ollama or your own API keys (Gemini, OpenAI, Anthropic, OpenRouter, or any OpenAI-compatible endpoint), and also ships a 20-tool stdio MCP server (`overfly-cli mcp`) for external coding agents.

## Download (Windows)

Pre-built Windows binaries are on [GitHub Releases](https://github.com/kruturaj-20/overfly/releases/latest):

| File | Description |
| --- | --- |
| `Overfly_0.1.0_x64_en-US.msi` | Windows MSI installer |
| `Overfly_0.1.0_x64-setup.exe` | NSIS setup installer |
| `overfly-portable-windows-x64.zip` | Portable bundle (`overfly.exe`, `overfly-cli.exe`, example config, `SKILL.md`) |
| `overfly-cli.exe` | Standalone CLI runner and 20-tool MCP v2 stdio server |
| `overfly-browser-extension.zip` | Unpacked Manifest V3 extension for Chrome, Edge, and Brave |

Release binaries are not code-signed yet, so Windows SmartScreen will show a warning on first run (**More info -> Run anyway**). You can also build directly from source below.

## How it works

- Uses Win32 UI Automation (`IUIAutomation`), DXGI/WGC capture, single-pass Set-of-Marks labels, and 4x4 crop-zoom so models target real controls instead of guessing pixels. Also handles Start Menu / Store UWP (`shell:AppsFolder`) app launches, safe `ms-settings:` pages, window control, and clipboard-preserving paste.
- Connects to already-open Chrome, Edge, or Brave tabs through an optional Manifest V3 extension over `127.0.0.1:17373` (CSPRNG token + extension-origin validation), with raw CDP as a fallback.
- Hides its floating pill (`Alt+Space`), click-through overlays, and confirmation bar from screenshots using `WDA_EXCLUDEFROMCAPTURE`. Voice supports local WASAPI VAD as well as Gemini Live and OpenAI Realtime.
- Auto-detects local Ollama on first run, or accepts cloud API keys encrypted via Windows DPAPI. Pair `overfly-cli mcp` with [`skills/overfly/SKILL.md`](./skills/overfly/SKILL.md) to expose all 20 tools to Claude Code, Cursor, or Codex.

## Quick start

### Desktop app

Install from [Releases](https://github.com/kruturaj-20/overfly/releases/latest), or run from source on Windows 10/11 (requires Node.js 22+, pnpm 10+, and Rust stable):

```powershell
pnpm install
pnpm tauri:dev
```

On first launch, pick local Ollama or paste an API key in Settings.

Hotkeys: `Alt+Space` summons the pill, `Alt+Shift+Space` toggles voice, `Esc` stops an active run immediately, and double-`Esc` clears overlays. Right-click the tray icon to show/hide the pill, open settings, pause/resume safety, or quit.

### Browser extension (optional)

1. Unzip `overfly-browser-extension.zip` (or use [`browser-extension/`](./browser-extension/)).
2. Open `chrome://extensions` (or `edge://extensions` / `brave://extensions`) and turn on **Developer mode**.
3. Click **Load unpacked** and select the folder. The badge switches to `ON` while Overfly is running. See [`browser-extension/README.md`](./browser-extension/README.md).

### CLI and MCP

```powershell
# Check monitors/DPI, DXGI, WASAPI, extension/CDP, DPAPI vault, and config
overfly-cli doctor

# Run a single headless task
overfly-cli run "Open Notepad and type hello" --provider ollama --model qwen2.5vl:7b

# Write default config to ~/.overfly/overfly.toml (see overfly.example.toml)
overfly-cli config --init

# Benchmark capture, crop-zoom, UIA, and Set-of-Marks
overfly-cli bench --iterations 5

# Print MCP config snippets for Claude Code, Cursor, and Codex
overfly-cli mcp --print-config
```

## Safety

Safety rules are enforced in Rust rather than the prompt. Full details are in [`SECURITY.md`](./SECURITY.md).

- Low-level `WH_KEYBOARD_LL` and `WH_MOUSE_LL` hooks filter injected events (`LLKHF_INJECTED`). Physical `Esc` aborts an active run immediately (including while the model is thinking or driving Chrome), and moving the mouse during OS input hands control back to you.
- Risky actions (delete, close window, send/submit, shell commands, purchase) open a native Win32 confirmation bar outside WebView2 that checks `GetMessageExtraInfo()`, so synthetic clicks cannot approve themselves.
- Overfly runs unelevated so Windows UIPI blocks input to UAC prompts and admin windows. Password managers, interactive terminals (unless opted in), Windows LOLBins, Overfly's own PID, and `Win` key chords are blocked in Rust.
- API keys are encrypted with Windows DPAPI (`~/.overfly/secrets.dpapi`) and never stored in `localStorage`. The HTTP proxy allows only `http`/`https`, blocks link-local and cloud-metadata IPs, and strips auth headers on cross-origin redirects.

## Project layout

- `src/`: React 19 + TypeScript floating pill, Studio Inspector, provider clients, and voice UI.
- `src-tauri/src/win/`: Win32 modules (DPI, DXGI/WGC capture, Set-of-Marks, UIA, `SendInput`, clipboard, overlay, Review Bar, WASAPI audio, hooks/safety).
- `src-tauri/src/core/`: `ControlOwner` generation state machine, DPAPI secret vault, and TOML config.
- `src-tauri/src/`: CDP client, loopback extension bridge, terminal runner, headless CLI (`runner.rs`, `cli.rs`), and 20-tool MCP v2 server (`mcp.rs`).
- `browser-extension/`: Manifest V3 Chrome/Edge/Brave bridge.

## Current limitations

- Windows 10/11 is the tested target. macOS and Linux wrappers exist under [`src-tauri/src/os/`](./src-tauri/src/os/), but they are experimental.
- Release installers are not code-signed yet, so SmartScreen will warn on first run.
- Small local Ollama models (7B-8B) handle clean UIA apps and browser tabs well, but complex multi-window visual tasks still work better with stronger vision models.

## Build and test

```powershell
pnpm install --frozen-lockfile
pnpm typecheck
pnpm build
pnpm test
cargo test --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml --bins
```

Build the `.msi`, NSIS installer, and standalone CLI locally:

```powershell
pnpm tauri:build
cargo build --release --manifest-path src-tauri/Cargo.toml --bin overfly-cli
```

## Contributing & License

Issues and PRs are welcome. See [`CONTRIBUTING.md`](./CONTRIBUTING.md) and [`SECURITY.md`](./SECURITY.md). Licensed under [MIT](./LICENSE).
