//! Declarative 4-role `overfly.toml` configuration (`[speech]`, `[brain]`, `[motor]`, `[verify]`).
//!
//! Searches `./overfly.toml` (project override) first, then `~/.overfly/overfly.toml`.
//! Zero external TOML crate required — parses standard sections, strings, numbers, and booleans cleanly.

use crate::core::secrets::overfly_home_dir;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SpeechRoleConfig {
    pub mode: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub hands_free: Option<bool>,
    pub speak_replies: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BrainRoleConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub custom_preset: Option<String>,
    pub responses_api: Option<bool>,
    pub max_steps: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MotorRoleConfig {
    pub confirm_risky_actions: Option<bool>,
    pub allow_developer_terminals: Option<bool>,
    pub live_fps: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct VerifyRoleConfig {
    pub settle_timeout_ms: Option<u64>,
    pub confirm_drift_max_delta: Option<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OverflyTomlConfig {
    pub source_path: Option<String>,
    pub speech: SpeechRoleConfig,
    pub brain: BrainRoleConfig,
    pub motor: MotorRoleConfig,
    pub verify: VerifyRoleConfig,
}

pub const EXAMPLE_OVERFLY_TOML: &str = r#"# Overfly V4 — Declarative 4-Role Desktop Agent Configuration
# Place at ~/.overfly/overfly.toml (or ./overfly.toml for per-workspace overrides).
# API keys are NEVER stored here — they live encrypted in Windows DPAPI (~/.overfly/secrets.dpapi).

[speech]
mode = "auto"                  # auto | groq | openai | custom | webspeech
# model = "whisper-large-v3-turbo"
hands_free = false             # true = continuous always-listening voice with barge-in
speak_replies = false          # true = read assistant responses aloud

[brain]
provider = "ollama"            # gemini | openai | anthropic | ollama | custom
model = "qwen2.5vl:7b"         # or "gemini-2.5-flash", "gpt-4.1", "claude-sonnet-4-20250514"
# base_url = "http://127.0.0.1:11434"
# custom_preset = "openrouter"
responses_api = false          # auto-enabled for gpt-5 / o3 / o4 / codex
max_steps = 12

[motor]
confirm_risky_actions = true   # Native Win32 inline Review Bar for delete/send/pay/terminal
allow_developer_terminals = false
live_fps = 1.0

[verify]
settle_timeout_ms = 420
confirm_drift_max_delta = 8
"#;

pub fn default_config_path() -> PathBuf {
    overfly_home_dir().join("overfly.toml")
}

pub fn resolve_config_path() -> Option<PathBuf> {
    let local = PathBuf::from("overfly.toml");
    if local.exists() {
        return Some(local);
    }
    let home_cfg = default_config_path();
    if home_cfg.exists() {
        return Some(home_cfg);
    }
    None
}

fn strip_inline_comment(raw: &str) -> &str {
    let mut in_quotes = false;
    let mut quote_char = '\0';
    for (idx, ch) in raw.char_indices() {
        if in_quotes {
            if ch == quote_char {
                in_quotes = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch == '#' {
            return &raw[..idx];
        }
    }
    raw
}

fn unquote(raw: &str) -> String {
    let t = raw.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn parse_overfly_toml(text: &str) -> OverflyTomlConfig {
    let mut cfg = OverflyTomlConfig::default();
    let mut section = String::new();

    for raw_line in text.lines() {
        let line = strip_inline_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val_raw = v.trim();
        let val_str = unquote(val_raw);

        match section.as_str() {
            "speech" => match key.as_str() {
                "mode" => cfg.speech.mode = Some(val_str),
                "model" => cfg.speech.model = Some(val_str),
                "base_url" => cfg.speech.base_url = Some(val_str),
                "hands_free" => cfg.speech.hands_free = val_raw.parse().ok(),
                "speak_replies" => cfg.speech.speak_replies = val_raw.parse().ok(),
                _ => {}
            },
            "brain" => match key.as_str() {
                "provider" => cfg.brain.provider = Some(val_str),
                "model" => cfg.brain.model = Some(val_str),
                "base_url" => cfg.brain.base_url = Some(val_str),
                "custom_preset" => cfg.brain.custom_preset = Some(val_str),
                "responses_api" => cfg.brain.responses_api = val_raw.parse().ok(),
                "max_steps" => cfg.brain.max_steps = val_raw.parse().ok(),
                _ => {}
            },
            "motor" => match key.as_str() {
                "confirm_risky_actions" => cfg.motor.confirm_risky_actions = val_raw.parse().ok(),
                "allow_developer_terminals" => {
                    cfg.motor.allow_developer_terminals = val_raw.parse().ok();
                }
                "live_fps" => cfg.motor.live_fps = val_raw.parse().ok(),
                _ => {}
            },
            "verify" => match key.as_str() {
                "settle_timeout_ms" => cfg.verify.settle_timeout_ms = val_raw.parse().ok(),
                "confirm_drift_max_delta" => {
                    cfg.verify.confirm_drift_max_delta = val_raw.parse().ok();
                }
                _ => {}
            },
            _ => {}
        }
    }
    cfg
}

pub fn load_overfly_toml() -> OverflyTomlConfig {
    let Some(path) = resolve_config_path() else {
        return OverflyTomlConfig::default();
    };
    load_overfly_toml_from(&path).unwrap_or_default()
}

pub fn load_overfly_toml_from(path: &Path) -> Result<OverflyTomlConfig, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    let mut cfg = parse_overfly_toml(&text);
    cfg.source_path = Some(path.display().to_string());
    Ok(cfg)
}

pub fn write_default_config_if_missing() -> Result<PathBuf, String> {
    let path = default_config_path();
    if path.exists() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, EXAMPLE_OVERFLY_TOML)
        .map_err(|e| format!("Failed writing {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_four_role_overfly_toml_cleanly() {
        let cfg = parse_overfly_toml(EXAMPLE_OVERFLY_TOML);
        assert_eq!(cfg.speech.mode.as_deref(), Some("auto"));
        assert_eq!(cfg.speech.hands_free, Some(false));
        assert_eq!(cfg.brain.provider.as_deref(), Some("ollama"));
        assert_eq!(cfg.brain.model.as_deref(), Some("qwen2.5vl:7b"));
        assert_eq!(cfg.brain.max_steps, Some(12));
        assert_eq!(cfg.motor.confirm_risky_actions, Some(true));
        assert_eq!(cfg.motor.allow_developer_terminals, Some(false));
        assert_eq!(cfg.motor.live_fps, Some(1.0));
        assert_eq!(cfg.verify.settle_timeout_ms, Some(420));
        assert_eq!(cfg.verify.confirm_drift_max_delta, Some(8));
    }
}
