//! Native Overfly CLI commands: `run`, `mcp`, `doctor`, `bench`, and `config`.

use crate::{cdp, core, mcp, os, runner, terminal, win};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Instant;

pub fn print_usage() {
    println!(
        "Overfly v{}\n\
         \n\
         Usage:\n\
         \x20 overfly-cli run \"<prompt>\" [--mode act|guide] [--provider P] [--model M] [--max-steps N] [--json]\n\
         \x20 overfly-cli doctor [--json]                                Check monitors/DPI, WDA, DXGI, WASAPI, CDP/Ext, DPAPI & config\n\
         \x20 overfly-cli bench [--iterations N] [--json|--csv] [--out F]  Benchmark capture, zoom crop, UIA & SoM latency\n\
         \x20 overfly-cli config [--init | --show]                         Initialize or inspect 4-role overfly.toml\n\
         \x20 overfly-cli mcp [--print-config]                             Run MCP v2 stdio server (16 tools) or print client configs\n",
        env!("CARGO_PKG_VERSION")
    );
}

pub fn print_mcp_config() {
    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "overfly-cli".to_string());

    let claude_cursor = json!({
        "mcpServers": {
            "overfly": {
                "command": exe,
                "args": ["mcp"]
            }
        }
    });

    println!("# Claude Code (.mcp.json) / Cursor (.cursor/mcp.json) / Antigravity:");
    println!(
        "{}\n",
        serde_json::to_string_pretty(&claude_cursor).unwrap_or_default()
    );
    println!("# Codex (~/.codex/config.toml):");
    println!("[mcp_servers.overfly]");
    println!("command = {:?}", exe);
    println!("args = [\"mcp\"]");
}

fn make_check(name: &str, status: &str, detail: String, fix: Option<&str>) -> Value {
    json!({
        "name": name,
        "status": status,
        "detail": detail,
        "fix": fix,
    })
}

pub fn run_doctor(as_json: bool) -> i32 {
    win::dpi::enable_per_monitor_v2_dpi();

    let primary = win::dpi::primary_screen_rect();
    let virtual_rect = win::dpi::virtual_screen_rect();
    let monitors = win::dpi::enumerate_monitors();
    let capture_exclusion = win::overlay::probe_capture_exclusion();
    let dxgi_available = win::dxgi::probe_dxgi_available();
    let audio_devices = win::audio::probe_audio_devices();
    let platform = os::platform_info();
    let coding_clis = terminal::probe_coding_clis();
    let cdp_status = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .map(|rt| rt.block_on(cdp::probe_cdp()));
    let installed_apps = win::apps::list_installed_apps();
    let desktop_unlocked = win::safety::check_desktop_unlocked();
    let windows = win::windows::list_windows().unwrap_or_default();
    let accessible_count = windows.iter().filter(|w| w.blocked_reason.is_none()).count();
    let blocked_count = windows.len().saturating_sub(accessible_count);
    let secrets_path = core::secrets::secrets_file_path();
    let secrets_exists = secrets_path.exists();
    let config_path = core::config::resolve_config_path();

    let capture_probe = match win::capture::capture_desktop(640, 72) {
        Ok(frame) => json!({
            "ok": true,
            "method": frame.capture_method,
            "size": format!("{}x{}", frame.width, frame.height),
            "capture_ms": frame.capture_ms,
        }),
        Err(e) => json!({
            "ok": false,
            "reason": e.to_string(),
        }),
    };

    let monitor_summary = monitors
        .iter()
        .map(|m| {
            format!(
                "{}:{}x{}@{}%{}",
                m.name,
                m.rect.width,
                m.rect.height,
                (m.scale_factor * 100.0).round() as i32,
                if m.is_primary { "*" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    let checks = vec![
        make_check(
            "monitors_dpi",
            "pass",
            format!("{} display(s) ({})", monitors.len(), monitor_summary),
            None,
        ),
        make_check(
            "capture_exclusion_wda",
            if capture_exclusion { "pass" } else { "warn" },
            if capture_exclusion {
                "WDA_EXCLUDEFROMCAPTURE active (HUD hidden from screenshots)".into()
            } else {
                "WDA_EXCLUDEFROMCAPTURE unavailable on this display host".into()
            },
            if capture_exclusion {
                None
            } else {
                Some("Requires Windows 10 2004+ / Windows 11 desktop compositor (DWM)")
            },
        ),
        make_check(
            "dxgi_desktop_duplication",
            if dxgi_available { "pass" } else { "warn" },
            if dxgi_available {
                "IDXGIOutputDuplication GPU fast-path available".into()
            } else {
                "Using GDI DIB fallback (DXGI duplication unavailable)".into()
            },
            if dxgi_available {
                None
            } else {
                Some("Normal in RDP/headless sessions; GPU fast-path activates on physical displays")
            },
        ),
        make_check(
            "audio_devices",
            if audio_devices.has_microphone && audio_devices.has_speaker {
                "pass"
            } else {
                "warn"
            },
            format!(
                "mic={} | speaker={}",
                if audio_devices.has_microphone { "OK" } else { "MISSING" },
                if audio_devices.has_speaker { "OK" } else { "MISSING" }
            ),
            if audio_devices.has_microphone && audio_devices.has_speaker {
                None
            } else {
                Some("Connect a microphone/headset or check Windows Privacy -> Microphone permissions")
            },
        ),
        match &cdp_status {
            Some(c) if c.connected => make_check(
                "cdp_bridge",
                "pass",
                format!(
                    "Connected on port {} ({} tab(s))",
                    c.port.unwrap_or(9222),
                    c.tab_count
                ),
                None,
            ),
            _ => make_check(
                "cdp_bridge",
                "warn",
                "No Overfly Browser Extension or Chrome/Edge DevTools port detected".into(),
                Some("Load browser-extension/ in chrome://extensions OR launch Chrome with --remote-debugging-port=9222"),
            ),
        },
        make_check(
            "secret_vault",
            "pass",
            if secrets_exists {
                format!("Encrypted OS secret vault present at {}", secrets_path.display())
            } else {
                format!(
                    "OS secret vault ready (will create {} on first API key save)",
                    secrets_path.display()
                )
            },
            None,
        ),
        match &config_path {
            Some(p) => make_check(
                "config_toml",
                "pass",
                format!("Active 4-role config loaded from {}", p.display()),
                None,
            ),
            None => make_check(
                "config_toml",
                "warn",
                "No overfly.toml found (using in-app settings & defaults)".into(),
                Some("Run `overfly-cli config --init` to create ~/.overfly/overfly.toml"),
            ),
        },
        make_check(
            "desktop_unlocked",
            if desktop_unlocked.is_ok() { "pass" } else { "fail" },
            if desktop_unlocked.is_ok() {
                "Default interactive desktop unlocked".into()
            } else {
                desktop_unlocked
                    .as_ref()
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "Locked or UAC-isolated desktop".into())
            },
            if desktop_unlocked.is_ok() {
                None
            } else {
                Some("Unlock the Windows desktop or dismiss active UAC prompt")
            },
        ),
        make_check(
            "desktop_capture_probe",
            if capture_probe["ok"] == true { "pass" } else { "fail" },
            if capture_probe["ok"] == true {
                format!(
                    "{} ({}) in {} ms",
                    capture_probe["method"].as_str().unwrap_or(""),
                    capture_probe["size"].as_str().unwrap_or(""),
                    capture_probe["capture_ms"]
                )
            } else {
                capture_probe["reason"]
                    .as_str()
                    .unwrap_or("Capture failed")
                    .to_string()
            },
            if capture_probe["ok"] == true {
                None
            } else {
                Some("Run Overfly inside an interactive logged-in desktop session")
            },
        ),
    ];

    let report = json!({
        "app": "overfly",
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "dpi_per_monitor_v2": true,
        "primary_screen": primary,
        "virtual_screen": virtual_rect,
        "monitors": monitors,
        "capture_exclusion_wda": capture_exclusion,
        "dxgi_desktop_duplication": dxgi_available,
        "platform": platform,
        "cdp": cdp_status,
        "coding_clis": coding_clis,
        "audio_devices": audio_devices,
        "installed_apps_indexed": installed_apps.len(),
        "secret_vault_path": secrets_path.display().to_string(),
        "secret_vault_exists": secrets_exists,
        "config_toml_path": config_path.as_ref().map(|p| p.display().to_string()),
        "desktop_unlocked": desktop_unlocked.is_ok(),
        "desktop_lock_detail": desktop_unlocked.err().map(|e| e.to_string()),
        "visible_windows": windows.len(),
        "accessible_windows": accessible_count,
        "hard_denied_windows": blocked_count,
        "desktop_capture_probe": capture_probe,
        "checks": checks,
    });

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        println!("Overfly Doctor v{}", env!("CARGO_PKG_VERSION"));
        println!("  Primary display:       {}x{} at ({},{})", primary.width, primary.height, primary.x, primary.y);
        println!("  Virtual desktop:       {}x{} at ({},{})", virtual_rect.width, virtual_rect.height, virtual_rect.x, virtual_rect.y);
        println!("  Indexed Windows apps:  {} (Start Menu + built-in)", installed_apps.len());
        let detected_clis: Vec<&str> = coding_clis
            .iter()
            .filter(|c| c.available)
            .map(|c| c.name.as_str())
            .collect();
        println!(
            "  Coding CLIs on PATH:   {}",
            if detected_clis.is_empty() {
                "none".into()
            } else {
                detected_clis.join(", ")
            }
        );
        println!("  Visible windows:       {} ({} accessible, {} hard-denied)", windows.len(), accessible_count, blocked_count);
        println!("\nHealth Checks:");
        for c in report["checks"].as_array().into_iter().flatten() {
            let tag = match c["status"].as_str().unwrap_or("warn") {
                "pass" => "PASS",
                "fail" => "FAIL",
                _ => "WARN",
            };
            let name = c["name"].as_str().unwrap_or("");
            let detail = c["detail"].as_str().unwrap_or("");
            println!("  [{tag}] {name:<25} {detail}");
            if let Some(fix) = c["fix"].as_str() {
                println!("         Fix: {fix}");
            }
        }
    }
    0
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = (((samples.len() - 1) as f64) * p).round() as usize;
    (samples[idx.min(samples.len() - 1)] * 100.0).round() / 100.0
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn format_bench_csv(report: &Value) -> String {
    let mut out = String::from("metric,samples,p50_ms,p95_ms,notes\n");
    let rows = [
        ("list_windows_ms", ""),
        ("capture_desktop_1280_ms", ""),
        ("zoom_crop_768_ms", "4x4 grid"),
        (
            "uia_tree_ms",
            report["uia_tree_ms"]["target"].as_str().unwrap_or(""),
        ),
        ("som_render_ms", "single-pass rgb"),
    ];
    for (key, notes) in rows {
        let entry = &report[key];
        let samples = entry["samples"].as_u64().unwrap_or(0);
        let p50 = entry["p50"].as_f64().unwrap_or(0.0);
        let p95 = entry["p95"].as_f64().unwrap_or(0.0);
        out.push_str(&format!(
            "{},{},{:.2},{:.2},{}\n",
            key,
            samples,
            p50,
            p95,
            csv_escape(notes)
        ));
    }
    out
}

pub fn run_bench(iterations: usize, as_json: bool, as_csv: bool, out_path: Option<&str>) -> i32 {
    win::dpi::enable_per_monitor_v2_dpi();
    let n = iterations.clamp(1, 50);

    let mut list_ms = Vec::with_capacity(n);
    for _ in 0..n {
        let t0 = Instant::now();
        let _ = win::windows::list_windows();
        list_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    let mut desktop_ms = Vec::new();
    let mut last_raw = None;
    for _ in 0..n {
        let t0 = Instant::now();
        if let Ok(raw) = win::capture::capture_desktop_with_rgb(1280, 74) {
            desktop_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            last_raw = Some(raw);
        } else {
            break;
        }
    }

    let primary = win::dpi::primary_screen_rect();
    let cx = primary.x + primary.width / 2;
    let cy = primary.y + primary.height / 2;
    let mut zoom_ms = Vec::new();
    for _ in 0..n.min(10) {
        let t0 = Instant::now();
        if win::capture::capture_zoom_crop(cx, cy, 220, 768, 86).is_ok() {
            zoom_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        } else {
            break;
        }
    }

    let mut uia_ms = Vec::new();
    let mut uia_target = None;
    let mut last_elements = Vec::new();
    let windows = win::windows::list_windows().unwrap_or_default();
    if let Some(target) = windows
        .iter()
        .find(|w| w.blocked_reason.is_none() && !w.is_minimized)
    {
        uia_target = Some(format!("{} ({})", target.exe_name, target.title));
        for _ in 0..n.min(10) {
            let t0 = Instant::now();
            if let Ok(tree) = win::uia::get_ui_tree(target.hwnd, 120, false) {
                uia_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                last_elements = tree.elements;
            } else {
                break;
            }
        }
    }

    let mut som_ms = Vec::new();
    if let Some(ref raw) = last_raw {
        if !raw.rgb.is_empty() && !last_elements.is_empty() {
            for _ in 0..n.min(10) {
                let t0 = Instant::now();
                if win::som::render_som_from_rgb(
                    &raw.rgb,
                    raw.frame.width,
                    raw.frame.height,
                    &raw.frame,
                    &last_elements,
                    76,
                )
                .is_ok()
                {
                    som_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                } else {
                    break;
                }
            }
        }
    }

    let report = json!({
        "iterations": n,
        "list_windows_ms": {
            "samples": list_ms.len(),
            "p50": percentile_ms(&mut list_ms.clone(), 0.50),
            "p95": percentile_ms(&mut list_ms.clone(), 0.95),
        },
        "capture_desktop_1280_ms": {
            "samples": desktop_ms.len(),
            "p50": percentile_ms(&mut desktop_ms.clone(), 0.50),
            "p95": percentile_ms(&mut desktop_ms.clone(), 0.95),
        },
        "zoom_crop_768_ms": {
            "samples": zoom_ms.len(),
            "p50": percentile_ms(&mut zoom_ms.clone(), 0.50),
            "p95": percentile_ms(&mut zoom_ms.clone(), 0.95),
        },
        "uia_tree_ms": {
            "target": uia_target,
            "samples": uia_ms.len(),
            "p50": percentile_ms(&mut uia_ms.clone(), 0.50),
            "p95": percentile_ms(&mut uia_ms.clone(), 0.95),
        },
        "som_render_ms": {
            "samples": som_ms.len(),
            "p50": percentile_ms(&mut som_ms.clone(), 0.50),
            "p95": percentile_ms(&mut som_ms.clone(), 0.95),
        }
    });

    let want_csv = as_csv || out_path.map(|p| p.to_ascii_lowercase().ends_with(".csv")).unwrap_or(false);
    if let Some(dest) = out_path {
        let p = Path::new(dest);
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = if want_csv {
            format_bench_csv(&report)
        } else {
            serde_json::to_string_pretty(&report).unwrap_or_default()
        };
        if let Err(e) = std::fs::write(p, body) {
            eprintln!("Failed writing benchmark output to {}: {e}", p.display());
            return 1;
        }
        eprintln!("Wrote benchmark results to {}", p.display());
    }

    if as_csv {
        print!("{}", format_bench_csv(&report));
    } else if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        println!("Overfly Benchmark (n = {n})");
        println!(
            "  list_windows:         p50 = {} ms | p95 = {} ms ({} samples)",
            report["list_windows_ms"]["p50"],
            report["list_windows_ms"]["p95"],
            report["list_windows_ms"]["samples"]
        );
        if !desktop_ms.is_empty() {
            println!(
                "  capture_desktop 1280: p50 = {} ms | p95 = {} ms ({} samples)",
                report["capture_desktop_1280_ms"]["p50"],
                report["capture_desktop_1280_ms"]["p95"],
                report["capture_desktop_1280_ms"]["samples"]
            );
        } else {
            println!("  capture_desktop 1280: skipped (no interactive desktop session)");
        }
        if !zoom_ms.is_empty() {
            println!(
                "  zoom_crop 768 (4x4):  p50 = {} ms | p95 = {} ms ({} samples)",
                report["zoom_crop_768_ms"]["p50"],
                report["zoom_crop_768_ms"]["p95"],
                report["zoom_crop_768_ms"]["samples"]
            );
        } else {
            println!("  zoom_crop 768 (4x4):  skipped");
        }
        if !uia_ms.is_empty() {
            println!(
                "  uia_tree:             p50 = {} ms | p95 = {} ms (target: {})",
                report["uia_tree_ms"]["p50"],
                report["uia_tree_ms"]["p95"],
                uia_target.as_deref().unwrap_or("none")
            );
        } else {
            println!("  uia_tree:             skipped (no visible accessible window)");
        }
        if !som_ms.is_empty() {
            println!(
                "  som_render (1-pass):  p50 = {} ms | p95 = {} ms ({} samples)",
                report["som_render_ms"]["p50"],
                report["som_render_ms"]["p95"],
                report["som_render_ms"]["samples"]
            );
        } else {
            println!("  som_render (1-pass):  skipped (no UIA elements captured)");
        }
    }
    0
}

pub fn run_config(init: bool) -> i32 {
    if init {
        match core::config::write_default_config_if_missing() {
            Ok(path) => {
                println!("Overfly 4-role config ready at: {}", path.display());
                0
            }
            Err(e) => {
                eprintln!("Failed initializing overfly.toml: {e}");
                1
            }
        }
    } else {
        let cfg = core::config::load_overfly_toml();
        println!("{}", serde_json::to_string_pretty(&cfg).unwrap_or_default());
        if cfg.source_path.is_none() {
            eprintln!(
                "Hint: No overfly.toml found yet. Run `overfly-cli config --init` to create {}.",
                core::config::default_config_path().display()
            );
        }
        0
    }
}

/// Dispatches CLI subcommands (`run`, `mcp`, `doctor`, `bench`, `config`, `help`).
/// Returns `Some(exit_code)` if a CLI command was handled, or `None` to launch the Tauri GUI.
pub fn dispatch_cli(args: &[String]) -> Option<i32> {
    let cmd = args.first().map(String::as_str)?;
    let rest = &args[1..];
    let has_flag = |flag: &str| rest.iter().any(|a| a == flag);

    match cmd {
        "run" => {
            let mut opts = runner::RunCliOptions {
                mode: "act".to_string(),
                as_json: has_flag("--json"),
                ..Default::default()
            };
            let mut prompt_parts: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--mode" => {
                        if let Some(v) = rest.get(i + 1) {
                            opts.mode = v.clone();
                            i += 1;
                        }
                    }
                    "--provider" => {
                        if let Some(v) = rest.get(i + 1) {
                            opts.provider = Some(v.clone());
                            i += 1;
                        }
                    }
                    "--model" => {
                        if let Some(v) = rest.get(i + 1) {
                            opts.model = Some(v.clone());
                            i += 1;
                        }
                    }
                    "--base-url" => {
                        if let Some(v) = rest.get(i + 1) {
                            opts.base_url = Some(v.clone());
                            i += 1;
                        }
                    }
                    "--max-steps" => {
                        if let Some(v) = rest.get(i + 1).and_then(|s| s.parse::<usize>().ok()) {
                            opts.max_steps = Some(v);
                            i += 1;
                        }
                    }
                    "--json" => {}
                    other if !other.starts_with("--") => prompt_parts.push(other.to_string()),
                    _ => {}
                }
                i += 1;
            }
            opts.prompt = prompt_parts.join(" ");
            Some(runner::run_headless(opts))
        }
        "mcp" => {
            if has_flag("--print-config") {
                print_mcp_config();
                return Some(0);
            }
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Failed to create tokio runtime for MCP");
            match rt.block_on(mcp::serve_stdio()) {
                Ok(()) => Some(0),
                Err(e) => {
                    eprintln!("Overfly MCP error: {e}");
                    Some(1)
                }
            }
        }
        "doctor" => Some(run_doctor(has_flag("--json"))),
        "bench" => {
            let mut iters = 10usize;
            let mut out_path: Option<String> = None;
            for i in 0..rest.len() {
                if rest[i] == "--iterations" {
                    if let Some(v) = rest.get(i + 1).and_then(|s| s.parse::<usize>().ok()) {
                        iters = v;
                    }
                } else if rest[i] == "--out" {
                    if let Some(p) = rest.get(i + 1) {
                        out_path = Some(p.clone());
                    }
                }
            }
            Some(run_bench(
                iters,
                has_flag("--json"),
                has_flag("--csv"),
                out_path.as_deref(),
            ))
        }
        "config" => Some(run_config(has_flag("--init"))),
        "-h" | "--help" | "help" => {
            print_usage();
            Some(0)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bench_report_as_valid_csv() {
        let sample = json!({
            "iterations": 3,
            "list_windows_ms": { "samples": 3, "p50": 1.25, "p95": 2.5 },
            "capture_desktop_1280_ms": { "samples": 3, "p50": 14.2, "p95": 18.8 },
            "zoom_crop_768_ms": { "samples": 3, "p50": 9.1, "p95": 11.0 },
            "uia_tree_ms": { "target": "notepad.exe (Notes, Draft)", "samples": 3, "p50": 21.0, "p95": 25.0 },
            "som_render_ms": { "samples": 3, "p50": 6.5, "p95": 8.0 }
        });
        let csv = format_bench_csv(&sample);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], "metric,samples,p50_ms,p95_ms,notes");
        assert_eq!(lines.len(), 6);
        assert!(lines[1].starts_with("list_windows_ms,3,1.25,2.50,"));
        assert!(lines[3].starts_with("zoom_crop_768_ms,3,9.10,11.00,4x4 grid"));
        assert!(lines[4].contains("\"notepad.exe (Notes, Draft)\""));
    }
}
