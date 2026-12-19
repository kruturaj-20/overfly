---
name: overfly
description: Control and visually inspect live Windows 10/11 desktop apps (with experimental macOS/Linux OS layer) and Chrome/Edge/Brave tabs over Overfly's 20-tool native MCP v2 server (Set-of-Marks screenshots, 4x4 crop-zoom visual grounding, UI Automation, UWP/Settings launch, native window control, rich clipboard paste, trusted Chrome CDP, vector overlays, and hard safety gates). Use when automating desktop UI, guiding a user with on-screen highlights, or operating web pages via Overfly MCP.
---

# Overfly Desktop & Browser Agent Skill

Use this skill when connected to the `overfly` MCP v2 stdio server (`overfly-cli mcp`).

> **Platform Support:** Primary deep-native implementation targets **Windows 10 / 11** (DXGI, UI Automation, Win32 input/overlay/hooks, DPAPI). The macOS and Linux OS adapters (`src-tauri/src/os/`) are experimental.

## 1. Setup & Verification

Print ready-to-paste client configs for Claude Code (`.mcp.json`), Cursor (`.cursor/mcp.json`), Codex (`~/.codex/config.toml`), or Antigravity:

```powershell
overfly-cli mcp --print-config
overfly-cli doctor
overfly-cli config --init
```

## 2. Recommended Observe -> Ground -> Act Loop

Follow this exact order to minimize misclicks and round-trips:

1. **Discover what is open or installed first:**
   - Call `desktop_list_installed_apps` (optionally with `query` or `refresh: true`) to inspect open windows, Start Menu `.lnk` apps, Windows Store / UWP / MSIX apps (`shell:AppsFolder`), safe `ms-settings:` pages, and installed coding CLIs (`opencode`, `claude`, `codex`, `aider`, `gemini`).
   - Call `desktop_list_windows` when you only need active window `hwnd` values and screen bounds.
2. **Observe with single-pass Set-of-Marks (`annotate_som: true`):**
   - Call `desktop_observe` (with optional `hwnd` to scope to one app). It returns a HUD-excluded JPEG stamped with numbered `[id]` badges, `observation_id`, `som_count`, and `structuredContent`.
   - Call `desktop_ui_tree` when you need exact control names, values, focus state, or structural diffs for `click_element` / `set_element_value`.
3. **Zoom before clicking tiny or ambiguous UI:**
   - If an icon, toolbar button, or chart control is small or unlabeled in `desktop_observe`, call `desktop_zoom_inspect` centered on `(x, y)`.
   - `desktop_zoom_inspect` returns a high-resolution crop overlaid with a 4x4 cyan grid and updates the active `observation_id` so your next `desktop_act(click)` maps normalized `[0.0, 1.0]` coordinates directly into that zoomed crop.
4. **Prefer semantic / CDP / native window / rich-paste actions over raw pixel typing:**
   - **Native Windows controls:** Prefer `desktop_act(action: "click_element" | "set_element_value")` when UIA exposes the control.
   - **Window layout & folders:** Use `window_control(action: "minimize" | "maximize" | "restore" | "snap_left" | "snap_right" | "close")` and `desktop_act(action: "open_folder", folder: "desktop" | "downloads" | "documents" | "pictures" | "home")` instead of fragile title-bar clicks or `Win+E`.
   - **Live Chrome / Edge / Brave / Electron pages:** Prefer `browser_list_tabs` / `browser_switch_tab` / `browser_new_tab` and `browser_inspect` -> `browser_click` / `browser_type` (with `clear: true` default) / `browser_navigate` / `browser_read` (all accept optional `tab_id`). All CDP inputs dispatch trusted browser events (`isTrusted === true`) without mutating page DOM attributes.
   - **Long text, code, or formatted Markdown:** Prefer `desktop_act(action: "paste_rich", text: ..., format: "text" | "md" | "html")` over character-by-character `type_text` — it pastes cleanly via `Ctrl+V` while saving and restoring the user's multi-format clipboard.
   - **Coordinate clicks:** Always pass `expected_observation_id` from your latest `desktop_observe` or `desktop_zoom_inspect` so stale frames are rejected automatically.
5. **Guide without clicking (when explaining or teaching):**
   - Call `overlay_annotate` with normalized `[0.0, 1.0]` `box`, `circle`, `arrow`, or `label` shapes (pass `shapes: []` to clear). All Overfly overlays are click-through and invisible to screenshots (`WDA_EXCLUDEFROMCAPTURE`).

## 3. MCP v2 Tool Reference (20 Tools)

| Tool | Purpose |
|---|---|
| `desktop_list_windows` | Enumerate visible windows (`hwnd`, `exe_name`, `title`, bounds, DPI, `blocked_reason`). |
| `desktop_list_installed_apps` | List open windows, Start Menu + UWP/MSIX (`shell:AppsFolder`) + `ms-settings:` apps, and coding CLIs (`query`, `refresh`). |
| `desktop_observe` | Capture HUD-excluded JPEG with optional single-pass Set-of-Marks (`annotate_som`, default `true`). |
| `desktop_zoom_inspect` | 2-pass crop-zoom with 4x4 grid + amber reticle around `(x, y)`. |
| `desktop_ui_tree` | Live Windows UI Automation tree with structural diff summary. |
| `desktop_act` | Execute one action: `click`, `click_element`, `set_element_value`, `move`, `drag`, `scroll`, `type_text`, `paste_rich`, `key`, `open_url`, `launch_app`, `open_folder`, or `wait`. |
| `window_control` | Native Win32 window management (`minimize`, `maximize`, `restore`, `snap_left`, `snap_right`, `close`). `close` requires Review Bar confirmation. |
| `desktop_batch_act` | Execute up to 8 sequential deterministic desktop actions in ONE round-trip (per-step safety-gated, halts on error/`Esc`). |
| `overlay_annotate` | Draw or clear click-through vector boxes, circles, arrows, and labels. |
| `browser_list_tabs` | List open Chrome/Edge/Brave/Electron tabs (`tab_id`, `title`, `url`, `port`). |
| `browser_switch_tab` | Activate and focus a specific browser tab by `tab_id`. |
| `browser_new_tab` | Open a new browser tab to a strict `http://` or `https://` URL. |
| `browser_inspect` | Inspect active or `tab_id`-targeted Chrome/Edge/Brave tab via Extension or CDP (shadow DOM, iframes, AX landmarks). |
| `browser_click` | Trusted click on an element indexed by `browser_inspect` (supports optional `tab_id`). |
| `browser_type` | Trusted focus + optional select-all clear (`clear: true` default) + text insert (+ optional `Enter` and `tab_id`). |
| `browser_navigate` | Navigate active or `tab_id`-targeted tab to a strict `http(s)` URL and wait for load completion. |
| `browser_read` | Extract visible title, URL, and text from the active or `tab_id`-targeted browser tab. |
| `session_status` | Read `ControlOwner`, `SafetyController`, monitors, foreground window, and latest `observation_id`. |
| `session_stop` | Out-of-band immediate preemption: aborts in-flight waits/actions, releases inputs, clears overlays. |
| `session_resume` | Explicitly clear an emergency stop or human-takeover pause. |

## 4. Safety Contract & Intentional Boundaries

- **Always pass `target_label`** on `desktop_act` and `browser_click`/`browser_type` when acting on buttons or forms so destructive targets (`Delete`, `Purchase`, `Transfer`, `Uninstall`) trigger Overfly's local Native Win32 Review Bar for physical human approval.
- **Intentional UIPI & hard-deny boundaries:** Overfly runs unelevated by design. Windows UIPI blocks injection into elevated admin/UAC prompts, and native Rust hard-denies password managers, security UI, interactive terminals (unless opted in), Overfly's own PID, `Win`/`Meta` chords, and locked desktops. Never attempt to bypass these boundaries.
- **Instant preemption:** Pressing physical `Esc` or calling `session_stop` halts in-flight MCP actions out-of-band immediately. Call `session_resume` only after the user explicitly asks to continue.
