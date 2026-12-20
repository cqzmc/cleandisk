//! In-app Windows Win32 application uninstaller and post-uninstall leftover cleaner.
//!
//! Safety principles:
//! 1. Never trust client-supplied shell commands: `launch_app_uninstaller` re-reads
//!    `UninstallString` directly from the Windows Registry under the 3 standard Uninstall hives.
//! 2. Never delete files outside CleanDisk's protection gates (`AppProtector`, `RetainedPaths`,
//!    `ReparseGraph`, `has_plain_cleanup_ancestry`).
//! 3. Registry cleanup is strictly scoped to high-certainty locations bound to the uninstalled app
//!    (its own Uninstall key, exact `Software\[Publisher\]<App>` keys, and broken `Run`/`App Paths`
//!    entries pointing into its deleted install directory), and ALWAYS exports a standard `.reg`
//!    backup before removing a single key or value.

use chrono::{DateTime, Datelike, Utc};
use cleandisk_core::reparse::{has_plain_cleanup_ancestry, is_cleanup_reparse};
use cleandisk_core::{default_db_path, is_network_path, is_system_protected_path, ReparseGraph};
use cleandisk_rules::{load_all_packs, measure_plain_subtree};
use cleandisk_safety::app_protector::{
    parse_path_from_display_icon, resolve_install_root_candidates,
};
use cleandisk_safety::{AppProtector, MutationLockGuard, ProtectionVerdict};
use cleandisk_vault::{
    permanent_delete_tree_cancelable, quarantine_paths_with_mode, send_to_recycle_bin_checked,
    RecycleOutcome, VaultMode, VaultStore,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

pub const REGISTRY_BACKUP_RETENTION_DAYS: u64 = 30;
pub const REGISTRY_BACKUP_MAX_FILES: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledAppEntry {
    pub id: String,
    pub name: String,
    pub publisher: Option<String>,
    pub version: Option<String>,
    pub install_date: Option<String>,
    pub install_path: Option<String>,
    pub reported_bytes: Option<u64>,
    pub registry_hive: String,
    pub registry_key: String,
    pub is_windows_installer: bool,
    pub can_uninstall: bool,
    pub is_stale_entry: bool,
    #[serde(default)]
    pub is_browser_app: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UninstallLaunchResult {
    pub app_id: String,
    pub app_name: String,
    pub launched: bool,
    pub exit_code: Option<u32>,
    pub still_registered: bool,
    pub leftovers: AppLeftoverReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeftoverFileItem {
    pub path: String,
    pub kind: String, // "install_dir" | "appdata" | "programdata" | "shortcut"
    pub size_bytes: u64,
    pub file_count: u64,
    pub confidence: String, // "high" | "review"
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeftoverRegistryItem {
    pub hive: String, // "HKCU" | "HKLM"
    pub key_path: String,
    pub value_name: Option<String>,
    pub kind: String, // "uninstall_key" | "software_key" | "startup_value" | "app_path"
    pub confidence: String, // "high" | "review"
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppLeftoverReport {
    pub app_id: String,
    pub app_name: String,
    pub still_registered: bool,
    pub files: Vec<LeftoverFileItem>,
    pub registry_items: Vec<LeftoverRegistryItem>,
    pub total_file_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanAppLeftoversRequest {
    pub app_name: String,
    pub file_paths: Vec<String>,
    pub registry_items: Vec<LeftoverRegistryItem>,
    pub track_mode: VaultMode,
    pub cross_vault_drive: Option<String>,
    pub cooling_hours: Option<i64>,
    pub dry_run: bool,
    pub expected_preflight: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppLeftoverCleanResult {
    pub preflight_token: Option<String>,
    pub eligible_files: usize,
    pub files_cleaned: usize,
    pub files_skipped: usize,
    pub bytes_freed: u64,
    #[serde(default)]
    pub actual_freed_bytes: Option<i64>,
    #[serde(default)]
    pub track_mode: Option<VaultMode>,
    pub vault_session_id: Option<String>,
    pub registry_cleaned: usize,
    pub registry_failed: usize,
    pub registry_backup_path: Option<String>,
    pub needs_admin_count: usize,
    pub errors: Vec<String>,
}

/// Multi-product vendor or system names that must NEVER be matched as standalone top-level folders
/// or top-level `Software\<name>` registry keys.
const PROTECTED_BROAD_NAMES: &[&str] = &[
    "microsoft",
    "windows",
    "windows nt",
    "microsoft corporation",
    "google",
    "google llc",
    "apple",
    "apple inc",
    "adobe",
    "adobe inc",
    "adobe systems",
    "mozilla",
    "tencent",
    "tencent technology",
    "alibaba",
    "bytedance",
    "kingsoft",
    "jetbrains",
    "oracle",
    "intel",
    "intel corporation",
    "nvidia",
    "nvidia corporation",
    "amd",
    "advanced micro devices",
    "realtek",
    "lenovo",
    "dell",
    "hp",
    "asus",
    "logitech",
    "valve",
    "steam",
    "epic games",
    "meta",
    "cleandisk",
    "programs",
    "common files",
    "program files",
    "program files (x86)",
    "programdata",
    "appdata",
    "local",
    "roaming",
    "temp",
    "tmp",
    "cache",
    "logs",
    "log",
    "packages",
    "classes",
    "policies",
    "clients",
    "registeredapplications",
    "odbc",
    "wow6432node",
    "installed components",
    "dotnet",
    "python",
    "nodejs",
    "node",
    "java",
    "git",
    "docker",
    "wsl",
    "system",
    "system32",
    "syswow64",
    "users",
    "public",
    "default",
    "desktop",
    "documents",
    "downloads",
];

const UNINSTALL_ROOTS: &[(&str, &str)] = &[
    (
        "HKLM",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        "HKLM",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        "HKCU",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
];

const RUN_ROOTS: &[(&str, &str)] = &[
    ("HKCU", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
    ("HKCU", r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnce"),
    ("HKLM", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
    ("HKLM", r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnce"),
    (
        "HKLM",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
    ),
];

const APP_PATHS_ROOTS: &[(&str, &str)] = &[
    (
        "HKCU",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
    ),
    (
        "HKLM",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
    ),
];

/// Parses a Windows `UninstallString` into `(executable, arguments)`.
/// Handles quoted paths, `msiexec /I{GUID}` -> `/X{GUID}` normalization, and unquoted paths with spaces.
pub fn parse_uninstall_command(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (exe_raw, rest_raw) = if let Some(after_quote) = trimmed.strip_prefix('"') {
        let end = after_quote.find('"')?;
        let exe = after_quote[..end].trim();
        let args = after_quote[end + 1..].trim();
        (exe.to_string(), args.to_string())
    } else {
        // Unquoted path: try splitting at `.exe` boundary (handles paths containing spaces).
        let lower = trimmed.to_ascii_lowercase();
        if let Some(pos) = lower.find(".exe") {
            let exe_end = pos + 4;
            let next_ok = trimmed
                .as_bytes()
                .get(exe_end)
                .is_none_or(|b| b.is_ascii_whitespace());
            if next_ok {
                let exe = trimmed[..exe_end].trim();
                let args = trimmed[exe_end..].trim();
                (exe.to_string(), args.to_string())
            } else {
                let mut parts = trimmed.splitn(2, char::is_whitespace);
                (
                    parts.next()?.trim().to_string(),
                    parts.next().unwrap_or("").trim().to_string(),
                )
            }
        } else {
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            (
                parts.next()?.trim().to_string(),
                parts.next().unwrap_or("").trim().to_string(),
            )
        }
    };

    let exe = expand_env_vars(&exe_raw);
    if exe.is_empty() || is_network_path(&exe) {
        return None;
    }

    // Normalize MSI `MsiExec.exe /I{GUID}` to `/X{GUID}` so clicking Uninstall runs removal, not repair.
    let exe_name = Path::new(&exe)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let args = if exe_name == "msiexec.exe" || exe_name == "msiexec" {
        normalize_msiexec_uninstall_args(&rest_raw)
    } else {
        rest_raw
    };

    Some((exe, args))
}

fn normalize_msiexec_uninstall_args(args: &str) -> String {
    let mut out = String::with_capacity(args.len());
    let chars: Vec<char> = args.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if (chars[i] == '/' || chars[i] == '-')
            && i + 1 < chars.len()
            && (chars[i + 1] == 'I' || chars[i + 1] == 'i')
            && (i == 0 || chars[i - 1].is_whitespace())
            && chars
                .get(i + 2)
                .is_none_or(|c| c.is_whitespace() || *c == '{' || *c == '"')
        {
            out.push(chars[i]);
            out.push('X');
            i += 2;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn expand_env_vars(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    cleandisk_rules::expand_windows_env(raw).unwrap_or_else(|| raw.to_string())
}

pub fn format_install_date(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()) {
        let y: u32 = s[0..4].parse().ok()?;
        let m: u32 = s[4..6].parse().ok()?;
        let d: u32 = s[6..8].parse().ok()?;
        if (1995..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(format!("{y:04}-{m:02}-{d:02}"));
        }
    }
    // Support YYYY-MM-DD, YYYY/MM/DD, YYYY.MM.DD, and MM/DD/YYYY.
    let parts: Vec<&str> = s.split(['-', '/', '.']).filter(|p| !p.is_empty()).collect();
    if parts.len() == 3 && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        let (a, b, c): (u32, u32, u32) = (
            parts[0].parse().ok()?,
            parts[1].parse().ok()?,
            parts[2].parse().ok()?,
        );
        if parts[0].len() == 4
            && (1995..=2100).contains(&a)
            && (1..=12).contains(&b)
            && (1..=31).contains(&c)
        {
            return Some(format!("{a:04}-{b:02}-{c:02}"));
        }
        if parts[2].len() == 4
            && (1995..=2100).contains(&c)
            && (1..=12).contains(&a)
            && (1..=31).contains(&b)
        {
            return Some(format!("{c:04}-{a:02}-{b:02}"));
        }
    }
    None
}

/// Converts a Windows `FILETIME` (100-ns intervals since 1601-01-01 UTC) into `YYYY-MM-DD`.
pub fn format_windows_filetime(low: u32, high: u32) -> Option<String> {
    const EPOCH_DIFF_TICKS: u64 = 116_444_736_000_000_000;
    let ticks = (u64::from(high) << 32) | u64::from(low);
    if ticks <= EPOCH_DIFF_TICKS {
        return None;
    }
    let unix_secs = i64::try_from((ticks - EPOCH_DIFF_TICKS) / 10_000_000).ok()?;
    let dt = DateTime::<Utc>::from_timestamp(unix_secs, 0)?;
    if (1995..=2100).contains(&dt.year()) {
        Some(dt.format("%Y-%m-%d").to_string())
    } else {
        None
    }
}

fn dir_install_date(path: &str) -> Option<String> {
    let md = std::fs::metadata(path).ok()?;
    let ts = md.created().or_else(|_| md.modified()).ok()?;
    let dt: DateTime<Utc> = ts.into();
    if (1995..=2100).contains(&dt.year()) {
        Some(dt.format("%Y-%m-%d").to_string())
    } else {
        None
    }
}

/// Detects Chromium-based browser web apps (Chrome / Edge / Brave PWAs) registered under Uninstall.
pub fn is_chromium_pwa(
    publisher: Option<&str>,
    display_icon: Option<&str>,
    uninstall_string: Option<&str>,
) -> bool {
    if uninstall_string.is_some_and(|u| u.to_ascii_lowercase().contains("--uninstall-app-id=")) {
        return true;
    }
    if display_icon.is_some_and(|i| i.to_ascii_lowercase().contains(r"\web applications\_crx_")) {
        return true;
    }
    publisher.is_some_and(|p| {
        matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "google\\chrome" | "microsoft\\edge" | "bravesoftware\\brave-browser"
        )
    })
}

/// Extracts the dedicated `_crx_<id>` folder for a Chromium PWA from `DisplayIcon`.
/// Never returns the browser binary dir (`Chrome\Application`) or profile root (`User Data\Profile 1`).
pub fn extract_pwa_crx_dir(display_icon: Option<&str>) -> Option<PathBuf> {
    let icon_path = display_icon.and_then(parse_path_from_display_icon)?;
    if !icon_path
        .to_ascii_lowercase()
        .contains(r"\web applications\_crx_")
    {
        return None;
    }
    let parent = Path::new(&icon_path).parent()?;
    if is_safe_pwa_crx_dir(parent) {
        Some(parent.to_path_buf())
    } else {
        None
    }
}

pub fn is_safe_pwa_crx_dir(dir: &Path) -> bool {
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    let Some(leaf) = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    lower.contains(r"\web applications\_crx_") && leaf.starts_with("_crx_") && leaf.len() > 10
}

fn extract_pwa_app_id(path_or_cmd: Option<&str>) -> Option<String> {
    let raw = path_or_cmd?;
    let lower = raw.to_ascii_lowercase();
    if let Some(pos) = lower.find("_crx_") {
        let rest = &raw[pos + 5..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if id.len() >= 12 {
            return Some(id.to_ascii_lowercase());
        }
    }
    if let Some(pos) = lower.find("--uninstall-app-id=") {
        let rest = &raw[pos + "--uninstall-app-id=".len()..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if id.len() >= 12 {
            return Some(id.to_ascii_lowercase());
        }
    }
    None
}

pub fn registry_backups_dir() -> PathBuf {
    default_db_path()
        .parent()
        .map(|p| p.join("registry-backups"))
        .unwrap_or_else(|| std::env::temp_dir().join("cleandisk-reg-backups"))
}

/// Removes expired (older than `max_age_days`) or excess (beyond `max_files`, oldest first)
/// CleanDisk uninstall `.reg` backup files inside `dir`. Never touches unrelated files.
pub fn prune_registry_backups_in(dir: &Path, max_age_days: u64, max_files: usize) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let max_age = Duration::from_secs(max_age_days.saturating_mul(86_400));
    let mut kept: Vec<(PathBuf, SystemTime)> = Vec::new();
    let mut removed = 0usize;

    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(md) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !md.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let mtime = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let age = now.duration_since(mtime).unwrap_or_default();

        // Clean abandoned temp export files older than 1 hour.
        if name.starts_with(".tmp-") && name.ends_with(".reg") && age > Duration::from_secs(3600) {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
            continue;
        }
        if !name.starts_with("uninstall-") || !name.ends_with(".reg") {
            continue;
        }
        if age > max_age {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else {
            kept.push((path, mtime));
        }
    }

    if kept.len() > max_files {
        kept.sort_by_key(|b| std::cmp::Reverse(b.1));
        for (stale_path, _) in kept.into_iter().skip(max_files) {
            if std::fs::remove_file(&stale_path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

pub fn prune_registry_backups() -> usize {
    prune_registry_backups_in(
        &registry_backups_dir(),
        REGISTRY_BACKUP_RETENTION_DAYS,
        REGISTRY_BACKUP_MAX_FILES,
    )
}

/// Cleans an app display name for precise folder/registry matching:
/// strips trailing version numbers, architecture suffixes `(x64)`, `(64-bit)`, etc.
pub fn clean_app_match_name(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for suffix in [
        "(x64)",
        "(x86)",
        "(64-bit)",
        "(32-bit)",
        "(arm64)",
        "x64",
        "x86",
        "64-bit",
        "32-bit",
        "(user)",
        "(machine)",
    ] {
        let lower = s.to_ascii_lowercase();
        if lower.ends_with(suffix) {
            let cut = s.len().saturating_sub(suffix.len());
            s.truncate(cut);
            s = s.trim_end_matches([' ', '-', '_']).to_string();
        }
    }
    // Strip trailing version segments like " 2.14.3" or " v1.2"
    loop {
        let trimmed = s.trim_end();
        let Some((head, tail)) = trimmed.rsplit_once(' ') else {
            break;
        };
        let tail_clean = tail.trim_start_matches(['v', 'V']);
        let looks_version = !tail_clean.is_empty()
            && tail_clean
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_digit())
            && tail_clean
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-' || b == b'_');
        if looks_version && head.trim().len() >= 3 {
            s = head.trim().to_string();
        } else {
            break;
        }
    }
    s.trim().to_string()
}

fn is_broad_or_unsafe_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.len() < 3 || PROTECTED_BROAD_NAMES.contains(&lower.as_str())
}

fn normalize_match_key(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

fn is_valid_install_dir_for_cleanup(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    if raw.len() <= 3 || is_network_path(&raw) || !has_plain_cleanup_ancestry(path) {
        return false;
    }
    let norm = crate::retained::path_key(&raw);
    let parts: Vec<&str> = norm.split('\\').collect();
    // Never allow drive root (`c:`), top-level (`c:\program files`), or `c:\users\<user>`
    if parts.len() < 3 {
        return false;
    }
    if parts.len() == 3
        && matches!(
            parts[1],
            "users" | "windows" | "program files" | "program files (x86)" | "programdata"
        )
    {
        return matches!(parts[1], "program files" | "program files (x86)")
            && !is_broad_or_unsafe_name(parts[2]);
    }
    !is_system_protected_path(&raw)
}

/// Strict allowlist verifying that a registry target is within one of the narrow scopes
/// CleanDisk is permitted to remove during app uninstall cleanup.
pub fn is_allowed_registry_target(hive: &str, key_path: &str, value_name: Option<&str>) -> bool {
    if !matches!(hive, "HKCU" | "HKLM") {
        return false;
    }
    let clean = key_path.trim().trim_matches('\\');
    if clean.is_empty() || clean.contains("..") {
        return false;
    }
    let lower = clean.to_ascii_lowercase();

    // 1. Uninstall subkey (must be a direct child of an Uninstall root, never the root itself)
    if value_name.is_none() {
        for &(root_hive, root_path) in UNINSTALL_ROOTS {
            if root_hive == hive {
                let prefix = format!("{}\\", root_path.to_ascii_lowercase());
                if let Some(leaf) = lower.strip_prefix(&prefix) {
                    if !leaf.is_empty() && !leaf.contains('\\') {
                        return true;
                    }
                }
            }
        }
    }

    // 2. Startup Run/RunOnce VALUE only (never delete the Run key itself!)
    if let Some(val) = value_name {
        if !val.trim().is_empty() {
            for &(root_hive, root_path) in RUN_ROOTS {
                if root_hive == hive && lower == root_path.to_ascii_lowercase() {
                    return true;
                }
            }
        }
        return false;
    }

    // 3. App Paths direct subkey (must end with .exe)
    for &(root_hive, root_path) in APP_PATHS_ROOTS {
        if root_hive == hive {
            let prefix = format!("{}\\", root_path.to_ascii_lowercase());
            if let Some(leaf) = lower.strip_prefix(&prefix) {
                if !leaf.is_empty() && !leaf.contains('\\') && leaf.ends_with(".exe") {
                    return true;
                }
            }
        }
    }

    // 4. Software\<App> or Software\<Vendor>\<App> (and WOW6432Node variant), strictly depth 1-2
    for software_prefix in ["software\\", "software\\wow6432node\\"] {
        if let Some(rest) = lower.strip_prefix(software_prefix) {
            let segs: Vec<&str> = rest.split('\\').collect();
            if segs.len() == 1 && !is_broad_or_unsafe_name(segs[0]) {
                return true;
            }
            if segs.len() == 2
                && !segs[0].is_empty()
                && !matches!(segs[0], "microsoft" | "windows" | "classes" | "policies")
                && !is_broad_or_unsafe_name(segs[1])
            {
                return true;
            }
            // Allow Microsoft\<SpecificNonSystemApp> only if leaf is clearly not Windows/Office core
            if segs.len() == 2
                && segs[0] == "microsoft"
                && !is_broad_or_unsafe_name(segs[1])
                && !matches!(
                    segs[1],
                    "windows"
                        | "windows nt"
                        | "office"
                        | "edge"
                        | "onedrive"
                        | "internet explorer"
                        | "cryptography"
                        | "systemcertificates"
                        | "directx"
                        | "net framework setup"
                        | "visual studio"
                )
            {
                return true;
            }
        }
    }

    false
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_ELEVATION_REQUIRED,
        ERROR_FILE_NOT_FOUND, FILETIME,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegGetValueW,
        RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_EXPAND_SZ, REG_SZ,
        REG_VALUE_TYPE, RRF_RT_REG_DWORD,
    };
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hive_from_str(hive: &str) -> Option<HKEY> {
        match hive {
            "HKCU" => Some(HKEY_CURRENT_USER),
            "HKLM" => Some(HKEY_LOCAL_MACHINE),
            _ => None,
        }
    }

    fn query_reg_sz(hkey: HKEY, name: &str) -> Option<String> {
        let wide = to_wide(name);
        let mut val_type = REG_VALUE_TYPE::default();
        let mut buf = [0u8; 4096];
        let mut len = buf.len() as u32;
        let st = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide.as_ptr()),
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        if st.is_err() || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) || len < 2 {
            return None;
        }
        let u16s: Vec<u16> = buf[..len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        let val = String::from_utf16_lossy(&u16s[..end]).trim().to_string();
        (!val.is_empty()).then_some(val)
    }

    fn query_reg_dword(hkey: HKEY, name: &str) -> Option<u32> {
        let wide = to_wide(name);
        let mut value = 0u32;
        let mut len = 4u32;
        unsafe {
            RegGetValueW(
                hkey,
                None,
                PCWSTR(wide.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut len),
            )
        }
        .ok()
        .ok()?;
        Some(value)
    }

    fn query_reg_last_write_date(hkey: HKEY) -> Option<String> {
        let mut ft = FILETIME::default();
        let st = unsafe {
            RegQueryInfoKeyW(
                hkey,
                PWSTR::null(),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&mut ft),
            )
        };
        if st.is_err() {
            return None;
        }
        format_windows_filetime(ft.dwLowDateTime, ft.dwHighDateTime)
    }

    fn reg_key_exists(hive: &str, key_path: &str) -> bool {
        let Some(root) = hive_from_str(hive) else {
            return false;
        };
        let wide = to_wide(key_path);
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(root, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_ok() {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            true
        } else {
            false
        }
    }

    fn enum_subkeys(hive: HKEY, subkey: &str) -> Vec<String> {
        let wide = to_wide(subkey);
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut index = 0u32;
        let mut buf = [0u16; 260];
        loop {
            let mut len = buf.len() as u32;
            let st = unsafe {
                RegEnumKeyExW(
                    hkey,
                    index,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if st.is_err() {
                break;
            }
            index += 1;
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        out
    }

    fn enum_sz_values(hive: HKEY, subkey: &str) -> Vec<(String, String)> {
        let wide = to_wide(subkey);
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut index = 0u32;
        let mut name_buf = [0u16; 260];
        let mut data_buf = [0u8; 4096];
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut val_type = 0u32;
            let st = unsafe {
                RegEnumValueW(
                    hkey,
                    index,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    Some(&mut val_type),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if st.is_err() {
                break;
            }
            index += 1;
            if (val_type == REG_SZ.0 || val_type == REG_EXPAND_SZ.0) && data_len >= 2 {
                let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let u16s: Vec<u16> = data_buf[..data_len as usize]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .collect();
                let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
                let val = String::from_utf16_lossy(&u16s[..end]).trim().to_string();
                if !val.is_empty() {
                    out.push((name, val));
                }
            }
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        out
    }

    struct RawAppRecord {
        entry: InstalledAppEntry,
        uninstall_string: Option<String>,
        quiet_uninstall_string: Option<String>,
    }

    fn enumerate_raw_apps() -> Vec<RawAppRecord> {
        let mut seen_ids = HashSet::new();
        let mut records = Vec::new();
        let self_dir = std::env::current_exe().ok().and_then(|p| {
            p.parent()
                .map(|d| crate::retained::path_key(&d.to_string_lossy()))
        });

        for &(hive_name, root_subkey) in UNINSTALL_ROOTS {
            let Some(hive) = hive_from_str(hive_name) else {
                continue;
            };
            for leaf in enum_subkeys(hive, root_subkey) {
                let full_key = format!(r"{root_subkey}\{leaf}");
                let id = format!(r"{hive_name}\{full_key}");
                if !seen_ids.insert(id.to_ascii_lowercase()) {
                    continue;
                }
                let wide = to_wide(&full_key);
                let mut hkey = HKEY::default();
                if unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }
                    .is_err()
                {
                    continue;
                }
                let record =
                    read_single_uninstall_key(hive_name, &full_key, hkey, self_dir.as_deref());
                unsafe {
                    let _ = RegCloseKey(hkey);
                }
                if let Some(rec) = record {
                    records.push(rec);
                }
            }
        }

        records.sort_by(|a, b| {
            b.entry
                .reported_bytes
                .cmp(&a.entry.reported_bytes)
                .then_with(|| {
                    a.entry
                        .name
                        .to_lowercase()
                        .cmp(&b.entry.name.to_lowercase())
                })
        });
        records
    }

    fn read_single_uninstall_key(
        hive_name: &str,
        full_key: &str,
        hkey: HKEY,
        self_dir_key: Option<&str>,
    ) -> Option<RawAppRecord> {
        let name = query_reg_sz(hkey, "DisplayName")?;
        if query_reg_dword(hkey, "SystemComponent") == Some(1)
            || query_reg_sz(hkey, "ParentKeyName").is_some()
        {
            return None;
        }
        if let Some(rel) = query_reg_sz(hkey, "ReleaseType") {
            let r = rel.to_ascii_lowercase();
            if r.contains("update") || r.contains("hotfix") {
                return None;
            }
        }
        let publisher = query_reg_sz(hkey, "Publisher");
        let version = query_reg_sz(hkey, "DisplayVersion");
        let install_location = query_reg_sz(hkey, "InstallLocation");
        let display_icon = query_reg_sz(hkey, "DisplayIcon");
        let uninstall_string = query_reg_sz(hkey, "UninstallString");
        let quiet_uninstall_string = query_reg_sz(hkey, "QuietUninstallString");
        let is_windows_installer = query_reg_dword(hkey, "WindowsInstaller") == Some(1)
            || uninstall_string
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains("msiexec"));
        let is_browser_app = is_chromium_pwa(
            publisher.as_deref(),
            display_icon.as_deref(),
            uninstall_string.as_deref(),
        );

        let (existing_install_path, recorded_install_path) = if is_browser_app {
            let crx_dir = extract_pwa_crx_dir(display_icon.as_deref());
            let existing = crx_dir
                .as_ref()
                .filter(|p| {
                    !is_network_path(&p.to_string_lossy())
                        && has_plain_cleanup_ancestry(p)
                        && p.is_dir()
                })
                .map(|p| p.to_string_lossy().into_owned());
            let recorded = existing
                .clone()
                .or_else(|| crx_dir.map(|p| p.to_string_lossy().into_owned()));
            (existing, recorded)
        } else {
            let candidates = resolve_install_root_candidates(
                install_location.as_deref(),
                display_icon.as_deref(),
                uninstall_string.as_deref(),
            );
            let existing = candidates
                .iter()
                .find(|p| {
                    !is_network_path(&p.to_string_lossy())
                        && has_plain_cleanup_ancestry(p)
                        && p.is_dir()
                })
                .map(|p| p.to_string_lossy().into_owned());
            let recorded = existing
                .clone()
                .or_else(|| candidates.first().map(|p| p.to_string_lossy().into_owned()));
            (existing, recorded)
        };

        let install_date = format_install_date(query_reg_sz(hkey, "InstallDate").as_deref())
            .or_else(|| query_reg_last_write_date(hkey))
            .or_else(|| existing_install_path.as_deref().and_then(dir_install_date));

        let reported_bytes = query_reg_dword(hkey, "EstimatedSize")
            .filter(|sz| *sz != 0)
            .map(|sz| u64::from(sz) * 1024);

        let is_self = name.eq_ignore_ascii_case("CleanDisk")
            || existing_install_path
                .as_deref()
                .is_some_and(|p| self_dir_key.is_some_and(|sd| crate::retained::path_key(p) == sd));

        let parsed_uninstaller = uninstall_string
            .as_deref()
            .and_then(parse_uninstall_command)
            .or_else(|| {
                quiet_uninstall_string
                    .as_deref()
                    .and_then(parse_uninstall_command)
            });

        let uninstaller_missing = match &parsed_uninstaller {
            Some((exe, _)) => {
                let exe_lower = Path::new(exe)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_system_host = matches!(
                    exe_lower.as_str(),
                    "msiexec.exe" | "msiexec" | "rundll32.exe" | "rundll32" | "cmd.exe"
                );
                !is_system_host && Path::new(exe).is_absolute() && !Path::new(exe).exists()
            }
            None => true,
        };

        let icon_missing = display_icon
            .as_deref()
            .and_then(parse_path_from_display_icon)
            .is_some_and(|p| Path::new(&p).is_absolute() && !Path::new(&p).exists());

        let is_stale_entry = !is_self
            && existing_install_path.is_none()
            && !is_windows_installer
            && (uninstaller_missing || icon_missing)
            && (recorded_install_path.is_some() || uninstaller_missing || is_browser_app);

        let can_uninstall =
            !is_self && !is_stale_entry && parsed_uninstaller.is_some() && !uninstaller_missing;

        Some(RawAppRecord {
            entry: InstalledAppEntry {
                id: format!(r"{hive_name}\{full_key}"),
                name,
                publisher,
                version,
                install_date,
                install_path: existing_install_path.or(recorded_install_path),
                reported_bytes,
                registry_hive: hive_name.to_string(),
                registry_key: full_key.to_string(),
                is_windows_installer,
                can_uninstall,
                is_stale_entry,
                is_browser_app,
            },
            uninstall_string,
            quiet_uninstall_string,
        })
    }

    pub fn list_installed_apps() -> Vec<InstalledAppEntry> {
        enumerate_raw_apps().into_iter().map(|r| r.entry).collect()
    }

    /// Batch-measures actual disk usage for registered installed app folders lacking `EstimatedSize`.
    /// Runs up to 4 scoped worker threads with tight per-directory and total budgets so the UI populates
    /// sizes asynchronously without stalling.
    pub fn measure_registered_app_locations(paths: Vec<String>) -> HashMap<String, u64> {
        let valid_keys: HashSet<String> = list_installed_apps()
            .into_iter()
            .filter(|app| !app.is_stale_entry)
            .filter_map(|app| app.install_path)
            .map(|p| crate::retained::path_key(&p))
            .filter(|k| !k.is_empty())
            .collect();

        let mut deduped: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for raw in paths.into_iter().take(120) {
            let key = crate::retained::path_key(&raw);
            if key.is_empty() || !valid_keys.contains(&key) || !seen.insert(key) {
                continue;
            }
            let p = Path::new(&raw);
            if crate::custom_cache::plain_local_path(p) && p.is_dir() {
                deduped.push(raw);
            }
        }
        if deduped.is_empty() {
            return HashMap::new();
        }

        let batch_deadline = Instant::now() + Duration::from_secs(10);
        let cursor = AtomicUsize::new(0);
        let worker_count = deduped.len().min(4);
        let results = std::sync::Mutex::new(HashMap::with_capacity(deduped.len()));
        let cancel = AtomicBool::new(false);

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| loop {
                    if Instant::now() >= batch_deadline {
                        break;
                    }
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(raw_path) = deduped.get(idx) else {
                        break;
                    };
                    let per_dir_deadline =
                        (Instant::now() + Duration::from_millis(2000)).min(batch_deadline);
                    let root = Path::new(raw_path);
                    if let Some((bytes, _)) = measure_plain_subtree(
                        root,
                        &|_| Instant::now() >= per_dir_deadline,
                        &cancel,
                    ) {
                        if Instant::now() < per_dir_deadline {
                            results.lock().unwrap().insert(raw_path.clone(), bytes);
                        }
                    }
                });
            }
        });

        results.into_inner().unwrap()
    }

    pub fn launch_app_uninstaller(
        app_id: &str,
        reparse_graph: &ReparseGraph,
    ) -> Result<UninstallLaunchResult, String> {
        let records = enumerate_raw_apps();
        let rec = records
            .into_iter()
            .find(|r| r.entry.id.eq_ignore_ascii_case(app_id))
            .ok_or_else(|| "未找到该应用的卸载注册表项，可能已被卸载。".to_string())?;

        if !rec.entry.can_uninstall {
            return Err(
                "该应用没有有效的官方卸载程序（或受保护），请使用「扫描残留」或「系统应用设置」。"
                    .into(),
            );
        }

        let cmd_raw = rec
            .uninstall_string
            .as_deref()
            .or(rec.quiet_uninstall_string.as_deref())
            .ok_or_else(|| "注册表缺少 UninstallString 命令。".to_string())?;
        let (exe, args) = parse_uninstall_command(cmd_raw)
            .ok_or_else(|| format!("无法解析卸载命令: {cmd_raw}"))?;

        let exit_code = run_shell_uninstaller(&exe, &args)?;

        // Some NSIS/Inno/Chrome-PWA uninstallers hand off asynchronously and remove the key moments later.
        let poll_rounds = if rec.entry.is_browser_app { 10 } else { 3 };
        let mut still_registered =
            reg_key_exists(&rec.entry.registry_hive, &rec.entry.registry_key);
        for _ in 0..poll_rounds {
            if !still_registered {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            still_registered = reg_key_exists(&rec.entry.registry_hive, &rec.entry.registry_key);
        }

        let leftovers = scan_app_leftovers(&rec.entry, reparse_graph);
        Ok(UninstallLaunchResult {
            app_id: rec.entry.id,
            app_name: rec.entry.name,
            launched: true,
            exit_code,
            still_registered,
            leftovers,
        })
    }

    fn run_shell_uninstaller(exe: &str, args: &str) -> Result<Option<u32>, String> {
        let try_launch = |verb: Option<&str>| -> Result<Option<u32>, windows::core::Error> {
            let wide_file = to_wide(exe);
            let wide_args = to_wide(args);
            let wide_verb = verb.map(to_wide);
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS,
                lpVerb: wide_verb
                    .as_ref()
                    .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
                lpFile: PCWSTR(wide_file.as_ptr()),
                lpParameters: if args.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(wide_args.as_ptr())
                },
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            unsafe { ShellExecuteExW(&mut info) }?;
            let proc_handle = info.hProcess;
            if proc_handle.is_invalid() || proc_handle.0.is_null() {
                return Ok(None);
            }
            unsafe {
                let _ = WaitForSingleObject(proc_handle, INFINITE);
                let mut code = 0u32;
                let got_code = GetExitCodeProcess(proc_handle, &mut code).is_ok();
                let _ = CloseHandle(proc_handle);
                Ok(got_code.then_some(code))
            }
        };

        match try_launch(None) {
            Ok(code) => Ok(code),
            Err(err) if err.code() == ERROR_ELEVATION_REQUIRED.to_hresult() => {
                match try_launch(Some("runas")) {
                    Ok(code) => Ok(code),
                    Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {
                        Err("已取消管理员卸载授权。".into())
                    }
                    Err(e) => Err(format!("启动卸载程序失败: {e}")),
                }
            }
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => {
                Err("已取消卸载操作。".into())
            }
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                Err(format!("卸载程序不存在: {exe}"))
            }
            Err(err) => Err(format!("启动卸载程序失败: {err}")),
        }
    }

    pub fn scan_app_leftovers(
        app: &InstalledAppEntry,
        reparse_graph: &ReparseGraph,
    ) -> AppLeftoverReport {
        let still_registered = reg_key_exists(&app.registry_hive, &app.registry_key);
        let packs = load_all_packs(Some(&cleandisk_rules::loader::user_rules_dir_path()))
            .unwrap_or_default();
        let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&prot_cfg, true);
        let retained = crate::retained::RetainedPaths::load(&default_db_path()).unwrap_or_default();
        let other_apps: Vec<InstalledAppEntry> = list_installed_apps()
            .into_iter()
            .filter(|other| !other.id.eq_ignore_ascii_case(&app.id))
            .collect();

        let other_install_keys: Vec<String> = other_apps
            .iter()
            .filter_map(|o| o.install_path.as_deref())
            .map(crate::retained::path_key)
            .collect();
        let other_app_names: HashSet<String> = other_apps
            .iter()
            .flat_map(|o| {
                let cleaned = clean_app_match_name(&o.name);
                [normalize_match_key(&o.name), normalize_match_key(&cleaned)]
            })
            .filter(|s| s.len() >= 3)
            .collect();

        let clean_name = clean_app_match_name(&app.name);
        let install_basename = app
            .install_path
            .as_deref()
            .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
            .map(str::to_string);
        let clean_publisher = app.publisher.as_deref().map(clean_app_match_name);

        let mut exact_names: HashSet<String> = HashSet::new();
        for candidate in [
            Some(app.name.as_str()),
            Some(clean_name.as_str()),
            install_basename.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let norm = normalize_match_key(candidate);
            if !is_broad_or_unsafe_name(&norm) && !other_app_names.contains(&norm) {
                exact_names.insert(norm);
            }
        }

        let install_path_key = app
            .install_path
            .as_deref()
            .map(crate::retained::path_key)
            .filter(|k| !k.is_empty());

        let overlaps_other_app = |p: &Path| -> bool {
            let key = crate::retained::path_key(&p.to_string_lossy());
            other_install_keys
                .iter()
                .any(|other| crate::retained::overlaps_key(&key, other))
        };

        let mut files: Vec<LeftoverFileItem> = Vec::new();
        let mut seen_file_keys: HashSet<String> = HashSet::new();
        let cancel = AtomicBool::new(false);

        let mut push_file_item = |path: PathBuf, kind: &str, confidence: &str, reason: String| {
            let raw = path.to_string_lossy().into_owned();
            let key = crate::retained::path_key(&raw);
            let allow_self_crx = app.is_browser_app && is_safe_pwa_crx_dir(&path);
            if key.is_empty()
                || seen_file_keys.contains(&key)
                || !path.exists()
                || !has_plain_cleanup_ancestry(&path)
                || retained.overlaps(&path)
                || reparse_graph.is_live_referenced(&raw)
                || overlaps_other_app(&path)
                || is_system_protected_path(&raw)
                || (!allow_self_crx
                    && matches!(
                        protector.check_path(&raw),
                        ProtectionVerdict::Blocked { .. }
                    ))
            {
                return;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                return;
            };
            if is_cleanup_reparse(&meta) {
                return;
            }
            let (size_bytes, file_count) = if meta.is_file() {
                (meta.len(), 1)
            } else {
                measure_plain_subtree(&path, &|_| false, &cancel).unwrap_or((0, 0))
            };
            seen_file_keys.insert(key);
            files.push(LeftoverFileItem {
                path: raw,
                kind: kind.to_string(),
                size_bytes,
                file_count,
                confidence: confidence.to_string(),
                reason,
            });
        };

        let pwa_app_id = app
            .is_browser_app
            .then(|| extract_pwa_app_id(app.install_path.as_deref()))
            .flatten();

        // 1. Original install directory
        if app.is_browser_app {
            // Browser PWAs: ONLY ever inspect their dedicated `_crx_<id>` directory (never Chrome/Edge roots).
            if let Some(ref ip) = app.install_path {
                let p = PathBuf::from(ip);
                if p.is_dir() && is_safe_pwa_crx_dir(&p) {
                    let conf = if !still_registered { "high" } else { "review" };
                    let reason = if !still_registered {
                        "已卸载网页应用的残留图标目录".into()
                    } else {
                        "浏览器未自动移除该网页应用，勾选可清理其图标目录".into()
                    };
                    push_file_item(p, "install_dir", conf, reason);
                }
            }
        } else if !still_registered {
            if let Some(ref ip) = app.install_path {
                let p = PathBuf::from(ip);
                if p.is_dir() && is_valid_install_dir_for_cleanup(&p) {
                    push_file_item(p, "install_dir", "high", "卸载后残留的原安装目录".into());
                }
            }
        }

        // 2. AppData / LocalAppData / LocalAppData\Programs / ProgramData exact matches
        // Skipped for browser PWAs so a web app named e.g. "GitHub" or "Microsoft 365" never matches desktop app folders.
        if !app.is_browser_app {
            let mut scan_roots: Vec<(PathBuf, &str)> = Vec::new();
            if let Some(v) = std::env::var_os("APPDATA") {
                scan_roots.push((PathBuf::from(v), "appdata"));
            }
            if let Some(v) = std::env::var_os("LOCALAPPDATA") {
                let local = PathBuf::from(v);
                scan_roots.push((local.clone(), "appdata"));
                scan_roots.push((local.join("Programs"), "install_dir"));
            }
            if let Some(v) = std::env::var_os("PROGRAMDATA") {
                scan_roots.push((PathBuf::from(v), "programdata"));
            }

            let publisher_norm = clean_publisher
                .as_deref()
                .map(normalize_match_key)
                .filter(|p| p.len() >= 3);

            for (root, kind) in scan_roots {
                let Ok(rd) = std::fs::read_dir(&root) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let fname = entry.file_name().to_string_lossy().to_string();
                    let fname_norm = normalize_match_key(&fname);
                    if exact_names.contains(&fname_norm) {
                        let conf = if !still_registered { "high" } else { "review" };
                        push_file_item(
                            p,
                            kind,
                            conf,
                            format!("与「{}」精确匹配的应用数据目录", app.name),
                        );
                    } else if publisher_norm
                        .as_deref()
                        .is_some_and(|pub_key| pub_key == fname_norm)
                    {
                        // Check one level inside vendor directory: `<Vendor>\<ExactApp>`
                        if let Ok(sub_rd) = std::fs::read_dir(&p) {
                            for sub in sub_rd.flatten() {
                                let sp = sub.path();
                                if !sp.is_dir() {
                                    continue;
                                }
                                let sub_norm =
                                    normalize_match_key(&sub.file_name().to_string_lossy());
                                if exact_names.contains(&sub_norm) {
                                    let conf = if !still_registered { "high" } else { "review" };
                                    push_file_item(
                                        sp,
                                        kind,
                                        conf,
                                        format!("厂商目录下与「{}」精确匹配的子目录", app.name),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3. Broken shortcuts (.lnk) on Desktop & Start Menu (plus PWA `--app-id=` shortcuts)
        if !still_registered || app.is_stale_entry || app.is_browser_app {
            let mut shortcut_roots = Vec::new();
            if let Some(up) = std::env::var_os("USERPROFILE") {
                shortcut_roots.push(PathBuf::from(up).join("Desktop"));
            }
            if let Some(pub_dir) = std::env::var_os("PUBLIC") {
                shortcut_roots.push(PathBuf::from(pub_dir).join("Desktop"));
            }
            if let Some(ad) = std::env::var_os("APPDATA") {
                shortcut_roots.push(
                    PathBuf::from(ad)
                        .join("Microsoft")
                        .join("Windows")
                        .join("Start Menu")
                        .join("Programs"),
                );
            }
            if let Some(pd) = std::env::var_os("PROGRAMDATA") {
                shortcut_roots.push(
                    PathBuf::from(pd)
                        .join("Microsoft")
                        .join("Windows")
                        .join("Start Menu")
                        .join("Programs"),
                );
            }
            for sroot in shortcut_roots {
                scan_broken_shortcuts(
                    &sroot,
                    &exact_names,
                    install_path_key.as_deref(),
                    pwa_app_id.as_deref(),
                    !still_registered || app.is_stale_entry,
                    &mut push_file_item,
                );
            }
        }

        // 4. Scoped Registry leftovers
        let mut registry_items: Vec<LeftoverRegistryItem> = Vec::new();
        let mut seen_reg: HashSet<String> = HashSet::new();
        let mut push_reg = |item: LeftoverRegistryItem| {
            if !is_allowed_registry_target(&item.hive, &item.key_path, item.value_name.as_deref()) {
                return;
            }
            let dedup = format!(
                "{}\\{}::{}",
                item.hive,
                item.key_path.to_ascii_lowercase(),
                item.value_name
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
            );
            if seen_reg.insert(dedup) {
                registry_items.push(item);
            }
        };

        // 4a. Own stale Uninstall entry — OR stubborn browser PWA key left behind after Chrome/Edge ignored uninstall
        if still_registered && (app.is_stale_entry || app.is_browser_app) {
            let (conf, reason) = if app.is_stale_entry {
                (
                    "high",
                    if app.is_browser_app {
                        "已失效的浏览器网页应用卸载项"
                    } else {
                        "指向已失效卸载程序/安装目录的残余卸载项"
                    },
                )
            } else {
                (
                    "review",
                    "浏览器未自动移除的网页应用卸载项（勾选可直接清理）",
                )
            };
            push_reg(LeftoverRegistryItem {
                hive: app.registry_hive.clone(),
                key_path: app.registry_key.clone(),
                value_name: None,
                kind: "uninstall_key".into(),
                confidence: conf.into(),
                reason: reason.into(),
            });
        }

        // 4b-4d. Desktop software registry keys / Run / App Paths (never run generic name matching for browser PWAs)
        if !app.is_browser_app {
            let publisher_norm = clean_publisher
                .as_deref()
                .map(normalize_match_key)
                .filter(|p| p.len() >= 3);
            let sw_roots: &[(&str, &str)] = &[
                ("HKCU", "SOFTWARE"),
                ("HKLM", "SOFTWARE"),
                ("HKLM", r"SOFTWARE\WOW6432Node"),
            ];
            for &(hive_name, sw_root) in sw_roots {
                let Some(hive) = hive_from_str(hive_name) else {
                    continue;
                };
                for sub in enum_subkeys(hive, sw_root) {
                    let sub_norm = normalize_match_key(&sub);
                    if exact_names.contains(&sub_norm) {
                        let conf = if !still_registered && hive_name == "HKCU" {
                            "high"
                        } else {
                            "review"
                        };
                        push_reg(LeftoverRegistryItem {
                            hive: hive_name.to_string(),
                            key_path: format!(r"{sw_root}\{sub}"),
                            value_name: None,
                            kind: "software_key".into(),
                            confidence: conf.into(),
                            reason: format!("与「{}」精确匹配的软件配置注册表键", app.name),
                        });
                    } else if publisher_norm
                        .as_deref()
                        .is_some_and(|pub_key| pub_key == sub_norm)
                    {
                        let vendor_key = format!(r"{sw_root}\{sub}");
                        for child in enum_subkeys(hive, &vendor_key) {
                            let child_norm = normalize_match_key(&child);
                            if exact_names.contains(&child_norm) {
                                let conf = if !still_registered && hive_name == "HKCU" {
                                    "high"
                                } else {
                                    "review"
                                };
                                push_reg(LeftoverRegistryItem {
                                    hive: hive_name.to_string(),
                                    key_path: format!(r"{vendor_key}\{child}"),
                                    value_name: None,
                                    kind: "software_key".into(),
                                    confidence: conf.into(),
                                    reason: format!("厂商键下与「{}」精确匹配的配置键", app.name),
                                });
                            }
                        }
                    }
                }
            }

            // 4c. Broken Startup `Run`/`RunOnce` values pointing inside uninstalled install_path
            if let Some(ref ip_key) = install_path_key {
                for &(hive_name, run_key) in RUN_ROOTS {
                    let Some(hive) = hive_from_str(hive_name) else {
                        continue;
                    };
                    for (val_name, val_data) in enum_sz_values(hive, run_key) {
                        if let Some((exe, _)) = parse_uninstall_command(&val_data) {
                            let exe_key = crate::retained::path_key(&exe);
                            if crate::retained::overlaps_key(&exe_key, ip_key)
                                && !Path::new(&exe).exists()
                            {
                                push_reg(LeftoverRegistryItem {
                                    hive: hive_name.to_string(),
                                    key_path: run_key.to_string(),
                                    value_name: Some(val_name),
                                    kind: "startup_value".into(),
                                    confidence: "high".into(),
                                    reason: "指向已删除程序路径的失效自启动项".into(),
                                });
                            }
                        }
                    }
                }

                // 4d. Broken App Paths subkeys pointing inside uninstalled install_path
                for &(hive_name, ap_root) in APP_PATHS_ROOTS {
                    let Some(hive) = hive_from_str(hive_name) else {
                        continue;
                    };
                    for exe_key_name in enum_subkeys(hive, ap_root) {
                        if !exe_key_name.to_ascii_lowercase().ends_with(".exe") {
                            continue;
                        }
                        let full_ap = format!(r"{ap_root}\{exe_key_name}");
                        let wide = to_wide(&full_ap);
                        let mut hkey = HKEY::default();
                        if unsafe {
                            RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey)
                        }
                        .is_ok()
                        {
                            let default_val = query_reg_sz(hkey, "");
                            unsafe {
                                let _ = RegCloseKey(hkey);
                            }
                            if let Some(raw_target) = default_val {
                                let cleaned = expand_env_vars(raw_target.trim_matches('"'));
                                let target_key = crate::retained::path_key(&cleaned);
                                if crate::retained::overlaps_key(&target_key, ip_key)
                                    && !Path::new(&cleaned).exists()
                                {
                                    push_reg(LeftoverRegistryItem {
                                        hive: hive_name.to_string(),
                                        key_path: full_ap,
                                        value_name: None,
                                        kind: "app_path".into(),
                                        confidence: "high".into(),
                                        reason: "指向已删除可执行文件的失效 App Paths 注册项"
                                            .into(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        files.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then(a.path.cmp(&b.path)));
        let total_file_bytes = files
            .iter()
            .map(|f| f.size_bytes)
            .fold(0u64, u64::saturating_add);

        AppLeftoverReport {
            app_id: app.id.clone(),
            app_name: app.name.clone(),
            still_registered,
            files,
            registry_items,
            total_file_bytes,
        }
    }

    fn scan_broken_shortcuts<F>(
        root: &Path,
        exact_names: &HashSet<String>,
        install_path_key: Option<&str>,
        pwa_app_id: Option<&str>,
        high_confidence: bool,
        push_file_item: &mut F,
    ) where
        F: FnMut(PathBuf, &str, &str, String),
    {
        if !root.is_dir() {
            return;
        }
        let mut stack = vec![(root.to_path_buf(), 0u32)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 2 {
                continue;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                let Ok(md) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                if is_cleanup_reparse(&md) {
                    continue;
                }
                if md.is_dir() {
                    let dname = normalize_match_key(&entry.file_name().to_string_lossy());
                    if depth == 0 && pwa_app_id.is_none() && exact_names.contains(&dname) {
                        // Start Menu subfolder with exact app name: only flag if empty or all .lnk inside are broken
                        let all_broken = std::fs::read_dir(&p).ok().is_some_and(|items| {
                            let mut has_any = false;
                            for item in items.flatten() {
                                has_any = true;
                                let ip = item.path();
                                if ip
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
                                {
                                    if let Some((Some(target), _)) = resolve_lnk_info(&ip) {
                                        if target.exists() {
                                            return false;
                                        }
                                    } else {
                                        return false;
                                    }
                                } else {
                                    return false;
                                }
                            }
                            has_any
                        });
                        if all_broken {
                            push_file_item(
                                p,
                                "shortcut",
                                "high",
                                "开始菜单中已失效的应用快捷方式目录".into(),
                            );
                            continue;
                        }
                    }
                    stack.push((p, depth + 1));
                } else if md.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
                {
                    let Some((target_opt, args)) = resolve_lnk_info(&p) else {
                        continue;
                    };
                    if let Some(app_id) = pwa_app_id {
                        let args_lower = args.to_ascii_lowercase();
                        if args_lower.contains(&format!("--app-id={app_id}")) {
                            push_file_item(
                                p,
                                "shortcut",
                                if high_confidence { "high" } else { "review" },
                                "关联该网页应用的快捷方式".into(),
                            );
                        }
                        continue;
                    }
                    let Some(target) = target_opt else {
                        continue;
                    };
                    if target.exists() {
                        continue;
                    }
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(normalize_match_key)
                        .unwrap_or_default();
                    let target_key = crate::retained::path_key(&target.to_string_lossy());
                    let matches_install = install_path_key
                        .is_some_and(|ip| crate::retained::overlaps_key(&target_key, ip));
                    if matches_install || exact_names.contains(&stem) {
                        push_file_item(
                            p,
                            "shortcut",
                            "high",
                            "指向已卸载程序的失效快捷方式".into(),
                        );
                    }
                }
            }
        }
    }

    fn resolve_lnk_info(lnk_path: &Path) -> Option<(Option<PathBuf>, String)> {
        use windows::core::Interface;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED, STGM_READ,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        unsafe {
            let hr_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = hr_init.is_ok();
            let result = (|| -> Option<(Option<PathBuf>, String)> {
                let shell_link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
                let persist: IPersistFile = shell_link.cast().ok()?;
                let wide_lnk: Vec<u16> = lnk_path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                persist.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ).ok()?;
                let mut target_buf = [0u16; 1024];
                let target = if shell_link
                    .GetPath(&mut target_buf, std::ptr::null_mut(), 0)
                    .is_ok()
                {
                    let end = target_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(target_buf.len());
                    let raw = String::from_utf16_lossy(&target_buf[..end])
                        .trim()
                        .to_string();
                    (!raw.is_empty()).then(|| PathBuf::from(raw))
                } else {
                    None
                };
                let mut args_buf = [0u16; 1024];
                let args = if shell_link.GetArguments(&mut args_buf).is_ok() {
                    let end = args_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(args_buf.len());
                    String::from_utf16_lossy(&args_buf[..end])
                        .trim()
                        .to_string()
                } else {
                    String::new()
                };
                Some((target, args))
            })();
            if should_uninit {
                CoUninitialize();
            }
            result
        }
    }

    pub fn clean_app_leftovers(
        req: CleanAppLeftoversRequest,
        reparse_graph: &ReparseGraph,
    ) -> Result<AppLeftoverCleanResult, String> {
        let _mutex_guard = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
            .map_err(|e| format!("无法获取清理互斥锁: {e}"))?;

        let mut files_cleaned = 0usize;
        let mut files_skipped = 0usize;
        let mut bytes_freed = 0u64;
        let mut vault_session_id = None;
        let mut errors = Vec::new();
        let cancel = AtomicBool::new(false);

        // No registry or file mutations until both sets have been verified.
        let valid_reg_items: Vec<&LeftoverRegistryItem> = req
            .registry_items
            .iter()
            .filter(|item| {
                is_allowed_registry_target(&item.hive, &item.key_path, item.value_name.as_deref())
            })
            .collect();

        let mut registry_cleaned = 0usize;
        let mut registry_failed = 0usize;
        let mut needs_admin_count = 0usize;
        let mut registry_backup_path = None;

        if valid_reg_items.len() != req.registry_items.len() {
            return Err("注册表选择已失效，请重新扫描。".into());
        }

        let packs = load_all_packs(Some(&cleandisk_rules::loader::user_rules_dir_path()))
            .map_err(|e| e.to_string())?;
        let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&prot_cfg, true);
        let database = default_db_path();
        let retained = crate::retained::RetainedPaths::load(&database)?;

        let mut eligible_files: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut seen_keys = HashSet::new();
        for raw_path in &req.file_paths {
            let p = PathBuf::from(raw_path);
            let key = crate::retained::path_key(raw_path);
            if key.is_empty() || !seen_keys.insert(key) {
                continue;
            }
            if !p.exists() {
                files_skipped += 1;
                continue;
            }
            if !has_plain_cleanup_ancestry(&p)
                || retained.overlaps(&p)
                || reparse_graph.is_live_referenced(raw_path)
                || is_system_protected_path(raw_path)
                || matches!(
                    protector.check_path(raw_path),
                    ProtectionVerdict::Blocked { .. }
                )
            {
                files_skipped += 1;
                errors.push(format!("受安全规则保护已跳过: {raw_path}"));
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                files_skipped += 1;
                continue;
            };
            if is_cleanup_reparse(&meta) {
                files_skipped += 1;
                continue;
            }
            let size = if meta.is_file() {
                meta.len()
            } else {
                measure_plain_subtree(&p, &|_| false, &cancel)
                    .map(|(b, _)| b)
                    .unwrap_or(0)
            };
            eligible_files.push(("app-uninstall-leftover".into(), p, size));
        }

        let source_drives: Vec<String> = eligible_files
            .iter()
            .filter_map(|(_, p, _)| {
                cleandisk_core::volume::normalize_drive_root(&p.to_string_lossy())
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let eligible_count = eligible_files.len();
        let destination_id = crate::executor::leftover_destination(
            req.track_mode,
            req.cross_vault_drive.as_deref(),
            &eligible_files,
        )?;
        if req.track_mode == VaultMode::RecycleBin {
            let mut totals = BTreeMap::<String, u64>::new();
            for (_, path, bytes) in &eligible_files {
                let drive = cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy())
                    .ok_or("不能确认回收站所在磁盘")?;
                let total = totals.entry(drive).or_default();
                *total = total.saturating_add(*bytes);
            }
            for (drive, total) in totals {
                cleandisk_vault::preflight_recycle_bin(&drive, total)?;
            }
        }
        let registry_state = registry_fingerprint(&valid_reg_items)?;
        let preflight_token = crate::executor::check_preflight(
            req.dry_run,
            req.expected_preflight.as_deref(),
            (
                "uninstall",
                &req.app_name,
                &req.file_paths,
                &valid_reg_items,
                &registry_state,
                req.track_mode,
                &req.cross_vault_drive,
                destination_id,
                req.cooling_hours,
            ),
            &eligible_files,
            &cancel,
        )?;
        if req.dry_run {
            return Ok(AppLeftoverCleanResult {
                preflight_token,
                eligible_files: eligible_count,
                files_skipped,
                track_mode: Some(req.track_mode),
                errors,
                ..Default::default()
            });
        }

        if !valid_reg_items.is_empty() {
            let backup_path = export_registry_backup(&req.app_name, &valid_reg_items)?;
            if registry_fingerprint(&valid_reg_items)? != registry_state {
                return Err("注册表内容已更改，请重新检查。".into());
            }
            registry_backup_path = Some(backup_path.to_string_lossy().into_owned());

            for item in valid_reg_items {
                match delete_registry_item(item) {
                    Ok(()) => registry_cleaned += 1,
                    Err(RegDeleteErr::AccessDenied) => {
                        registry_failed += 1;
                        needs_admin_count += 1;
                        errors.push(format!(
                            "需要管理员权限才能删除 {}\\{}",
                            item.hive, item.key_path
                        ));
                    }
                    Err(RegDeleteErr::Other(msg)) => {
                        registry_failed += 1;
                        errors.push(msg);
                    }
                }
            }
        }

        let before: Vec<_> = source_drives
            .iter()
            .map(|root| cleandisk_core::volume::sample_space(root))
            .collect();

        if !eligible_files.is_empty() {
            match req.track_mode {
                VaultMode::RecycleBin => {
                    let mut by_drive: BTreeMap<String, Vec<(PathBuf, u64)>> = BTreeMap::new();
                    for (_, p, sz) in eligible_files {
                        if let Some(drv) =
                            cleandisk_core::volume::normalize_drive_root(&p.to_string_lossy())
                        {
                            by_drive.entry(drv).or_default().push((p, sz));
                        } else {
                            files_skipped += 1;
                        }
                    }
                    for (drv, items) in by_drive {
                        let paths: Vec<PathBuf> = items.iter().map(|(p, _)| p.clone()).collect();
                        let sum: u64 = items.iter().map(|(_, s)| *s).sum();
                        match send_to_recycle_bin_checked(&drv, &paths, sum) {
                            Ok(outcomes) => {
                                for ((_, sz), outcome) in items.into_iter().zip(outcomes) {
                                    if outcome == RecycleOutcome::Recycled {
                                        files_cleaned += 1;
                                        bytes_freed = bytes_freed.saturating_add(sz);
                                    } else {
                                        files_skipped += 1;
                                    }
                                }
                            }
                            Err(err) => {
                                files_skipped += items.len();
                                errors.push(err);
                            }
                        }
                    }
                }
                VaultMode::SameVolume | VaultMode::CrossVolume => {
                    let primary_drive = eligible_files
                        .first()
                        .and_then(|(_, p, _)| {
                            cleandisk_core::volume::normalize_drive_root(&p.to_string_lossy())
                        })
                        .unwrap_or_else(|| "C:\\".to_string());
                    let vault_base = if req.track_mode == VaultMode::CrossVolume {
                        let target_drv = req
                            .cross_vault_drive
                            .as_deref()
                            .and_then(cleandisk_core::volume::normalize_drive_root)
                            .ok_or_else(|| "跨盘隔离需要有效的目标磁盘".to_string())?;
                        PathBuf::from(target_drv).join(".CleanDiskVault")
                    } else {
                        PathBuf::from(primary_drive).join(".CleanDiskVault")
                    };
                    let session_id = format!(
                        "cd-uninst-{}-{}",
                        Utc::now().format("%Y%m%d-%H%M%S"),
                        uuid::Uuid::new_v4()
                    );
                    let store = VaultStore::open(&database).map_err(|e| e.to_string())?;
                    let qrep = quarantine_paths_with_mode(
                        &store,
                        &session_id,
                        "app-uninstall-leftover",
                        req.track_mode,
                        &vault_base,
                        req.cooling_hours.unwrap_or(72).max(0),
                        &eligible_files,
                    )
                    .map_err(|e| e.to_string())?;
                    files_cleaned += qrep.moved_items;
                    files_skipped += qrep.skipped_items;
                    bytes_freed = bytes_freed.saturating_add(qrep.moved_bytes);
                    errors.extend(qrep.skipped_reasons);
                    if qrep.moved_items > 0 {
                        vault_session_id = Some(session_id);
                    }
                }
                VaultMode::PermanentDelete => {
                    let never = AtomicBool::new(false);
                    for (_, p, _sz) in eligible_files {
                        let outcome = permanent_delete_tree_cancelable(&p, &never);
                        if outcome.root_removed {
                            files_cleaned += 1;
                            bytes_freed = bytes_freed.saturating_add(outcome.deleted_bytes);
                        } else if outcome.deleted_files > 0 {
                            files_cleaned += 1;
                            bytes_freed = bytes_freed.saturating_add(outcome.deleted_bytes);
                            files_skipped += 1;
                            if let Some(err) = outcome.first_error {
                                errors.push(format!("部分删除失败 {}: {err}", p.display()));
                            }
                        } else {
                            files_skipped += 1;
                            let err = outcome.first_error.unwrap_or_else(|| "目标无法删除".into());
                            errors.push(format!("删除失败 {}: {err}", p.display()));
                        }
                    }
                }
            }
        }

        let after: Vec<_> = source_drives
            .iter()
            .map(|root| cleandisk_core::volume::sample_space(root))
            .collect();
        let actual_freed_bytes = cleandisk_core::volume::source_space_delta(
            before
                .iter()
                .zip(&after)
                .map(|(a, b)| (a.as_ref(), b.as_ref())),
        );

        Ok(AppLeftoverCleanResult {
            preflight_token: None,
            eligible_files: eligible_count,
            files_cleaned,
            files_skipped,
            bytes_freed,
            actual_freed_bytes,
            track_mode: Some(req.track_mode),
            vault_session_id,
            registry_cleaned,
            registry_failed,
            registry_backup_path,
            needs_admin_count,
            errors,
        })
    }

    enum RegDeleteErr {
        AccessDenied,
        Other(String),
    }

    fn delete_registry_item(item: &LeftoverRegistryItem) -> Result<(), RegDeleteErr> {
        let hive = hive_from_str(&item.hive)
            .ok_or_else(|| RegDeleteErr::Other(format!("未知注册表根键: {}", item.hive)))?;

        if let Some(ref val_name) = item.value_name {
            let wide_key = to_wide(&item.key_path);
            let mut hkey = HKEY::default();
            let open_res = unsafe {
                RegOpenKeyExW(hive, PCWSTR(wide_key.as_ptr()), 0, KEY_SET_VALUE, &mut hkey)
            };
            if let Err(err) = open_res.ok() {
                return if err.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    Err(RegDeleteErr::AccessDenied)
                } else {
                    Err(RegDeleteErr::Other(format!(
                        "无法打开注册表键 {}\\{}: {err}",
                        item.hive, item.key_path
                    )))
                };
            }
            let wide_val = to_wide(val_name);
            let del_res = unsafe { RegDeleteValueW(hkey, PCWSTR(wide_val.as_ptr())) };
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            match del_res.ok() {
                Ok(()) => Ok(()),
                Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                    Err(RegDeleteErr::AccessDenied)
                }
                Err(err) => Err(RegDeleteErr::Other(format!(
                    "删除注册表值 {}\\{} [{}] 失败: {err}",
                    item.hive, item.key_path, val_name
                ))),
            }
        } else {
            let Some((parent_path, leaf_name)) = item.key_path.rsplit_once('\\') else {
                return Err(RegDeleteErr::Other("禁止删除顶级注册表键".into()));
            };
            let wide_parent = to_wide(parent_path);
            let mut hparent = HKEY::default();
            let open_res = unsafe {
                RegOpenKeyExW(
                    hive,
                    PCWSTR(wide_parent.as_ptr()),
                    0,
                    KEY_WRITE,
                    &mut hparent,
                )
            };
            if let Err(err) = open_res.ok() {
                return if err.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    Err(RegDeleteErr::AccessDenied)
                } else {
                    Err(RegDeleteErr::Other(format!(
                        "无法打开父键 {}\\{}: {err}",
                        item.hive, parent_path
                    )))
                };
            }
            let wide_leaf = to_wide(leaf_name);
            let del_res = unsafe { RegDeleteTreeW(hparent, PCWSTR(wide_leaf.as_ptr())) };
            unsafe {
                let _ = RegCloseKey(hparent);
            }
            match del_res.ok() {
                Ok(()) => Ok(()),
                Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                    Err(RegDeleteErr::AccessDenied)
                }
                Err(err) => Err(RegDeleteErr::Other(format!(
                    "删除注册表键 {}\\{} 失败: {err}",
                    item.hive, item.key_path
                ))),
            }
        }
    }

    /// Exports all affected registry keys via native `reg.exe export` into a single standard
    /// UTF-16LE `.reg` backup file before any deletion occurs.
    // Read only the chosen values or subtrees. Never persist the query output.
    fn registry_fingerprint(items: &[&LeftoverRegistryItem]) -> Result<String, String> {
        use std::os::windows::process::CommandExt;
        let mut digest = blake3::Hasher::new();
        for item in items {
            let reg = std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .ok_or("无法定位 Windows 目录")?
                .join("System32")
                .join("reg.exe");
            let mut command = std::process::Command::new(reg);
            command
                .creation_flags(0x0800_0000)
                .arg("query")
                .arg(format!("{}\\{}", item.hive, item.key_path));
            match item.value_name.as_deref() {
                None => command.arg("/s"),
                Some("") => command.arg("/ve"),
                Some(name) => command.args(["/v", name]),
            };
            let output = command.output().map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err("无法核对注册表项，请重新扫描或取消勾选。".into());
            }
            digest.update(blake3::hash(&output.stdout).as_bytes());
        }
        Ok(digest.finalize().to_hex().to_string())
    }

    fn export_registry_backup(
        app_name: &str,
        items: &[&LeftoverRegistryItem],
    ) -> Result<PathBuf, String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let backup_dir = registry_backups_dir();
        std::fs::create_dir_all(&backup_dir).map_err(|e| format!("无法创建注册表备份目录: {e}"))?;
        let _ = prune_registry_backups_in(
            &backup_dir,
            REGISTRY_BACKUP_RETENTION_DAYS,
            REGISTRY_BACKUP_MAX_FILES,
        );

        let slug: String = app_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(32)
            .collect();
        let stamp = uuid::Uuid::new_v4();
        let final_path = backup_dir.join(format!("uninstall-{stamp}-{slug}.reg"));

        let mut merged_text = String::from("Windows Registry Editor Version 5.00\r\n\r\n");
        let mut unique_keys = HashSet::new();
        let reg_exe = std::env::var("WINDIR")
            .map(|w| PathBuf::from(w).join("System32").join("reg.exe"))
            .unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32\reg.exe"));

        for (idx, item) in items.iter().enumerate() {
            let full = format!("{}\\{}", item.hive, item.key_path);
            if !unique_keys.insert(full.to_ascii_lowercase()) {
                continue;
            }
            let tmp = backup_dir.join(format!(".tmp-{stamp}-{idx}.reg"));
            let status = std::process::Command::new(&reg_exe)
                .args(["export", &full, &tmp.to_string_lossy(), "/y"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let bytes = status
                .ok()
                .filter(|out| out.status.success())
                .and_then(|_| std::fs::read(&tmp).ok());
            let _ = std::fs::remove_file(&tmp);
            let content =
                decode_reg_file_bytes(bytes.as_deref().ok_or("注册表备份失败，已停止清理。")?);
            let body = content
                .strip_prefix("Windows Registry Editor Version 5.00")
                .unwrap_or(&content)
                .trim();
            if !body.starts_with('[') {
                return Err("注册表备份内容无效，已停止清理。".into());
            }
            merged_text.push_str(body);
            merged_text.push_str("\r\n\r\n");
        }

        // Write standard UTF-16LE with BOM so Windows Registry Editor imports cleanly on double-click.
        let mut utf16_bytes = Vec::with_capacity(2 + merged_text.len() * 2);
        utf16_bytes.extend_from_slice(&[0xFF, 0xFE]);
        for unit in merged_text.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&final_path, &utf16_bytes)
            .map_err(|e| format!("写入注册表备份文件失败: {e}"))?;
        Ok(final_path)
    }

    fn decode_reg_file_bytes(bytes: &[u8]) -> String {
        if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
            let u16s: Vec<u16> = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_le_bytes(c))
                .collect();
            String::from_utf16_lossy(&u16s)
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

#[cfg(not(windows))]
mod win {
    use super::*;

    pub fn list_installed_apps() -> Vec<InstalledAppEntry> {
        Vec::new()
    }

    pub fn measure_registered_app_locations(_paths: Vec<String>) -> HashMap<String, u64> {
        HashMap::new()
    }

    pub fn launch_app_uninstaller(
        _app_id: &str,
        _reparse_graph: &ReparseGraph,
    ) -> Result<UninstallLaunchResult, String> {
        Err("Only supported on Windows".into())
    }

    pub fn scan_app_leftovers(
        app: &InstalledAppEntry,
        _reparse_graph: &ReparseGraph,
    ) -> AppLeftoverReport {
        AppLeftoverReport {
            app_id: app.id.clone(),
            app_name: app.name.clone(),
            still_registered: false,
            files: Vec::new(),
            registry_items: Vec::new(),
            total_file_bytes: 0,
        }
    }

    pub fn clean_app_leftovers(
        _req: CleanAppLeftoversRequest,
        _reparse_graph: &ReparseGraph,
    ) -> Result<AppLeftoverCleanResult, String> {
        Err("Only supported on Windows".into())
    }
}

pub use win::{
    clean_app_leftovers, launch_app_uninstaller, list_installed_apps,
    measure_registered_app_locations, scan_app_leftovers,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn leftover_preview_cannot_authorize_a_replaced_file() {
        let _guard = crate::test_mutation_guard();
        let path = std::env::temp_dir().join(format!("cd-uninst-{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"before").unwrap();
        let graph = ReparseGraph::default();
        let mut req = CleanAppLeftoversRequest {
            app_name: "Fixture".into(),
            file_paths: vec![path.to_string_lossy().into_owned()],
            registry_items: vec![],
            track_mode: VaultMode::SameVolume,
            cross_vault_drive: None,
            cooling_hours: Some(72),
            dry_run: true,
            expected_preflight: None,
        };
        let preview = clean_app_leftovers(req.clone(), &graph).unwrap();
        assert_eq!(preview.eligible_files, 1);
        assert_eq!(preview.files_cleaned, 0);
        req.dry_run = false;
        req.expected_preflight = preview.preflight_token;
        std::fs::write(&path, b"edited").unwrap();
        let err = clean_app_leftovers(req, &graph).unwrap_err();
        assert!(err.contains("changed after the preflight"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"edited");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn parses_quoted_unquoted_and_msiexec_uninstall_commands() {
        assert_eq!(
            parse_uninstall_command(r#""C:\Program Files\Demo App\unins000.exe" /SILENT"#),
            Some((
                r"C:\Program Files\Demo App\unins000.exe".into(),
                "/SILENT".into()
            ))
        );
        assert_eq!(
            parse_uninstall_command(r"C:\Program Files\My Tool\uninstall.exe /S"),
            Some((
                r"C:\Program Files\My Tool\uninstall.exe".into(),
                "/S".into()
            ))
        );
        assert_eq!(
            parse_uninstall_command("MsiExec.exe /I{12345678-1234-1234-1234-1234567890AB}"),
            Some((
                "MsiExec.exe".into(),
                "/X{12345678-1234-1234-1234-1234567890AB}".into()
            ))
        );
        assert_eq!(
            parse_uninstall_command(r"\\evil-server\share\uninstall.exe"),
            None
        );
    }

    #[test]
    fn cleans_app_names_and_dates_predictably() {
        assert_eq!(clean_app_match_name("Typora 1.9.5 (x64)"), "Typora");
        assert_eq!(clean_app_match_name("7-Zip 24.08 (x64)"), "7-Zip");
        assert_eq!(
            format_install_date(Some("20261214")),
            Some("2026-12-14".into())
        );
        assert_eq!(format_install_date(Some("invalid")), None);
    }

    #[test]
    fn enforces_strict_registry_cleanup_allowlist() {
        // Allowed scoped targets
        assert!(is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DemoApp",
            None
        ));
        assert!(is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\DemoApp",
            None
        ));
        assert!(is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\AcmeCorp\DemoApp",
            None
        ));
        assert!(is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run",
            Some("DemoAppUpdater")
        ));
        assert!(is_allowed_registry_target(
            "HKLM",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\demo.exe",
            None
        ));

        // Must BLOCK broad/system/dangerous targets
        assert!(!is_allowed_registry_target(
            "HKLM",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            None
        ));
        assert!(!is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run",
            None
        ));
        assert!(!is_allowed_registry_target(
            "HKLM",
            r"SYSTEM\CurrentControlSet",
            None
        ));
        assert!(!is_allowed_registry_target(
            "HKLM",
            r"SOFTWARE\Microsoft",
            None
        ));
        assert!(!is_allowed_registry_target(
            "HKLM",
            r"SOFTWARE\Microsoft\Windows",
            None
        ));
        assert!(!is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\Google",
            None
        ));
        assert!(!is_allowed_registry_target(
            "HKCU",
            r"SOFTWARE\CleanDisk",
            None
        ));
        assert!(!is_allowed_registry_target("HKCR", r".txt", None));
    }

    #[test]
    fn converts_windows_filetime_and_multi_format_dates() {
        assert_eq!(
            format_install_date(Some("2026-12-15")),
            Some("2026-12-15".into())
        );
        assert_eq!(
            format_install_date(Some("2026/05/09")),
            Some("2026-05-09".into())
        );
        assert_eq!(
            format_install_date(Some("02/24/2010")),
            Some("2010-02-24".into())
        );
        // 2024-01-01T00:00:00Z => Unix 1704067200s => Windows FILETIME ticks = 133485408000000000
        let ticks: u64 = 116_444_736_000_000_000 + 1_704_067_200 * 10_000_000;
        assert_eq!(
            format_windows_filetime(ticks as u32, (ticks >> 32) as u32),
            Some("2024-01-01".into())
        );
        assert_eq!(format_windows_filetime(0, 0), None);
    }

    #[test]
    fn detects_chromium_pwa_and_isolates_crx_path() {
        let icon = r"C:\Users\demo\AppData\Local\Google\Chrome\User Data\Default\Web Applications\_crx_bbhbmbkfhokmodhddbmnngadkemomdbd\V2EX.ico";
        let uninst = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory=Default --uninstall-app-id=bbhbmbkfhokmodhddbmnngadkemomdbd"#;
        assert!(is_chromium_pwa(
            Some(r"Google\Chrome"),
            Some(icon),
            Some(uninst)
        ));
        assert!(!is_chromium_pwa(
            Some("Google LLC"),
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe,0"),
            Some(
                r#""C:\Program Files\Google\Chrome\Application\157\Installer\setup.exe" --uninstall"#
            )
        ));
        let crx = extract_pwa_crx_dir(Some(icon)).unwrap();
        assert!(is_safe_pwa_crx_dir(&crx));
        assert_eq!(
            extract_pwa_app_id(Some(&crx.to_string_lossy())),
            Some("bbhbmbkfhokmodhddbmnngadkemomdbd".into())
        );
        assert!(!is_safe_pwa_crx_dir(Path::new(
            r"C:\Program Files\Google\Chrome\Application"
        )));
    }

    #[test]
    fn prunes_expired_and_excess_registry_backups() {
        let dir = std::env::temp_dir().join(format!("cleandisk-regprune-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // Create 4 backup files + 1 unrelated file
        for i in 0..4 {
            let p = dir.join(format!("uninstall-20261215-00000{i}-App{i}.reg"));
            std::fs::write(&p, b"test").unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        let unrelated = dir.join("keep-me.txt");
        std::fs::write(&unrelated, b"user").unwrap();

        let removed = prune_registry_backups_in(&dir, 30, 2);
        assert_eq!(removed, 2);
        assert!(unrelated.exists());
        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("uninstall-"))
            .collect();
        assert_eq!(remaining.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
