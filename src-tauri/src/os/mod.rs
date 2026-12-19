//! Cross-OS platform capabilities & native macOS / Linux desktop automation backends.
//!
//! - Windows: `crate::win` (Win32 / DXGI-DD / UIA / tiny-skia / WASAPI / COM ducking)
//! - macOS:   `crate::os::macos` (screencapture / JXA System Events AX / open / pbcopy)
//! - Linux:   `crate::os::linux` (grim|scrot / wmctrl|xdotool / xdg-open / wl-copy|xclip)
//! - Shared:  `crate::cdp` (Chrome/Edge/Electron CDP), `crate::terminal` (`opencode`/shell),
//!            `crate::core::owner` (ControlOwner), `crate::win::som` (Set-of-Marks), `crate::mcp`

use crate::win::OverflyError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "linux")]
pub mod linux;

const MACOS_BLOCKED_APPS: &[&str] = &[
    "terminal",
    "iterm",
    "iterm2",
    "warp",
    "alacritty",
    "kitty",
    "wezterm",
    "1password",
    "bitwarden",
    "keepassxc",
    "keychain access",
    "sh",
    "bash",
    "zsh",
    "osascript",
];

const LINUX_BLOCKED_APPS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "python",
    "python3",
    "perl",
    "ruby",
    "node",
    "sudo",
    "su",
    "pkexec",
    "rm",
    "dd",
    "mkfs",
    "shutdown",
    "reboot",
    "gnome-terminal",
    "konsole",
    "xfce4-terminal",
    "alacritty",
    "kitty",
    "wezterm",
    "xterm",
    "terminator",
    "keepassxc",
    "1password",
    "bitwarden",
];

static PRIVATE_CAPTURE_SEQ: AtomicU64 = AtomicU64::new(1);

/// RAII cleanup guard ensuring temporary capture files are removed on both success and error.
pub struct TempFileGuard(pub PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Validates a macOS application name before passing it to `open -a`:
/// rejects empty names, leading `-` (flag injection), control characters, path traversal/separators,
/// and hard-denied shells, terminals, and password managers.
pub fn validate_macos_launch_app(name: &str) -> Result<String, OverflyError> {
    if name.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
        return Err(OverflyError::InvalidInput(
            "macOS app name contains invalid control characters".into(),
        ));
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(OverflyError::InvalidInput("macOS app name is empty".into()));
    }
    if trimmed.starts_with('-') {
        return Err(OverflyError::InvalidInput(format!(
            "macOS app name '{trimmed}' cannot start with '-'"
        )));
    }
    if trimmed.contains("..") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(OverflyError::InvalidInput(format!(
            "macOS app name '{trimmed}' cannot contain path separators or traversal"
        )));
    }
    let lower = trimmed.to_ascii_lowercase();
    let stem = lower.strip_suffix(".app").unwrap_or(&lower).trim();
    if MACOS_BLOCKED_APPS.iter().any(|b| *b == stem || *b == lower) {
        return Err(OverflyError::HardDenied(format!(
            "macOS application '{trimmed}' is hard-denied by native safety policy"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates and normalizes a Linux application launch target before spawning:
/// rejects empty names, leading `-`, path separators/traversal, shell metacharacters,
/// and hard-denied shells, interpreters, privileged tools, terminals, and password managers.
pub fn validate_linux_launch_app(name: &str) -> Result<String, OverflyError> {
    if name.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
        return Err(OverflyError::InvalidInput(
            "Linux app name contains invalid control characters".into(),
        ));
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(OverflyError::InvalidInput("Linux app name is empty".into()));
    }
    if trimmed.starts_with('-') {
        return Err(OverflyError::InvalidInput(format!(
            "Linux app name '{trimmed}' cannot start with '-'"
        )));
    }
    if trimmed.contains("..") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(OverflyError::InvalidInput(format!(
            "Linux app name '{trimmed}' cannot contain path separators or traversal"
        )));
    }
    if trimmed.chars().any(|c| {
        matches!(
            c,
            ';' | '|' | '&' | '$' | '`' | '(' | ')' | '<' | '>' | '*' | '?' | '{' | '}' | '\'' | '"'
        )
    }) {
        return Err(OverflyError::InvalidInput(format!(
            "Linux app name '{trimmed}' contains forbidden shell metacharacters"
        )));
    }

    let lower = trimmed.to_ascii_lowercase();
    let exe = match lower.as_str() {
        "chrome" | "google chrome" => "google-chrome",
        "code" | "vscode" => "code",
        "firefox" => "firefox",
        "explorer" | "files" => "xdg-open",
        _ => {
            if trimmed.chars().any(char::is_whitespace) {
                return Err(OverflyError::InvalidInput(format!(
                    "Linux app executable '{trimmed}' cannot contain whitespace or arguments"
                )));
            }
            trimmed
        }
    };

    let exe_lower = exe.to_ascii_lowercase();
    if LINUX_BLOCKED_APPS
        .iter()
        .any(|b| *b == lower || *b == exe_lower)
    {
        return Err(OverflyError::HardDenied(format!(
            "Linux application '{trimmed}' is hard-denied by native safety policy"
        )));
    }

    Ok(exe.to_string())
}

/// Allocates a unique per-capture filename inside a user-private directory (`~/.overfly/tmp`,
/// created with `0700` on Unix) using PID + epoch nanos + monotonic counter to prevent `/tmp`
/// symlink races.
pub fn unique_private_capture_path(prefix: &str, ext: &str) -> Result<PathBuf, OverflyError> {
    let dir = crate::core::secrets::overfly_home_dir().join("tmp");
    std::fs::create_dir_all(&dir)
        .map_err(|e| OverflyError::Win32(format!("Failed to create private tmp dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| OverflyError::Win32(format!("Failed to set 0700 on tmp dir: {e}")))?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = PRIVATE_CAPTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    Ok(dir.join(format!("{prefix}_{pid}_{nanos}_{seq}.{ext}")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub capture_backend: String,
    pub accessibility_backend: String,
    pub input_backend: String,
    pub audio_backend: String,
    pub cdp_bridge: bool,
    pub terminal_bridge: bool,
}

pub fn platform_info() -> PlatformInfo {
    #[cfg(target_os = "windows")]
    {
        PlatformInfo {
            os: "windows".into(),
            arch: std::env::consts::ARCH.into(),
            capture_backend: "DXGI Desktop Duplication + PrintWindow + GDI".into(),
            accessibility_backend: "Windows UI Automation (depth 20 + Chromium WM_GETOBJECT wake-up)".into(),
            input_backend: "Win32 SendInput (60 Hz glide + cursor beacon)".into(),
            audio_backend: "Native WASAPI 16k/24k + COM Audio Ducking + EchoGate".into(),
            cdp_bridge: true,
            terminal_bridge: true,
        }
    }
    #[cfg(target_os = "macos")]
    {
        PlatformInfo {
            os: "macos".into(),
            arch: std::env::consts::ARCH.into(),
            capture_backend: "macOS screencapture".into(),
            accessibility_backend: "macOS Accessibility (System Events JXA)".into(),
            input_backend: "AppleScript / CGEvent / cliclick".into(),
            audio_backend: "CoreAudio / WebAudio".into(),
            cdp_bridge: true,
            terminal_bridge: true,
        }
    }
    #[cfg(target_os = "linux")]
    {
        PlatformInfo {
            os: "linux".into(),
            arch: std::env::consts::ARCH.into(),
            capture_backend: "grim (Wayland) / scrot (X11)".into(),
            accessibility_backend: "wmctrl / xdotool + CDP DOM".into(),
            input_backend: "xdotool / ydotool".into(),
            audio_backend: "PipeWire / PulseAudio / WebAudio".into(),
            cdp_bridge: true,
            terminal_bridge: true,
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        PlatformInfo {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            capture_backend: "Fallback".into(),
            accessibility_backend: "CDP DOM".into(),
            input_backend: "Fallback".into(),
            audio_backend: "WebAudio".into(),
            cdp_bridge: true,
            terminal_bridge: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_valid_platform_info_for_host_os() {
        let info = platform_info();
        assert_eq!(info.os, std::env::consts::OS);
        assert!(info.cdp_bridge);
        assert!(info.terminal_bridge);
    }

    #[test]
    fn validates_macos_and_linux_launch_targets_and_private_capture_paths() {
        // macOS safe apps
        assert_eq!(validate_macos_launch_app("Safari").unwrap(), "Safari");
        assert_eq!(validate_macos_launch_app("Google Chrome").unwrap(), "Google Chrome");
        // macOS rejected inputs (empty, flags, traversal, control chars, shells/terminals/pw managers)
        for bad in [
            "",
            "   ",
            "-a",
            "--args",
            "../Terminal",
            "/Applications/Safari.app",
            "Terminal",
            "Terminal.app",
            "iTerm",
            "Warp",
            "Alacritty",
            "1Password",
            "Bitwarden",
            "KeePassXC",
            "Keychain Access",
            "bash",
            "zsh",
            "osascript",
            "Safari\n",
        ] {
            assert!(
                validate_macos_launch_app(bad).is_err(),
                "expected macOS launch target to be rejected: {bad:?}"
            );
        }

        // Linux safe apps + aliases
        assert_eq!(validate_linux_launch_app("firefox").unwrap(), "firefox");
        assert_eq!(validate_linux_launch_app("chrome").unwrap(), "google-chrome");
        assert_eq!(validate_linux_launch_app("vscode").unwrap(), "code");
        assert_eq!(validate_linux_launch_app("files").unwrap(), "xdg-open");
        // Linux rejected inputs (empty, flags, traversal, shell metachars, shells/privileged/terminals/pw)
        for bad in [
            "",
            "-e",
            "../bin/sh",
            "/usr/bin/bash",
            "firefox;rm -rf /",
            "firefox | sh",
            "firefox --new-window",
            "sh",
            "bash",
            "zsh",
            "python3",
            "perl",
            "node",
            "sudo",
            "su",
            "pkexec",
            "rm",
            "dd",
            "mkfs",
            "shutdown",
            "reboot",
            "gnome-terminal",
            "konsole",
            "alacritty",
            "xterm",
            "keepassxc",
            "1password",
            "bitwarden",
            "firefox\r",
        ] {
            assert!(
                validate_linux_launch_app(bad).is_err(),
                "expected Linux launch target to be rejected: {bad:?}"
            );
        }

        // Private per-capture paths must be unique, inside .overfly/tmp, and auto-cleaned by TempFileGuard
        let p1 = unique_private_capture_path("overfly_test", "png").unwrap();
        let p2 = unique_private_capture_path("overfly_test", "png").unwrap();
        assert_ne!(p1, p2);
        assert!(p1.to_string_lossy().contains(".overfly"));
        std::fs::write(&p1, b"test").unwrap();
        {
            let _guard = TempFileGuard(p1.clone());
            assert!(p1.exists());
        }
        assert!(!p1.exists(), "TempFileGuard must delete temp file on drop");
    }
}
