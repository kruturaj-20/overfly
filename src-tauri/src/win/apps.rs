//! Smart Windows App Launcher: Built-in + Safe `ms-settings:` + Start Menu (`.lnk`) +
//! Windows Store / UWP / MSIX (`shell:AppsFolder` AUMIDs via Win32).
//!
//! Indexes desktop, UWP/MSIX, and safe Settings targets with a refreshable cache and
//! launches matched apps cleanly via Win32 `ShellExecuteW` (zero `cmd.exe` / `powershell.exe`
//! overhead, with strict `SafetyController` enforcement against terminals & security tools).

use crate::win::safety::SafetyController;
use crate::win::OverflyError;
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(windows)]
use ::windows::core::PCWSTR;
#[cfg(windows)]
use ::windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
#[cfg(windows)]
use ::windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem,
    ShellExecuteW, KF_FLAG_DEFAULT, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
#[cfg(windows)]
use ::windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledApp {
    pub name: String,
    pub target: String,
    pub source: String, // "builtin" | "settings" | "start_menu" | "uwp" | "apps_folder"
}

struct CachedAppIndex {
    apps: Vec<InstalledApp>,
    refreshed_at: Instant,
}

const APP_INDEX_TTL: Duration = Duration::from_secs(60);
const APP_INDEX_RETRY_REFRESH_AGE: Duration = Duration::from_secs(5);

static APP_INDEX: Lazy<RwLock<Option<CachedAppIndex>>> = Lazy::new(|| RwLock::new(None));

const SKIP_SHORTCUT_WORDS: &[&str] = &[
    "uninstall",
    "remove ",
    "readme",
    "help",
    "manual",
    "documentation",
    "website",
    "release notes",
    "license",
    "command prompt",
    "powershell",
    "terminal",
    "developer command",
];

/// Permanently blocked app/AUMID/title substrings for security & privileged system tools.
const ALWAYS_BLOCKED_APP_TOKENS: &[&str] = &[
    "sechealthui",
    "windowsdefender",
    "windows security",
    "windows defender",
    "registry editor",
    "task manager",
    "user account control",
    "credentialuibroker",
    "lockapp",
    "logonui",
    "1password",
    "bitwarden",
    "keepass",
    "dashlane",
    "lastpass",
    "regedit",
    "taskmgr",
    "runas",
    "consent.exe",
    "mmc.exe",
    "perfmon",
];

const TERMINAL_APP_TOKENS: &[&str] = &[
    "windowsterminal",
    "windows terminal",
    "powershell",
    "pwsh",
    "command prompt",
    "cmd.exe",
    "wt.exe",
    "conhost",
    "alacritty",
    "wezterm",
    "mintty",
    "bash.exe",
];

/// Windows LOLBins and high-risk system administration utilities blocked unconditionally
/// (matched case-insensitively by basename/stem with or without `.exe` or full path).
const BLOCKED_LOLBINS: &[&str] = &[
    "mshta",
    "wscript",
    "cscript",
    "rundll32",
    "regsvr32",
    "msiexec",
    "certutil",
    "bitsadmin",
    "schtasks",
    "wmic",
    "bcdedit",
    "diskpart",
    "vssadmin",
    "shutdown",
    "format",
    "net",
    "net1",
    "sc",
    "control",
    "reg",
    "regedit",
    "taskkill",
    "runas",
];

/// Direct script, installer, and registry file extensions blocked from launching.
const BLOCKED_SCRIPT_EXTENSIONS: &[&str] = &[
    ".bat", ".cmd", ".ps1", ".psm1", ".psd1", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh",
    ".hta", ".msi", ".msp", ".mst", ".scr", ".reg", ".inf", ".cpl", ".pif", ".com",
];

/// Safe everyday Windows Settings pages indexed for discovery and allowed via `ms-settings:`.
const SAFE_SETTINGS_PAGES: &[(&str, &str)] = &[
    ("Settings", "ms-settings:"),
    ("Display Settings", "ms-settings:display"),
    ("Bluetooth Settings", "ms-settings:bluetooth"),
    ("Sound Settings", "ms-settings:sound"),
    ("Network Settings", "ms-settings:network"),
    ("Wi-Fi Settings", "ms-settings:network-wifi"),
    ("Apps Settings", "ms-settings:appsfeatures"),
    ("Personalization Settings", "ms-settings:personalization"),
    ("Battery Settings", "ms-settings:powersleep"),
    ("Notifications Settings", "ms-settings:notifications"),
    ("Date & Time Settings", "ms-settings:dateandtime"),
    ("Default Apps Settings", "ms-settings:defaultapps"),
    ("Storage Settings", "ms-settings:storagesense"),
    ("Printers & Scanners Settings", "ms-settings:printers"),
    ("Mouse & Touchpad Settings", "ms-settings:mousetouchpad"),
    ("Accessibility Settings", "ms-settings:easeofaccess"),
    ("About PC Settings", "ms-settings:about"),
    ("Clipboard Settings", "ms-settings:clipboard"),
    ("Multitasking Settings", "ms-settings:multitasking"),
];

/// Additional benign `ms-settings:` URIs allowed when invoked directly.
const EXTRA_SAFE_SETTINGS_URIS: &[&str] = &[
    "ms-settings:nightlight",
    "ms-settings:connecteddevices",
    "ms-settings:apps-volume",
    "ms-settings:network-status",
    "ms-settings:network-ethernet",
    "ms-settings:network-airplanemode",
    "ms-settings:network-vpn",
    "ms-settings:personalization-background",
    "ms-settings:colors",
    "ms-settings:themes",
    "ms-settings:taskbar",
    "ms-settings:batterysaver",
    "ms-settings:quiethours",
    "ms-settings:startupapps",
    "ms-settings:regionlanguage",
    "ms-settings:typing",
];

/// Validates that a `ms-settings:` URI is in Overfly's safe allowlist and blocks security,
/// account, recovery, developer-mode, and arbitrary unknown Settings pages.
pub fn validate_settings_uri(raw: &str) -> Result<String, OverflyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(OverflyError::InvalidInput("Invalid ms-settings URI".into()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("ms-settings:") {
        return Err(OverflyError::InvalidInput(format!(
            "Not a ms-settings: URI: '{trimmed}'"
        )));
    }
    let allowed = SAFE_SETTINGS_PAGES
        .iter()
        .any(|(_, uri)| *uri == lower)
        || EXTRA_SAFE_SETTINGS_URIS.iter().any(|uri| *uri == lower);
    if !allowed {
        return Err(OverflyError::HardDenied(format!(
            "Settings URI '{trimmed}' is blocked by native safety policy"
        )));
    }
    Ok(lower)
}

/// Formats a UWP / MSIX AUMID (or AppsFolder parsing name) into the exact `shell:AppsFolder\<AUMID>`
/// launch target accepted by Win32 `ShellExecuteW`.
pub fn format_aumid_shell_target(target: &str) -> String {
    let trimmed = target.trim();
    if trimmed.to_ascii_lowercase().starts_with("shell:appsfolder\\") {
        trimmed.to_string()
    } else {
        format!("shell:AppsFolder\\{trimmed}")
    }
}

/// Strictly validates a `shell:AppsFolder\<AUMID>` or raw UWP AUMID target before passing it
/// to `ShellExecuteW`. Rejects empty strings, `..`, path separators, whitespace, quotes,
/// control characters, non-AUMID characters, and hard-denied apps.
pub fn validate_aumid_shell_target(raw: &str) -> Result<String, OverflyError> {
    if raw.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
        return Err(OverflyError::InvalidInput(
            "Invalid shell:AppsFolder AUMID target (control characters rejected)".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OverflyError::InvalidInput(
            "Empty shell:AppsFolder AUMID target".into(),
        ));
    }

    let aumid = if trimmed.len() >= 17
        && trimmed[..17].eq_ignore_ascii_case("shell:appsfolder\\")
    {
        &trimmed[17..]
    } else {
        trimmed
    };

    if aumid.is_empty()
        || aumid.contains("..")
        || aumid.contains('/')
        || aumid.contains('\\')
        || aumid.contains('"')
        || aumid.contains('\'')
        || aumid
            .chars()
            .any(|c| c.is_whitespace() || (c as u32) < 0x20 || (c as u32) == 0x7f)
        || !aumid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '!' | '-'))
    {
        return Err(OverflyError::InvalidInput(format!(
            "Malformed shell:AppsFolder AUMID target: '{trimmed}'"
        )));
    }

    if let Some(reason) = blocked_reason_for_app(aumid, aumid) {
        return Err(OverflyError::HardDenied(reason));
    }
    if let Some(reason) = blocked_reason_for_app(trimmed, trimmed) {
        return Err(OverflyError::HardDenied(reason));
    }

    Ok(format!("shell:AppsFolder\\{aumid}"))
}

fn is_blocked_lolbin_candidate(raw: &str) -> bool {
    let cleaned = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if cleaned.is_empty() {
        return false;
    }
    let first_token = cleaned
        .split_whitespace()
        .next()
        .unwrap_or(cleaned)
        .trim_matches(|c| c == '"' || c == '\'');

    for candidate in [cleaned, first_token] {
        let base = candidate
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(candidate)
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        let stem = base.strip_suffix(".exe").unwrap_or(&base);
        if BLOCKED_LOLBINS.iter().any(|b| *b == stem) {
            return true;
        }
    }
    false
}

fn has_blocked_script_extension(raw: &str) -> bool {
    let cleaned = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if cleaned.is_empty() {
        return false;
    }
    let first_token = cleaned
        .split_whitespace()
        .next()
        .unwrap_or(cleaned)
        .trim_matches(|c| c == '"' || c == '\'');

    for candidate in [cleaned, first_token] {
        let norm = candidate
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace() || c == '"' || c == '\'')
            .to_ascii_lowercase();
        if BLOCKED_SCRIPT_EXTENSIONS.iter().any(|ext| norm.ends_with(ext)) {
            return true;
        }
    }
    false
}

/// Returns `true` when `raw` looks like a Windows UWP/MSIX AUMID (`PackageFamilyName!AppId`).
pub fn is_uwp_aumid(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty()
        || t.contains('\\')
        || t.contains('/')
        || t.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    if let Some((pkg, app_id)) = t.split_once('!') {
        !pkg.is_empty() && !app_id.is_empty() && pkg.contains('_')
    } else {
        false
    }
}

/// Checks whether an app name or target (exe, `.lnk`, AUMID, or `ms-settings:` URI) is blocked
/// by Overfly's native safety policy.
pub fn blocked_reason_for_app(name: &str, target: &str) -> Option<String> {
    let name_trim = name.trim();
    let target_trim = target.trim();
    let name_lower = name_trim.to_ascii_lowercase();
    let target_lower = target_trim.to_ascii_lowercase();

    if target_lower.starts_with("ms-settings:") {
        return validate_settings_uri(target_trim).err().map(|e| e.to_string());
    }

    if is_blocked_lolbin_candidate(name_trim) || is_blocked_lolbin_candidate(target_trim) {
        return Some(format!(
            "System utility / LOLBin '{name_trim}' is hard-denied by native safety policy"
        ));
    }

    if has_blocked_script_extension(name_trim) || has_blocked_script_extension(target_trim) {
        return Some(format!(
            "Direct script, installer, or registry target '{target_trim}' is hard-denied by native safety policy"
        ));
    }

    for token in ALWAYS_BLOCKED_APP_TOKENS {
        if name_lower.contains(token) || target_lower.contains(token) {
            return Some(format!(
                "Application '{name_trim}' is hard-denied by native safety policy"
            ));
        }
    }

    let ctrl = SafetyController::global();
    if !ctrl.allow_terminals() {
        for token in TERMINAL_APP_TOKENS {
            if name_lower.contains(token) || target_lower.contains(token) {
                return Some(format!(
                    "Terminal '{name_trim}' is blocked by default — enable 'Allow developer terminals' in Settings"
                ));
            }
        }
    }

    let name_exe = if name_lower.ends_with(".exe") {
        name_lower.clone()
    } else {
        format!("{name_lower}.exe")
    };
    if let Some(reason) = ctrl.blocked_reason_for_target(0, &name_exe, name_trim) {
        return Some(reason);
    }

    let target_base = Path::new(target_trim)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(target_trim);
    let target_exe = if target_base.to_ascii_lowercase().ends_with(".exe") {
        target_base.to_string()
    } else {
        format!("{target_base}.exe")
    };
    ctrl.blocked_reason_for_target(0, &target_exe, name_trim)
}

fn builtin_apps() -> Vec<InstalledApp> {
    let mut out = Vec::new();
    for (name, exe) in [
        ("Notepad", "notepad.exe"),
        ("Calculator", "calc.exe"),
        ("Paint", "mspaint.exe"),
        ("File Explorer", "explorer.exe"),
        ("Snipping Tool", "SnippingTool.exe"),
    ] {
        out.push(InstalledApp {
            name: name.into(),
            target: exe.into(),
            source: "builtin".into(),
        });
    }

    for &(name, uri) in SAFE_SETTINGS_PAGES {
        out.push(InstalledApp {
            name: name.into(),
            target: uri.into(),
            source: "settings".into(),
        });
    }

    let mut push_if_exists = |name: &str, candidates: &[String]| {
        for c in candidates {
            if Path::new(c).exists() {
                out.push(InstalledApp {
                    name: name.to_string(),
                    target: c.clone(),
                    source: "builtin".into(),
                });
                return;
            }
        }
    };

    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    push_if_exists(
        "Google Chrome",
        &[
            r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(),
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe".into(),
            format!(r"{local}\Google\Chrome\Application\chrome.exe"),
        ],
    );
    push_if_exists(
        "Microsoft Edge",
        &[
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe".into(),
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe".into(),
        ],
    );
    push_if_exists(
        "Mozilla Firefox",
        &[
            r"C:\Program Files\Mozilla Firefox\firefox.exe".into(),
            r"C:\Program Files (x86)\Mozilla Firefox\firefox.exe".into(),
        ],
    );
    push_if_exists(
        "Visual Studio Code",
        &[
            format!(r"{local}\Programs\Microsoft VS Code\Code.exe"),
            r"C:\Program Files\Microsoft VS Code\Code.exe".into(),
        ],
    );
    push_if_exists(
        "Brave",
        &[
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe".into(),
            format!(r"{local}\BraveSoftware\Brave-Browser\Application\brave.exe"),
        ],
    );
    out
}

fn scan_lnk_dir(dir: &Path, depth: usize, seen: &mut HashSet<String>, out: &mut Vec<InstalledApp>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_lnk_dir(&path, depth + 1, seen, out);
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let clean = stem.trim();
        if clean.is_empty() {
            continue;
        }
        let lower = clean.to_ascii_lowercase();
        if SKIP_SHORTCUT_WORDS.iter().any(|w| lower.contains(w)) {
            continue;
        }
        let target = path.to_string_lossy().to_string();
        if blocked_reason_for_app(clean, &target).is_some() {
            continue;
        }
        if seen.insert(lower) {
            out.push(InstalledApp {
                name: clean.to_string(),
                target,
                source: "start_menu".into(),
            });
        }
    }
}

/// Enumerates Windows Store / UWP / MSIX apps registered in `shell:AppsFolder` via Win32
/// `SHGetKnownFolderItem(FOLDERID_AppsFolder)` + `IEnumShellItems`.
#[cfg(windows)]
fn scan_apps_folder(seen: &mut HashSet<String>, out: &mut Vec<InstalledApp>) {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let com_inited = hr.is_ok();

        if let Ok(folder) = SHGetKnownFolderItem::<_, IShellItem>(
            &FOLDERID_AppsFolder,
            KF_FLAG_DEFAULT,
            ::windows::Win32::Foundation::HANDLE::default(),
        ) {
            if let Ok(enum_items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) {
                let mut batch: [Option<IShellItem>; 1] = [None];
                let mut fetched: u32 = 0;
                while enum_items.Next(&mut batch, Some(&mut fetched)).is_ok() && fetched > 0 {
                    let Some(item) = batch[0].take() else {
                        continue;
                    };
                    let display = match item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                        Ok(pw) => {
                            let s = pw.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
                            s
                        }
                        Err(_) => continue,
                    };
                    let aumid = match item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) {
                        Ok(pw) => {
                            let s = pw.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
                            s
                        }
                        Err(_) => continue,
                    };

                    let clean = display.trim();
                    let aumid_clean = aumid.trim();
                    if clean.is_empty() || aumid_clean.is_empty() {
                        continue;
                    }
                    let lower = clean.to_ascii_lowercase();
                    if SKIP_SHORTCUT_WORDS.iter().any(|w| lower.contains(w)) {
                        continue;
                    }
                    if blocked_reason_for_app(clean, aumid_clean).is_some() {
                        continue;
                    }
                    if seen.insert(lower) {
                        let source = if aumid_clean.contains('!') {
                            "uwp"
                        } else {
                            "apps_folder"
                        };
                        out.push(InstalledApp {
                            name: clean.to_string(),
                            target: aumid_clean.to_string(),
                            source: source.into(),
                        });
                    }
                }
            }
        }

        if com_inited {
            CoUninitialize();
        }
    }
}

#[cfg(not(windows))]
fn scan_apps_folder(_seen: &mut HashSet<String>, _out: &mut Vec<InstalledApp>) {}

fn build_app_index() -> Vec<InstalledApp> {
    let mut apps = builtin_apps();
    let mut seen: HashSet<String> = apps.iter().map(|a| a.name.to_ascii_lowercase()).collect();

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(pd) = std::env::var("ProgramData") {
        roots.push(PathBuf::from(pd).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(ad) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(ad).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        roots.push(PathBuf::from(profile).join("Desktop"));
    }
    for root in roots {
        if root.exists() {
            scan_lnk_dir(&root, 0, &mut seen, &mut apps);
        }
    }

    // Index Windows Store / UWP / MSIX apps from shell:AppsFolder
    scan_apps_folder(&mut seen, &mut apps);

    apps.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    apps
}

/// Rebuilds and caches the live Windows app index (Built-in + Settings + Start Menu + UWP/MSIX).
pub fn refresh_installed_apps() -> Vec<InstalledApp> {
    let fresh = build_app_index();
    let mut guard = APP_INDEX.write();
    *guard = Some(CachedAppIndex {
        apps: fresh.clone(),
        refreshed_at: Instant::now(),
    });
    fresh
}

/// Returns the cached app index, refreshing automatically if uninitialized or past TTL (60s).
pub fn list_installed_apps() -> Vec<InstalledApp> {
    list_installed_apps_with_refresh(false)
}

/// Returns the app index, forcing a fresh scan when `force_refresh` is `true`.
pub fn list_installed_apps_with_refresh(force_refresh: bool) -> Vec<InstalledApp> {
    if !force_refresh {
        let guard = APP_INDEX.read();
        if let Some(ref cached) = *guard {
            if cached.refreshed_at.elapsed() < APP_INDEX_TTL {
                return cached.apps.clone();
            }
        }
    }
    refresh_installed_apps()
}

fn score_match(query_lower: &str, app: &InstalledApp) -> Option<u32> {
    let name_lower = app.name.to_ascii_lowercase();
    let target_lower = app.target.to_ascii_lowercase();
    let target_stem = Path::new(&app.target)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Friendly alias normalization across desktop, UWP/MSIX, and Windows Settings pages
    let canonical = match query_lower {
        "calc" => "calculator",
        "chrome" => "google chrome",
        "edge" | "msedge" => "microsoft edge",
        "firefox" => "mozilla firefox",
        "vscode" | "vs code" | "code" => "visual studio code",
        "files" | "explorer" => "file explorer",
        "paint" | "mspaint" => "paint",
        "snip" => "snipping tool",
        "settings" | "windows settings" | "system settings" => "settings",
        "display" | "display settings" | "screen settings" | "resolution" => "display settings",
        "bluetooth" | "bluetooth settings" => "bluetooth settings",
        "sound" | "sound settings" | "audio" | "audio settings" | "volume settings" => "sound settings",
        "network" | "network settings" | "internet" | "internet settings" => "network settings",
        "wifi" | "wi-fi" | "wifi settings" | "wi-fi settings" => "wi-fi settings",
        "battery" | "power" | "power settings" | "battery settings" => "battery settings",
        "notifications" | "notification settings" => "notifications settings",
        "personalization" | "wallpaper" | "themes" => "personalization settings",
        "storage" | "storage settings" => "storage settings",
        "printers" | "printer settings" => "printers & scanners settings",
        "store" | "windows store" | "ms store" => "microsoft store",
        "alarms" | "timer" => "clock",
        other => other,
    };

    if name_lower == canonical
        || name_lower == query_lower
        || target_lower == query_lower
        || target_stem == query_lower
    {
        return Some(100);
    }
    if name_lower.starts_with(canonical) || name_lower.starts_with(query_lower) {
        return Some(85);
    }
    if name_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == canonical || w == query_lower)
    {
        return Some(75);
    }
    if canonical.len() >= 3 && name_lower.contains(canonical) {
        return Some(55);
    }
    if query_lower.len() >= 4
        && (app.source == "uwp" || app.source == "apps_folder")
        && target_lower.contains(query_lower)
    {
        return Some(50);
    }
    None
}

pub fn find_best_app_match_in(query: &str, index: &[InstalledApp]) -> Option<InstalledApp> {
    let q = query
        .trim()
        .trim_end_matches(".exe")
        .trim()
        .to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    index
        .iter()
        .filter_map(|app| score_match(&q, app).map(|s| (s, app)))
        .max_by(|(sa, a), (sb, b)| sa.cmp(sb).then_with(|| b.name.len().cmp(&a.name.len())))
        .map(|(_, app)| app.clone())
}

pub fn find_best_app_match(query: &str) -> Option<InstalledApp> {
    let apps = list_installed_apps();
    if let Some(found) = find_best_app_match_in(query, &apps) {
        return Some(found);
    }
    let should_retry_refresh = {
        let guard = APP_INDEX.read();
        guard
            .as_ref()
            .map(|c| c.refreshed_at.elapsed() >= APP_INDEX_RETRY_REFRESH_AGE)
            .unwrap_or(true)
    };
    if should_retry_refresh {
        let refreshed = refresh_installed_apps();
        return find_best_app_match_in(query, &refreshed);
    }
    None
}

#[cfg(windows)]
fn shell_open_path(path: &str) -> Result<(), OverflyError> {
    unsafe {
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let res = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            return Err(OverflyError::Win32(format!(
                "ShellExecuteW failed for '{path}' (code {})",
                res.0 as isize
            )));
        }
        Ok(())
    }
}

/// Smartly launches an allowed Windows app by friendly name, `ms-settings:` URI, Start Menu
/// `.lnk` shortcut, UWP/MSIX `shell:AppsFolder\<AUMID>`, or executable path.
pub fn launch_smart(query: &str) -> Result<String, OverflyError> {
    if query.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
        return Err(OverflyError::InvalidInput(
            "App name contains invalid control characters".into(),
        ));
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(OverflyError::InvalidInput("App name is empty".into()));
    }

    // 0) Always validate safety policy before touching OS state
    if let Some(reason) = blocked_reason_for_app(trimmed, trimmed) {
        return Err(OverflyError::HardDenied(reason));
    }

    SafetyController::global().assert_can_act()?;

    let lower_trimmed = trimmed.to_ascii_lowercase();

    // 1) Direct safe `ms-settings:` URI launch
    if lower_trimmed.starts_with("ms-settings:") {
        let uri = validate_settings_uri(trimmed)?;
        #[cfg(windows)]
        {
            shell_open_path(&uri)?;
            return Ok(format!("Opened Windows Settings ({uri})"));
        }
        #[cfg(not(windows))]
        {
            return Err(OverflyError::Win32(format!(
                "Cannot open '{uri}' on non-Windows host"
            )));
        }
    }

    // 2) Direct `shell:AppsFolder\<AUMID>` or raw UWP AUMID launch
    if lower_trimmed.starts_with("shell:appsfolder\\") || is_uwp_aumid(trimmed) {
        let shell_target = validate_aumid_shell_target(trimmed)?;
        #[cfg(windows)]
        {
            shell_open_path(&shell_target)?;
            return Ok(format!("Launched '{trimmed}' via shell:AppsFolder"));
        }
        #[cfg(not(windows))]
        {
            let _ = shell_target;
            return Err(OverflyError::Win32(
                "shell:AppsFolder launch is Windows-only".into(),
            ));
        }
    }

    // 3) Try indexed Built-in, Settings, Start Menu, and UWP/MSIX apps
    if let Some(matched) = find_best_app_match(trimmed) {
        if let Some(reason) = blocked_reason_for_app(&matched.name, &matched.target) {
            return Err(OverflyError::HardDenied(reason));
        }

        if matched.source == "settings"
            || matched.target.to_ascii_lowercase().starts_with("ms-settings:")
        {
            let uri = validate_settings_uri(&matched.target)?;
            #[cfg(windows)]
            {
                shell_open_path(&uri)?;
                return Ok(format!("Opened '{}' ({uri})", matched.name));
            }
        }

        if matched.source == "uwp"
            || matched
                .target
                .to_ascii_lowercase()
                .starts_with("shell:appsfolder\\")
            || is_uwp_aumid(&matched.target)
        {
            let shell_target = validate_aumid_shell_target(&matched.target)?;
            #[cfg(windows)]
            {
                shell_open_path(&shell_target)?;
                return Ok(format!("Launched '{}' via shell:AppsFolder", matched.name));
            }
        }

        if matched.source == "apps_folder" {
            if matched.target.contains("..")
                || matched.target.contains('"')
                || matched.target.contains('\'')
                || matched
                    .target
                    .chars()
                    .any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f)
            {
                return Err(OverflyError::InvalidInput(format!(
                    "Malformed AppsFolder target for '{}'",
                    matched.name
                )));
            }
            let shell_target = format_aumid_shell_target(&matched.target);
            #[cfg(windows)]
            {
                shell_open_path(&shell_target)?;
                return Ok(format!("Launched '{}' via shell:AppsFolder", matched.name));
            }
        }

        if matched.target.to_ascii_lowercase().ends_with(".lnk") {
            #[cfg(windows)]
            {
                shell_open_path(&matched.target)?;
                return Ok(format!("Launched '{}' via Start Menu", matched.name));
            }
        }

        let child = Command::new(&matched.target).spawn().map_err(|e| {
            OverflyError::Win32(format!("Failed to launch '{}': {e}", matched.name))
        })?;
        return Ok(format!("Launched '{}' (pid {})", matched.name, child.id()));
    }

    // 4) Fallback: direct executable / PATH command (re-enforce LOLBin/script policy explicitly)
    if let Some(reason) = blocked_reason_for_app(trimmed, trimmed) {
        return Err(OverflyError::HardDenied(reason));
    }
    let child = Command::new(trimmed)
        .spawn()
        .map_err(|e| OverflyError::Win32(format!("Failed to launch '{trimmed}': {e}")))?;
    Ok(format!("Launched '{trimmed}' (pid {})", child.id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_friendly_names_and_start_menu_shortcuts() {
        let sample = vec![
            InstalledApp {
                name: "Google Chrome".into(),
                target: r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(),
                source: "builtin".into(),
            },
            InstalledApp {
                name: "Spotify".into(),
                target: r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Spotify.lnk".into(),
                source: "start_menu".into(),
            },
            InstalledApp {
                name: "Visual Studio Code".into(),
                target: r"C:\Users\me\AppData\Local\Programs\Microsoft VS Code\Code.exe".into(),
                source: "builtin".into(),
            },
        ];

        assert_eq!(find_best_app_match_in("chrome", &sample).unwrap().name, "Google Chrome");
        assert_eq!(find_best_app_match_in("vs code", &sample).unwrap().name, "Visual Studio Code");
        assert_eq!(find_best_app_match_in("spotify", &sample).unwrap().name, "Spotify");
        assert!(find_best_app_match_in("nonexistent_app_xyz", &sample).is_none());
    }

    #[test]
    fn matches_uwp_msix_and_settings_apps_and_formats_shell_target() {
        let mut sample = builtin_apps();
        sample.push(InstalledApp {
            name: "WhatsApp".into(),
            target: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into(),
            source: "uwp".into(),
        });
        sample.push(InstalledApp {
            name: "Microsoft Store".into(),
            target: "Microsoft.WindowsStore_8wekyb3d8bbwe!App".into(),
            source: "uwp".into(),
        });
        sample.push(InstalledApp {
            name: "Photos".into(),
            target: "Microsoft.Windows.Photos_8wekyb3d8bbwe!App".into(),
            source: "uwp".into(),
        });

        let wa = find_best_app_match_in("whatsapp", &sample).expect("should match WhatsApp UWP");
        assert_eq!(wa.source, "uwp");
        assert_eq!(
            format_aumid_shell_target(&wa.target),
            r"shell:AppsFolder\5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"
        );
        assert!(is_uwp_aumid(&wa.target));
        assert!(!is_uwp_aumid(r"C:\Windows\notepad.exe"));

        let store = find_best_app_match_in("windows store", &sample).expect("should match Store alias");
        assert_eq!(store.name, "Microsoft Store");

        let settings = find_best_app_match_in("settings", &sample).expect("should match Settings");
        assert_eq!(settings.target, "ms-settings:");

        let display = find_best_app_match_in("display", &sample).expect("should match Display Settings");
        assert_eq!(display.target, "ms-settings:display");

        let bt = find_best_app_match_in("bluetooth", &sample).expect("should match Bluetooth Settings");
        assert_eq!(bt.target, "ms-settings:bluetooth");

        let sound = find_best_app_match_in("audio settings", &sample).expect("should match Sound Settings");
        assert_eq!(sound.target, "ms-settings:sound");

        let net = find_best_app_match_in("network", &sample).expect("should match Network Settings");
        assert_eq!(net.target, "ms-settings:network");

        let wifi = find_best_app_match_in("wifi", &sample).expect("should match Wi-Fi Settings");
        assert_eq!(wifi.target, "ms-settings:network-wifi");
    }

    #[test]
    fn validates_safe_settings_uris_and_blocks_security_and_system_tools() {
        assert_eq!(validate_settings_uri("ms-settings:").unwrap(), "ms-settings:");
        assert_eq!(
            validate_settings_uri("ms-settings:display").unwrap(),
            "ms-settings:display"
        );
        assert_eq!(
            validate_settings_uri("ms-settings:bluetooth").unwrap(),
            "ms-settings:bluetooth"
        );
        assert_eq!(
            validate_settings_uri("ms-settings:sound").unwrap(),
            "ms-settings:sound"
        );
        assert_eq!(
            validate_settings_uri("ms-settings:network").unwrap(),
            "ms-settings:network"
        );

        // Dangerous / security Settings pages must be hard-denied
        assert!(validate_settings_uri("ms-settings:windowsdefender").is_err());
        assert!(validate_settings_uri("ms-settings:recovery").is_err());
        assert!(validate_settings_uri("ms-settings:signinoptions").is_err());
        assert!(validate_settings_uri("ms-settings:developers").is_err());
        assert!(validate_settings_uri("ms-settings:remotedesktop").is_err());

        // Hard-denied UWP/Win32 security tools must be rejected
        assert!(blocked_reason_for_app("Windows Security", "Microsoft.SecHealthUI_8wekyb3d8bbwe!SecHealthUI").is_some());
        assert!(blocked_reason_for_app("Registry Editor", "regedit.exe").is_some());
        assert!(blocked_reason_for_app("Task Manager", "taskmgr.exe").is_some());
        assert!(blocked_reason_for_app("1Password", "1Password.exe").is_some());
        assert!(blocked_reason_for_app("WhatsApp", "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App").is_none());
    }

    #[test]
    fn blocks_terminals_and_security_uris_even_via_smart_launcher() {
        assert!(launch_smart("powershell").is_err());
        assert!(launch_smart("cmd.exe").is_err());
        assert!(launch_smart("ms-settings:windowsdefender").is_err());
        assert!(launch_smart("Microsoft.SecHealthUI_8wekyb3d8bbwe!SecHealthUI").is_err());
    }

    #[test]
    fn refreshes_app_index_and_includes_settings() {
        let first = refresh_installed_apps();
        assert!(first.iter().any(|a| a.source == "settings" && a.target == "ms-settings:display"));
        let second = list_installed_apps();
        assert!(!second.is_empty());
    }

    #[test]
    fn blocks_lolbins_scripts_and_malformed_aumid_targets() {
        // LOLBins (bare name, .exe, and full system paths)
        for lolbin in [
            "mshta",
            "MSHTA.EXE",
            "wscript",
            "cscript.exe",
            "rundll32.exe",
            "regsvr32",
            "msiexec.exe",
            r"C:\Windows\System32\certutil.exe",
            "bitsadmin",
            "schtasks.exe",
            "wmic",
            "bcdedit",
            "diskpart",
            "vssadmin",
            "shutdown.exe",
            "format",
            "net",
            "net1.exe",
            "sc",
            "control.exe",
            "reg",
            "regedit.exe",
            "taskkill",
            "runas",
        ] {
            assert!(
                blocked_reason_for_app(lolbin, lolbin).is_some(),
                "expected LOLBin to be blocked: {lolbin}"
            );
            assert!(
                launch_smart(lolbin).is_err(),
                "expected launch_smart to reject LOLBin: {lolbin}"
            );
        }

        // Script, installer, and registry file extensions
        for script in [
            "script.ps1",
            r"C:\Users\demo\installer.msi",
            "bad.bat",
            "dropper.cmd",
            "helper.vbs",
            "evil.js",
            "runner.hta",
            "keys.reg",
            "driver.inf",
            "applet.cpl",
            "legacy.com",
            "screensaver.scr",
        ] {
            assert!(
                blocked_reason_for_app(script, script).is_some(),
                "expected script/installer to be blocked: {script}"
            );
            assert!(
                launch_smart(script).is_err(),
                "expected launch_smart to reject script/installer: {script}"
            );
        }

        // Benign apps must NOT be falsely blocked by short LOLBin names like "sc" or "net"
        assert!(blocked_reason_for_app("Visual Studio Code", r"C:\Programs\Code.exe").is_none());
        assert!(blocked_reason_for_app("Discord", r"C:\Users\demo\Discord.lnk").is_none());
        assert!(blocked_reason_for_app("Notepad", "notepad.exe").is_none());

        // Strict AUMID validation
        assert_eq!(
            validate_aumid_shell_target("Microsoft.WindowsStore_8wekyb3d8bbwe!App").unwrap(),
            r"shell:AppsFolder\Microsoft.WindowsStore_8wekyb3d8bbwe!App"
        );
        assert_eq!(
            validate_aumid_shell_target(r"shell:AppsFolder\5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App")
                .unwrap(),
            r"shell:AppsFolder\5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"
        );

        for bad_aumid in [
            "",
            "shell:AppsFolder\\",
            r"shell:AppsFolder\..\Windows\System32\cmd.exe",
            "shell:AppsFolder\\App With Spaces!App",
            "shell:AppsFolder\\Quoted\"App!App",
            "shell:AppsFolder\\CtrlChar!App\n",
            "shell:AppsFolder\\Slash/App!App",
            r"shell:AppsFolder\Extra\Slash!App",
            "Microsoft.SecHealthUI_8wekyb3d8bbwe!SecHealthUI",
        ] {
            assert!(
                validate_aumid_shell_target(bad_aumid).is_err(),
                "expected malformed/blocked AUMID to be rejected: {bad_aumid:?}"
            );
        }
    }
}
