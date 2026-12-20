//! Orphaned software leftovers detector with tiered confidence:
//! - `High`:
//!   1. VS Code / Cursor / Windsurf / Trae / Antigravity `workspaceStorage/<hash>` whose local
//!      `file://` target folder was deleted on an online Fixed NTFS volume (> 14d inactive).
//!      Strictly skips non-`file://` remote URIs (`vscode-remote://`, `wsl+`, `ssh-remote`, etc.).
//!   2. JetBrains IDE older `<Product><YYYY.M>` directories (> 30d inactive) when a newer
//!      version of the same product exists.
//! - `Review`:
//!   Heuristic unowned `AppData` / `ProgramData` directories (>= 50 MiB, subtree mtime > 60d,
//!   zero `.exe` files inside, not referenced by `ReparseGraph`, not matching `InstalledSoftwareIndex`).
//!
//! All cleanup actions are strictly routed through the 72-hour Quarantine Vault (never direct delete).

use chrono::{Duration, Utc};
use cleandisk_core::{default_db_path, effective_item_timestamp, list_volumes, ReparseGraph};
use cleandisk_rules::load_builtin_packs;
use cleandisk_safety::{
    detect_file_locks, snapshot_running_process_names, AppProtector, MutationLockGuard,
    ProtectionVerdict,
};
use cleandisk_vault::{quarantine_paths_with_mode, QuarantineReport, VaultMode, VaultStore};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

const MIB: u64 = 1024 * 1024;
const IDE_WORKSPACE_MIN_INACTIVE_DAYS: u64 = 14;
const JETBRAINS_MIN_INACTIVE_DAYS: u64 = 30;
const JETBRAINS_UNINSTALLED_MIN_INACTIVE_DAYS: u64 = 60;
const UPDATER_ORPHAN_MIN_INACTIVE_DAYS: u64 = 30;
const REVIEW_MIN_BYTES: u64 = 50 * MIB;
const REVIEW_MIN_INACTIVE_DAYS: u64 = 60;

const IDE_APPDATA_NAMES: &[(&str, &str)] = &[
    ("Code", "VS Code"),
    ("Code - Insiders", "VS Code Insiders"),
    ("Cursor", "Cursor"),
    ("Windsurf", "Windsurf"),
    ("Trae", "Trae"),
    ("Trae CN", "Trae CN"),
    ("Antigravity", "Antigravity"),
];

const EXEMPT_VENDOR_ROOTS: &[&str] = &[
    "microsoft",
    "windows",
    "packages",
    "connecteddevicesplatform",
    "comms",
    "d3dscache",
    "nvidia",
    "nvidia corporation",
    "amd",
    "ati",
    "intel",
    "google",
    "mozilla",
    "apple",
    "apple computer",
    "cleandisk",
    "temp",
    "tmp",
    "programs",
    "package cache",
    "crashdumps",
    "elevateddiagnostics",
    "publishers",
    "peerdistrepub",
    "dbg",
    "squirreltemp",
    "fontconfig",
    "virtualstore",
    "low",
    "cache",
    "iconcache",
    "usoshared",
    "usoprivate",
    "identities",
    "speech",
    "assembly",
    "cef",
    "webview2",
    "jetbrains",
    "tencent",
    "kingsoft",
    "larkshell",
    "dingtalk",
    "docker",
    "wsl",
    "code",
    "code - insiders",
    "cursor",
    "windsurf",
    "trae",
    "trae cn",
    "antigravity",
    "python",
    "pip",
    "uv",
    "pypoetry",
    "pdm",
    "hatch",
    "ruff",
    "mypy",
    "conda",
    "npm",
    "npm-cache",
    "yarn",
    "pnpm",
    "pnpm-cache",
    "bun",
    "deno",
    "esbuild",
    "turbo",
    "prisma",
    "cypress",
    "electron",
    "electron-builder",
    "ms-playwright",
    "ms-playwright-go",
    "ort.pyke.io",
    "go-build",
    "nuget",
    "dotnet",
    "vcpkg",
    "composer",
    "pub",
    "ccache",
    "sccache",
    "clangd",
    "coursier",
    "android",
    "chocolatey",
    "scoop",
    "winget",
    "sentry",
    "crashpad",
    "squirrel",
    "vulkan",
    "khronos",
    "git",
    "github",
    "ssh",
    "gnupg",
    "onedrive",
    "dropbox",
    "icloud",
    "realtek",
    "qualcomm",
    "broadcom",
    "lenovo",
    "dell",
    "hp",
    "hewlett-packard",
    "asus",
    "logitech",
    "adobe",
    "steam",
    "oracle",
    "java",
    "sun",
];

const NOISE_TOKENS: &[&str] = &[
    "app",
    "apps",
    "inc",
    "ltd",
    "llc",
    "corp",
    "corporation",
    "company",
    "software",
    "tech",
    "technology",
    "technologies",
    "studio",
    "studios",
    "labs",
    "client",
    "desktop",
    "windows",
    "update",
    "updater",
    "setup",
    "installer",
    "install",
    "version",
    "x64",
    "x86",
    "arm64",
    "bit",
    "the",
    "for",
    "and",
    "com",
    "org",
    "net",
    "local",
    "roaming",
    "appdata",
    "programdata",
    "data",
    "bin",
    "win",
    "win32",
    "win64",
    "program",
    "files",
    "common",
    "microsoft",
    "system",
    "service",
    "services",
    "helper",
    "runtime",
    "tool",
    "tools",
    "pro",
    "plus",
    "free",
    "home",
    "edition",
    "users",
    "user",
    "public",
    "default",
    "exe",
    "lnk",
    "dll",
    "msi",
    "uninstall",
    "unins000",
    "cache",
    "temp",
    "logs",
    "log",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrphanConfidence {
    High,
    Review,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanCandidate {
    pub id: String,
    /// `"ide_workspace" | "jetbrains_old_version" | "appdata_leftover"`
    pub kind: String,
    pub confidence: OrphanConfidence,
    pub path: String,
    pub app_or_project_name: String,
    pub missing_target: Option<String>,
    pub size_bytes: u64,
    pub file_count: u64,
    pub inactive_days: u64,
    pub reason_zh: String,
    pub reason_en: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanScanReport {
    pub duration_ms: u64,
    pub high_confidence_bytes: u64,
    pub review_bytes: u64,
    pub candidates: Vec<OrphanCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarantineOrphanItem {
    pub kind: String,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuarantineOrphansRequest {
    pub items: Vec<QuarantineOrphanItem>,
    pub track_mode: VaultMode,
    pub cross_vault_drive: Option<String>,
    pub cooling_hours: Option<i64>,
    pub dry_run: bool,
    pub expected_preflight: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum OrphanOutcome {
    Preview {
        preflight_token: String,
        eligible: usize,
        skipped: usize,
        bytes: u64,
    },
    Executed(QuarantineReport),
}

#[derive(Debug, Default)]
pub struct InstalledSoftwareIndex {
    tokens: HashSet<String>,
    compact_names: Vec<String>,
}

impl InstalledSoftwareIndex {
    fn add_text(&mut self, raw: &str) {
        for tok in extract_tokens(raw) {
            self.tokens.insert(tok);
        }
        let compact = compact_alnum(raw);
        if compact.len() >= 4 && !NOISE_TOKENS.contains(&compact.as_str()) {
            self.compact_names.push(compact);
        }
    }

    pub fn matches_dir_name(&self, name: &str) -> bool {
        let dir_tokens = extract_tokens(name);
        if dir_tokens.is_empty() {
            return true; // Too ambiguous/short to safely flag as orphan
        }
        for tok in &dir_tokens {
            if self.tokens.contains(tok) {
                return true;
            }
        }
        let compact = compact_alnum(name);
        if compact.len() >= 4 {
            for known in &self.compact_names {
                if known == &compact
                    || (known.len() >= 5 && compact.contains(known.as_str()))
                    || (compact.len() >= 5 && known.contains(compact.as_str()))
                {
                    return true;
                }
            }
        }
        false
    }

    pub fn build_from_system() -> Self {
        let mut idx = Self::default();

        // 1. Registry Uninstall keys (DisplayName, Publisher, InstallLocation, DisplayIcon, UninstallString)
        #[cfg(windows)]
        {
            collect_uninstall_registry_strings(&mut idx);
            collect_appx_package_names(&mut idx);
            collect_windows_service_paths(&mut idx);
        }

        // 2. Installed %LOCALAPPDATA%\Packages dir names
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            if let Ok(rd) = std::fs::read_dir(local.join("Packages")) {
                for e in rd.flatten() {
                    idx.add_text(&e.file_name().to_string_lossy());
                }
            }
        }

        // 3. Start Menu & Desktop `.lnk` shortcuts
        let shortcut_roots = [
            std::env::var_os("APPDATA")
                .map(|p| PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs")),
            std::env::var_os("PROGRAMDATA")
                .map(|p| PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs")),
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Desktop")),
            std::env::var_os("PUBLIC").map(|p| PathBuf::from(p).join("Desktop")),
        ];
        for root in shortcut_roots.into_iter().flatten() {
            collect_shortcut_tokens(&root, &mut idx, 0);
        }

        // 4. Existing level-1 & level-2 directory names in Program Files / Programs across all online Fixed drives
        let mut prog_roots: Vec<PathBuf> = [
            std::env::var_os("PROGRAMFILES").map(PathBuf::from),
            std::env::var_os("PROGRAMFILES(X86)").map(PathBuf::from),
            std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Programs")),
            std::env::var_os("LOCALAPPDATA").map(|p| {
                PathBuf::from(p)
                    .join("JetBrains")
                    .join("Toolbox")
                    .join("apps")
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        for drv in online_fixed_ntfs_drives() {
            for sub in ["Program Files", "Program Files (x86)"] {
                let candidate = PathBuf::from(format!("{drv}\\{sub}"));
                if candidate.is_dir()
                    && !prog_roots.iter().any(|existing| {
                        existing
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&candidate.to_string_lossy())
                    })
                {
                    prog_roots.push(candidate);
                }
            }
        }
        for root in prog_roots {
            if let Ok(rd1) = std::fs::read_dir(&root) {
                for e1 in rd1.flatten() {
                    if !e1.file_type().is_ok_and(|ft| ft.is_dir()) {
                        continue;
                    }
                    idx.add_text(&e1.file_name().to_string_lossy());
                    if let Ok(rd2) = std::fs::read_dir(e1.path()) {
                        for e2 in rd2.flatten().take(64) {
                            if e2.file_type().is_ok_and(|ft| ft.is_dir()) {
                                idx.add_text(&e2.file_name().to_string_lossy());
                            }
                        }
                    }
                }
            }
        }

        // 5. Running process executable names
        for proc_name in snapshot_running_process_names() {
            let stem = proc_name.strip_suffix(".exe").unwrap_or(&proc_name);
            idx.add_text(stem);
        }

        idx.compact_names.sort();
        idx.compact_names.dedup();
        idx
    }
}

fn compact_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn extract_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |buf: &mut String, out: &mut Vec<String>| {
        if buf.len() >= 3 {
            let low = buf.to_ascii_lowercase();
            if !NOISE_TOKENS.contains(&low.as_str()) && !low.chars().all(|c| c.is_ascii_digit()) {
                out.push(low);
            }
        }
        buf.clear();
    };
    let mut prev_lower = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            // Split camelCase boundaries (e.g. "MyAwesomeApp" -> "my", "awesome", "app")
            if ch.is_ascii_uppercase() && prev_lower && cur.len() >= 3 {
                flush(&mut cur, &mut out);
            }
            prev_lower = ch.is_ascii_lowercase();
            cur.push(ch);
        } else {
            flush(&mut cur, &mut out);
            prev_lower = false;
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn collect_shortcut_tokens(dir: &Path, idx: &mut InstalledSoftwareIndex, depth: u32) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten().take(256) {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            idx.add_text(&entry.file_name().to_string_lossy());
            collect_shortcut_tokens(&p, idx, depth + 1);
        } else if ft.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                idx.add_text(stem);
            }
            // Lightweight scan of printable ASCII paths inside small .lnk files (<= 32 KiB)
            if let Ok(bytes) = std::fs::read(&p) {
                if bytes.len() <= 32 * 1024 {
                    for s in extract_ascii_path_runs(&bytes) {
                        idx.add_text(&s);
                    }
                }
            }
        }
    }
}

fn extract_ascii_path_runs(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) {
            cur.push(b);
        } else {
            if cur.len() >= 8 {
                if let Ok(s) = std::str::from_utf8(&cur) {
                    if s.contains(":\\") || s.to_ascii_lowercase().contains(".exe") {
                        out.push(s.to_string());
                    }
                }
            }
            cur.clear();
        }
    }
    out
}

#[cfg(windows)]
fn query_reg_string(hkey: windows::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegQueryValueExW, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut ty = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 2048];
    let mut len = buf.len() as u32;
    if unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    }
    .is_err()
        || (ty != REG_SZ && ty != REG_EXPAND_SZ)
        || len < 2
    {
        return None;
    }
    let u16s: Vec<u16> = buf[..len as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
    Some(String::from_utf16_lossy(&u16s[..end]))
}

#[cfg(windows)]
fn collect_uninstall_registry_strings(idx: &mut InstalledSoftwareIndex) {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ,
    };
    let roots = [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];
    for (hive, sub) in roots {
        let wide: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
            continue;
        }
        let mut i = 0u32;
        let mut buf = [0u16; 256];
        loop {
            let mut len = buf.len() as u32;
            if unsafe {
                RegEnumKeyExW(
                    hkey,
                    i,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            }
            .is_err()
            {
                break;
            }
            i += 1;
            let key_name = String::from_utf16_lossy(&buf[..len as usize]);
            if !key_name.starts_with('{') {
                idx.add_text(&key_name);
            }
            let mut sh = HKEY::default();
            if unsafe { RegOpenKeyExW(hkey, PCWSTR(buf.as_ptr()), 0, KEY_READ, &mut sh) }.is_ok() {
                for val in [
                    "DisplayName",
                    "Publisher",
                    "InstallLocation",
                    "DisplayIcon",
                    "UninstallString",
                ] {
                    if let Some(s) = query_reg_string(sh, val) {
                        idx.add_text(&s);
                    }
                }
                unsafe {
                    let _ = RegCloseKey(sh);
                }
            }
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
    }
}

#[cfg(windows)]
fn collect_appx_package_names(idx: &mut InstalledSoftwareIndex) {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ,
    };
    let paths = [
        (
            HKEY_CURRENT_USER,
            r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Applications",
        ),
    ];
    for (hive, sub) in paths {
        let wide: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
            continue;
        }
        let mut i = 0u32;
        let mut buf = [0u16; 256];
        loop {
            let mut len = buf.len() as u32;
            if unsafe {
                RegEnumKeyExW(
                    hkey,
                    i,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            }
            .is_err()
            {
                break;
            }
            i += 1;
            idx.add_text(&String::from_utf16_lossy(&buf[..len as usize]));
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
    }
}

#[cfg(windows)]
fn collect_windows_service_paths(idx: &mut InstalledSoftwareIndex) {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    };
    let wide: Vec<u16> = r"SYSTEM\CurrentControlSet\Services"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(wide.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    }
    .is_err()
    {
        return;
    }
    let mut i = 0u32;
    let mut buf = [0u16; 256];
    loop {
        let mut len = buf.len() as u32;
        if unsafe {
            RegEnumKeyExW(
                hkey,
                i,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        }
        .is_err()
        {
            break;
        }
        i += 1;
        idx.add_text(&String::from_utf16_lossy(&buf[..len as usize]));
        let mut sh = HKEY::default();
        if unsafe { RegOpenKeyExW(hkey, PCWSTR(buf.as_ptr()), 0, KEY_READ, &mut sh) }.is_ok() {
            if let Some(img) = query_reg_string(sh, "ImagePath") {
                idx.add_text(&img);
            }
            unsafe {
                let _ = RegCloseKey(sh);
            }
        }
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes a VS Code `workspace.json` URI into a local Windows path **only** when the scheme
/// is strictly `file://`. Remote schemes (`vscode-remote://`, `wsl+`, `ssh-remote`, `vscode-vfs://`,
/// `dev-container`, etc.) MUST return `None` so remote workspaces are never flagged as orphans.
pub fn decode_local_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.len() < 8 || !trimmed[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let after_scheme = &trimmed[7..];
    // Reject UNC network paths (`file://server/share/...`) so offline shares aren't flagged.
    if !after_scheme.starts_with('/') {
        return None;
    }
    let decoded = percent_decode_utf8(after_scheme);
    let stripped = decoded.trim_start_matches('/');
    let b = stripped.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return None;
    }
    let drive = (b[0] as char).to_ascii_uppercase();
    let rest = stripped[2..].replace('/', "\\");
    let full = if rest.is_empty() {
        format!("{drive}:\\")
    } else if rest.starts_with('\\') {
        format!("{drive}:{rest}")
    } else {
        format!("{drive}:\\{rest}")
    };
    Some(full)
}

fn drive_letter_upper(path: &str) -> Option<String> {
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(format!("{}:", (b[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

fn online_fixed_ntfs_drives() -> HashSet<String> {
    list_volumes()
        .into_iter()
        .filter(|v| {
            v.drive_type.eq_ignore_ascii_case("Fixed") && v.filesystem.eq_ignore_ascii_case("NTFS")
        })
        .filter_map(|v| drive_letter_upper(&v.root))
        .collect()
}

/// Parses a JetBrains directory name like `PyCharm2025.1` -> `("PyCharm", 2025, 1)`.
pub fn parse_jetbrains_version_dir(name: &str) -> Option<(String, u32, u32)> {
    let re = Regex::new(r"^([A-Za-z][A-Za-z0-9_-]*?)(20\d{2})\.(\d+)$").ok()?;
    let caps = re.captures(name.trim())?;
    let product = caps.get(1)?.as_str().to_string();
    let year: u32 = caps.get(2)?.as_str().parse().ok()?;
    let minor: u32 = caps.get(3)?.as_str().parse().ok()?;
    Some((product, year, minor))
}

struct SubtreeStats {
    bytes: u64,
    files: u64,
    latest_ts: Option<SystemTime>,
    has_exe: bool,
    has_reparse: bool,
}

fn is_reparse(md: &std::fs::Metadata) -> bool {
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (md.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    false
}

fn is_cloud_placeholder(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (md.file_attributes() & 0x0040_1000) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = md;
        false
    }
}

/// Non-hydrating subtree walk computing size, file count, latest modification timestamp,
/// `.exe` presence, and nested reparse-point presence.
fn inspect_subtree(root: &Path, max_depth: u32, stop_on_exe: bool) -> Option<SubtreeStats> {
    let root_md = std::fs::symlink_metadata(root).ok()?;
    if !root_md.is_dir() || is_reparse(&root_md) {
        return None;
    }
    let mut stats = SubtreeStats {
        bytes: 0,
        files: 0,
        latest_ts: root_md.modified().ok(),
        has_exe: false,
        has_reparse: false,
    };
    let mut stack = vec![(root.to_path_buf(), 0u32)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > max_depth {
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
            if is_reparse(&md) {
                stats.has_reparse = true;
                continue;
            }
            if md.is_dir() {
                stack.push((p, depth + 1));
            } else if md.is_file() {
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                {
                    stats.has_exe = true;
                    if stop_on_exe {
                        return Some(stats);
                    }
                }
                if is_cloud_placeholder(&md) {
                    continue;
                }
                stats.bytes = stats.bytes.saturating_add(md.len());
                stats.files = stats.files.saturating_add(1);
                if let Some(ts) = effective_item_timestamp(&md, None) {
                    stats.latest_ts = Some(match stats.latest_ts {
                        Some(prev) => prev.max(ts),
                        None => ts,
                    });
                }
            }
        }
    }
    Some(stats)
}

fn days_since(ts: Option<SystemTime>, now: SystemTime) -> u64 {
    let Some(t) = ts else {
        return 0;
    };
    now.duration_since(t)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
}

/// Scans a single IDE `workspaceStorage` directory for High-confidence deleted-folder orphans.
fn scan_ide_workspace_storage_dir(
    ws_root: &Path,
    ide_label: &str,
    online_ntfs: &HashSet<String>,
    reparse_graph: &ReparseGraph,
    now: SystemTime,
    min_inactive_days: u64,
    out: &mut Vec<OrphanCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(ws_root) else {
        return;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let dir_str = dir.to_string_lossy().to_string();
        if reparse_graph.is_live_referenced(&dir_str) {
            continue;
        }
        let ws_json = dir.join("workspace.json");
        let Ok(raw) = std::fs::read_to_string(&ws_json) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let uri_opt = val
            .get("folder")
            .or_else(|| val.get("workspace"))
            .and_then(|v| v.as_str());
        let Some(uri) = uri_opt else {
            continue;
        };
        let Some(local_target) = decode_local_file_uri(uri) else {
            // Remote workspace (vscode-remote://, wsl+, ssh-remote, etc.) -> strictly skip!
            continue;
        };
        let Some(drv) = drive_letter_upper(&local_target) else {
            continue;
        };
        if !online_ntfs.contains(&drv) {
            // Drive is offline or removable (e.g. unplugged USB disk) -> never misclassify!
            continue;
        }
        if Path::new(&local_target).exists() {
            continue;
        }
        let Some(stats) = inspect_subtree(&dir, 6, false) else {
            continue;
        };
        if stats.has_reparse || stats.bytes == 0 {
            continue;
        }
        let inactive_days = days_since(stats.latest_ts, now);
        if inactive_days <= min_inactive_days {
            continue;
        }
        let folder_name = Path::new(&local_target)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| local_target.clone());
        let hash_name = entry.file_name().to_string_lossy().to_string();
        out.push(OrphanCandidate {
            id: format!("ws:{ide_label}:{hash_name}"),
            kind: "ide_workspace".into(),
            confidence: OrphanConfidence::High,
            path: dir_str,
            app_or_project_name: format!("{ide_label} · {folder_name}"),
            missing_target: Some(local_target.clone()),
            size_bytes: stats.bytes,
            file_count: stats.files,
            inactive_days,
            reason_zh: format!(
                "原项目路径已不存在（{local_target}），工作区状态已闲置 {inactive_days} 天"
            ),
            reason_en: format!(
                "Original workspace folder no longer exists ({local_target}); inactive for {inactive_days}d"
            ),
        });
    }
}

/// Scans JetBrains `Local` and `Roaming` roots for:
/// 1. Obsolete `<Product><YYYY.M>` directories (> `min_inactive_days`) when a newer version exists.
/// 2. Standalone `<Product><YYYY.M>` directories (> `JETBRAINS_UNINSTALLED_MIN_INACTIVE_DAYS`)
///    whose JetBrains product is no longer present in `InstalledSoftwareIndex`.
fn scan_jetbrains_roots(
    jb_roots: &[(&str, PathBuf)],
    index: Option<&InstalledSoftwareIndex>,
    reparse_graph: &ReparseGraph,
    now: SystemTime,
    min_inactive_days: u64,
    out: &mut Vec<OrphanCandidate>,
) {
    struct JbEntry {
        scope: &'static str,
        product_display: String,
        product_key: String,
        version: (u32, u32),
        dir_name: String,
        path: PathBuf,
    }

    let mut all_entries: Vec<JbEntry> = Vec::new();
    let mut max_ver_by_product: HashMap<String, (u32, u32)> = HashMap::new();

    for &(scope, ref root) in jb_roots {
        let scope_static: &'static str = if scope == "local" { "local" } else { "roaming" };
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in rd.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().to_string();
            let Some((product, year, minor)) = parse_jetbrains_version_dir(&dir_name) else {
                continue;
            };
            let key = product.to_ascii_lowercase();
            let ver = (year, minor);
            max_ver_by_product
                .entry(key.clone())
                .and_modify(|cur| {
                    if ver > *cur {
                        *cur = ver;
                    }
                })
                .or_insert(ver);
            all_entries.push(JbEntry {
                scope: scope_static,
                product_display: product,
                product_key: key,
                version: ver,
                dir_name,
                path: entry.path(),
            });
        }
    }

    for item in all_entries {
        let Some(&latest) = max_ver_by_product.get(&item.product_key) else {
            continue;
        };
        let has_newer = item.version < latest;
        let product_uninstalled =
            !has_newer && index.is_some_and(|idx| !idx.matches_dir_name(&item.product_display));
        if !has_newer && !product_uninstalled {
            continue;
        }
        let path_str = item.path.to_string_lossy().to_string();
        if reparse_graph.is_live_referenced(&path_str) {
            continue;
        }
        let Some(stats) = inspect_subtree(&item.path, 8, false) else {
            continue;
        };
        if stats.has_reparse || stats.bytes == 0 {
            continue;
        }
        let inactive_days = days_since(stats.latest_ts, now);
        let required_days = if has_newer {
            min_inactive_days
        } else {
            JETBRAINS_UNINSTALLED_MIN_INACTIVE_DAYS
        };
        if inactive_days <= required_days {
            continue;
        }
        let scope_zh = if item.scope == "local" {
            "缓存/索引"
        } else {
            "旧版配置"
        };
        let scope_en = if item.scope == "local" {
            "cache/index"
        } else {
            "old config"
        };
        let (reason_zh, reason_en) = if has_newer {
            (
                format!(
                    "已存在更新版本 {} {}.{}，此旧版{scope_zh}目录已闲置 {inactive_days} 天",
                    item.product_display, latest.0, latest.1
                ),
                format!(
                    "Newer {} {}.{} detected; obsolete {scope_en} inactive for {inactive_days}d",
                    item.product_display, latest.0, latest.1
                ),
            )
        } else {
            (
                format!(
                    "未检测到已安装的 {}，此历史{scope_zh}目录已闲置 {inactive_days} 天",
                    item.product_display
                ),
                format!(
                    "{} is not installed; leftover {scope_en} inactive for {inactive_days}d",
                    item.product_display
                ),
            )
        };
        out.push(OrphanCandidate {
            id: format!("jb:{}:{}", item.scope, item.dir_name),
            kind: "jetbrains_old_version".into(),
            confidence: OrphanConfidence::High,
            path: path_str,
            app_or_project_name: format!("JetBrains {}", item.dir_name),
            missing_target: None,
            size_bytes: stats.bytes,
            file_count: stats.files,
            inactive_days,
            reason_zh,
            reason_en,
        });
    }
}

/// Scans `%LOCALAPPDATA%\*-updater` directories left behind by uninstalled Electron/desktop apps.
fn scan_orphaned_updaters(
    local_appdata: &Path,
    index: &InstalledSoftwareIndex,
    protector: &AppProtector,
    reparse_graph: &ReparseGraph,
    now: SystemTime,
    min_inactive_days: u64,
    out: &mut Vec<OrphanCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(local_appdata) else {
        return;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let name_lower = name.to_ascii_lowercase();
        let Some(base_stem) = name_lower.strip_suffix("-updater") else {
            continue;
        };
        if base_stem.len() < 3
            || EXEMPT_VENDOR_ROOTS.contains(&base_stem)
            || index.matches_dir_name(base_stem)
        {
            continue;
        }
        let path_str = dir.to_string_lossy().to_string();
        if reparse_graph.is_live_referenced(&path_str)
            || matches!(
                protector.check_path(&path_str),
                ProtectionVerdict::Blocked { .. }
            )
        {
            continue;
        }
        let Some(stats) = inspect_subtree(&dir, 4, false) else {
            continue;
        };
        if stats.has_reparse || stats.bytes == 0 {
            continue;
        }
        let inactive_days = days_since(stats.latest_ts, now);
        if inactive_days <= min_inactive_days {
            continue;
        }
        out.push(OrphanCandidate {
            id: format!("updater:{name_lower}"),
            kind: "orphaned_updater".into(),
            confidence: OrphanConfidence::High,
            path: path_str,
            app_or_project_name: name,
            missing_target: None,
            size_bytes: stats.bytes,
            file_count: stats.files,
            inactive_days,
            reason_zh: format!(
                "宿主软件「{base_stem}」未安装，此自动更新残留目录已闲置 {inactive_days} 天"
            ),
            reason_en: format!(
                "Parent app '{base_stem}' is not installed; updater leftovers inactive for {inactive_days}d"
            ),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_unowned_appdata_dir(
    base_dir: &Path,
    scope_label: &str,
    index: &InstalledSoftwareIndex,
    protector: &AppProtector,
    reparse_graph: &ReparseGraph,
    now: SystemTime,
    min_bytes: u64,
    min_inactive_days: u64,
    out: &mut Vec<OrphanCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(base_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let name_lower = name.to_ascii_lowercase();
        if name.starts_with('.')
            || name.starts_with('{')
            || name_lower.starts_with("regid.")
            || EXEMPT_VENDOR_ROOTS.contains(&name_lower.as_str())
        {
            continue;
        }
        let path_str = dir.to_string_lossy().to_string();
        if reparse_graph.is_live_referenced(&path_str)
            || matches!(
                protector.check_path(&path_str),
                ProtectionVerdict::Blocked { .. }
            )
        {
            continue;
        }
        if index.matches_dir_name(&name) {
            continue;
        }
        let Some(stats) = inspect_subtree(&dir, 10, true) else {
            continue;
        };
        if stats.has_exe || stats.has_reparse || stats.bytes < min_bytes {
            continue;
        }
        let inactive_days = days_since(stats.latest_ts, now);
        if inactive_days <= min_inactive_days {
            continue;
        }
        out.push(OrphanCandidate {
            id: format!("orphan:{scope_label}:{name_lower}"),
            kind: "appdata_leftover".into(),
            confidence: OrphanConfidence::Review,
            path: path_str,
            app_or_project_name: name.clone(),
            missing_target: None,
            size_bytes: stats.bytes,
            file_count: stats.files,
            inactive_days,
            reason_zh: format!(
                "{scope_label} 下未匹配到已安装软件/快捷方式/服务，不含 .exe，已闲置 {inactive_days} 天（请人工复核）"
            ),
            reason_en: format!(
                "Unmatched in {scope_label} (no installed app/shortcut/service), no .exe inside, inactive {inactive_days}d (review)"
            ),
        });
    }
}

/// Scans for orphaned leftovers across High-confidence IDE/JetBrains detectors and
/// (optionally) Review-tier heuristic `AppData` / `ProgramData` directories.
pub fn scan_orphaned_leftovers(
    reparse_graph: &ReparseGraph,
    include_review: bool,
) -> OrphanScanReport {
    let started = Instant::now();
    let now = SystemTime::now();
    let mut candidates = Vec::new();

    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let locallow_appdata =
        std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("AppData").join("LocalLow"));
    let programdata = std::env::var_os("PROGRAMDATA").map(PathBuf::from);

    let index = InstalledSoftwareIndex::build_from_system();
    let packs = load_builtin_packs().unwrap_or_default();
    let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&prot_cfg, true);

    // 1. High confidence: IDE workspaceStorage orphans
    let online_ntfs = online_fixed_ntfs_drives();
    if let Some(ref ad) = appdata {
        for &(folder, label) in IDE_APPDATA_NAMES {
            let ws_root = ad.join(folder).join("User").join("workspaceStorage");
            if ws_root.is_dir() {
                scan_ide_workspace_storage_dir(
                    &ws_root,
                    label,
                    &online_ntfs,
                    reparse_graph,
                    now,
                    IDE_WORKSPACE_MIN_INACTIVE_DAYS,
                    &mut candidates,
                );
            }
        }
    }

    // 2. High confidence: JetBrains obsolete or uninstalled product version directories
    let mut jb_roots = Vec::new();
    if let Some(ref la) = local_appdata {
        let p = la.join("JetBrains");
        if p.is_dir() {
            jb_roots.push(("local", p));
        }
    }
    if let Some(ref ad) = appdata {
        let p = ad.join("JetBrains");
        if p.is_dir() {
            jb_roots.push(("roaming", p));
        }
    }
    if !jb_roots.is_empty() {
        scan_jetbrains_roots(
            &jb_roots,
            Some(&index),
            reparse_graph,
            now,
            JETBRAINS_MIN_INACTIVE_DAYS,
            &mut candidates,
        );
    }

    // 3. High confidence: uninstalled Electron/desktop *-updater leftover directories
    if let Some(ref la) = local_appdata {
        scan_orphaned_updaters(
            la,
            &index,
            &protector,
            reparse_graph,
            now,
            UPDATER_ORPHAN_MIN_INACTIVE_DAYS,
            &mut candidates,
        );
    }

    // 4. Review tier: heuristic unowned AppData (Roaming / Local / LocalLow) & ProgramData directories
    if include_review {
        if let Some(ref ad) = appdata {
            scan_unowned_appdata_dir(
                ad,
                "AppData\\Roaming",
                &index,
                &protector,
                reparse_graph,
                now,
                REVIEW_MIN_BYTES,
                REVIEW_MIN_INACTIVE_DAYS,
                &mut candidates,
            );
        }
        if let Some(ref la) = local_appdata {
            scan_unowned_appdata_dir(
                la,
                "AppData\\Local",
                &index,
                &protector,
                reparse_graph,
                now,
                REVIEW_MIN_BYTES,
                REVIEW_MIN_INACTIVE_DAYS,
                &mut candidates,
            );
        }
        if let Some(ref ll) = locallow_appdata {
            if ll.is_dir() {
                scan_unowned_appdata_dir(
                    ll,
                    "AppData\\LocalLow",
                    &index,
                    &protector,
                    reparse_graph,
                    now,
                    REVIEW_MIN_BYTES,
                    REVIEW_MIN_INACTIVE_DAYS,
                    &mut candidates,
                );
            }
        }
        if let Some(ref pd) = programdata {
            scan_unowned_appdata_dir(
                pd,
                "ProgramData",
                &index,
                &protector,
                reparse_graph,
                now,
                REVIEW_MIN_BYTES,
                REVIEW_MIN_INACTIVE_DAYS,
                &mut candidates,
            );
        }
    }

    candidates.sort_by(|a, b| {
        let rank = |c: OrphanConfidence| match c {
            OrphanConfidence::High => 0u8,
            OrphanConfidence::Review => 1u8,
        };
        rank(a.confidence)
            .cmp(&rank(b.confidence))
            .then_with(|| b.size_bytes.cmp(&a.size_bytes))
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut seen_paths = HashSet::new();
    candidates.retain(|c| {
        seen_paths.insert(
            c.path
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase(),
        )
    });

    let high_confidence_bytes = candidates
        .iter()
        .filter(|c| c.confidence == OrphanConfidence::High)
        .map(|c| c.size_bytes)
        .sum();
    let review_bytes = candidates
        .iter()
        .filter(|c| c.confidence == OrphanConfidence::Review)
        .map(|c| c.size_bytes)
        .sum();

    OrphanScanReport {
        duration_ms: started.elapsed().as_millis() as u64,
        high_confidence_bytes,
        review_bytes,
        candidates,
    }
}

/// Strictly moves selected orphan directories into the **>= 72-hour Quarantine Vault**
/// (never direct delete!). Re-verifies every candidate right before moving (TOCTOU guard),
/// checks `ReparseGraph` and Windows Restart Manager locks.
pub fn quarantine_orphan_candidates(
    request: &QuarantineOrphansRequest,
    reparse_graph: &ReparseGraph,
    db_path_override: Option<&Path>,
    vault_base_override: Option<&Path>,
) -> Result<OrphanOutcome, String> {
    let items = &request.items;
    let track_mode = request.track_mode;
    let cross_vault_drive = request.cross_vault_drive.as_deref();
    if items.is_empty() {
        return Err("请至少勾选一个残留目录".into());
    }
    if matches!(
        track_mode,
        VaultMode::RecycleBin | VaultMode::PermanentDelete
    ) {
        return Err("软件残留清理必须移入 72 小时隔离区以保留还原能力".into());
    }

    let _mutex_guard = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
        .map_err(|e| format!("无法获取操作互斥锁: {e}"))?;
    let db_path = db_path_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_db_path);
    let retained = crate::retained::RetainedPaths::load(&db_path)?;

    let packs = load_builtin_packs().map_err(|e| e.to_string())?;
    let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&prot_cfg, true);
    let online_ntfs = online_fixed_ntfs_drives();
    let now = SystemTime::now();

    let mut verified_targets: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut skipped_reasons: Vec<String> = Vec::new();

    for item in items {
        let p = PathBuf::from(&item.path);
        if retained.overlaps(&p) {
            skipped_reasons.push(format!("包含始终保留的路径，已跳过: {}", item.path));
            continue;
        }
        if !p.is_absolute() || !p.is_dir() {
            skipped_reasons.push(format!("目录不存在或路径无效: {}", item.path));
            continue;
        }
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            skipped_reasons.push(format!("无法读取目录属性: {}", item.path));
            continue;
        };
        if is_reparse(&md) || reparse_graph.is_live_referenced(&item.path) {
            skipped_reasons.push(format!("受目录联接保护已跳过: {}", item.path));
            continue;
        }

        // For `ide_workspace`, re-verify workspace.json directly (since `<hash>` legitimately holds
        // its own orphaned `state.vscdb`, while `globalStorage` stays 100% forbidden).
        let rule_id = match item.kind.as_str() {
            "ide_workspace" => {
                let lower = item.path.replace('/', "\\").to_ascii_lowercase();
                if lower.contains("\\globalstorage")
                    || !lower.contains("\\user\\workspacestorage\\")
                {
                    skipped_reasons.push(format!("非法工作区路径已拦截: {}", item.path));
                    continue;
                }
                let ws_json = p.join("workspace.json");
                let valid = std::fs::read_to_string(&ws_json)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .and_then(|v| {
                        v.get("folder")
                            .or_else(|| v.get("workspace"))
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                    })
                    .and_then(|uri| decode_local_file_uri(&uri))
                    .is_some_and(|target| {
                        drive_letter_upper(&target).is_some_and(|d| online_ntfs.contains(&d))
                            && !Path::new(&target).exists()
                    });
                if !valid {
                    skipped_reasons
                        .push(format!("工作区目标已恢复或为远程路径，跳过: {}", item.path));
                    continue;
                }
                "orphan.ide_workspace".to_string()
            }
            "jetbrains_old_version" => {
                if matches!(
                    protector.check_path(&item.path),
                    ProtectionVerdict::Blocked { .. }
                ) {
                    skipped_reasons.push(format!("命中安全保护规则: {}", item.path));
                    continue;
                }
                let lower = item.path.replace('/', "\\").to_ascii_lowercase();
                if !lower.contains("\\jetbrains\\") {
                    skipped_reasons.push(format!("非 JetBrains 目录已拦截: {}", item.path));
                    continue;
                }
                "orphan.jetbrains_old_version".to_string()
            }
            "orphaned_updater" => {
                if matches!(
                    protector.check_path(&item.path),
                    ProtectionVerdict::Blocked { .. }
                ) {
                    skipped_reasons.push(format!("命中安全保护规则: {}", item.path));
                    continue;
                }
                let lower = item.path.replace('/', "\\").to_ascii_lowercase();
                if !lower.contains("\\appdata\\local\\") || !lower.ends_with("-updater") {
                    skipped_reasons.push(format!("非更新残留目录已拦截: {}", item.path));
                    continue;
                }
                "orphan.updater".to_string()
            }
            "appdata_leftover" => {
                if matches!(
                    protector.check_path(&item.path),
                    ProtectionVerdict::Blocked { .. }
                ) {
                    skipped_reasons.push(format!("命中安全保护规则: {}", item.path));
                    continue;
                }
                let lower = item.path.replace('/', "\\").to_ascii_lowercase();
                let allowed_scope = lower.contains("\\appdata\\roaming\\")
                    || lower.contains("\\appdata\\local\\")
                    || lower.contains("\\appdata\\locallow\\")
                    || lower.contains("\\programdata\\");
                if !allowed_scope {
                    skipped_reasons.push(format!(
                        "仅允许隔离 AppData/ProgramData 残留: {}",
                        item.path
                    ));
                    continue;
                }
                "orphan.appdata_leftover".to_string()
            }
            other => {
                skipped_reasons.push(format!("未知残留类型 {other}: {}", item.path));
                continue;
            }
        };

        let Some(stats) = inspect_subtree(&p, 10, item.kind == "appdata_leftover") else {
            skipped_reasons.push(format!("无法遍历目录: {}", item.path));
            continue;
        };
        if stats.has_reparse {
            skipped_reasons.push(format!("目录内含嵌套重解析点已跳过: {}", item.path));
            continue;
        }
        if item.kind == "appdata_leftover" && stats.has_exe {
            skipped_reasons.push(format!(
                "目录内发现 .exe 可执行文件，疑似便携软件已跳过: {}",
                item.path
            ));
            continue;
        }
        let min_days = match item.kind.as_str() {
            "ide_workspace" => IDE_WORKSPACE_MIN_INACTIVE_DAYS,
            "jetbrains_old_version" => JETBRAINS_MIN_INACTIVE_DAYS,
            "orphaned_updater" => UPDATER_ORPHAN_MIN_INACTIVE_DAYS,
            _ => REVIEW_MIN_INACTIVE_DAYS,
        };
        let cutoff = SystemTime::from(Utc::now() - Duration::days(min_days as i64));
        if stats.latest_ts.is_none_or(|ts| ts >= cutoff)
            && days_since(stats.latest_ts, now) <= min_days
        {
            skipped_reasons.push(format!("目录近期发生过写入已跳过: {}", item.path));
            continue;
        }

        // Sample up to 32 files for Restart Manager lock detection (never force-kill!)
        let mut samples = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&p) {
            for e in rd.flatten() {
                if samples.len() >= 32 {
                    break;
                }
                if e.file_type().is_ok_and(|ft| ft.is_file()) {
                    samples.push(e.path());
                }
            }
        }
        let sample_refs: Vec<&Path> = samples.iter().map(|s| s.as_path()).collect();
        let locks = detect_file_locks(&sample_refs);
        if !locks.is_empty() {
            let names: Vec<String> = locks.iter().map(|l| l.app_name.clone()).collect();
            skipped_reasons.push(format!(
                "文件被占用（{}），已跳过: {}",
                names.join(", "),
                item.path
            ));
            continue;
        }

        verified_targets.push((rule_id, p, stats.bytes));
    }

    if verified_targets.is_empty() {
        return Err(if skipped_reasons.is_empty() {
            "没有符合安全条件的残留目录可隔离".into()
        } else {
            skipped_reasons.join("；")
        });
    }

    let primary_drive = verified_targets
        .first()
        .and_then(|(_, p, _)| cleandisk_core::volume::normalize_drive_root(&p.to_string_lossy()))
        .unwrap_or_else(|| "C:\\".to_string());

    let vault_base = if let Some(ov) = vault_base_override {
        ov.to_path_buf()
    } else if track_mode == VaultMode::CrossVolume {
        let target_drv = cross_vault_drive
            .and_then(cleandisk_core::volume::normalize_drive_root)
            .ok_or_else(|| "跨盘隔离需要指定有效的目标盘符（例如 D:\\）".to_string())?;
        if verified_targets.iter().any(|(_, p, _)| {
            cleandisk_core::volume::normalize_drive_root(&p.to_string_lossy())
                .is_some_and(|d| d.eq_ignore_ascii_case(&target_drv))
        }) {
            return Err("跨盘隔离目标盘符不能与待隔离目录所在盘相同".into());
        }
        PathBuf::from(target_drv).join(".CleanDiskVault")
    } else {
        PathBuf::from(&primary_drive).join(".CleanDiskVault")
    };

    // Enforce minimum 72-hour cooling lock for all orphan leftover quarantines.
    let enforced_cooling = request.cooling_hours.unwrap_or(72).max(72);
    let destination_id =
        crate::executor::leftover_destination(track_mode, cross_vault_drive, &verified_targets)?;
    if let Some(preflight_token) = crate::executor::check_preflight(
        request.dry_run,
        request.expected_preflight.as_deref(),
        (
            "orphans",
            items,
            track_mode,
            &vault_base,
            destination_id,
            enforced_cooling,
        ),
        &verified_targets,
        &std::sync::atomic::AtomicBool::new(false),
    )? {
        return Ok(OrphanOutcome::Preview {
            preflight_token,
            eligible: verified_targets.len(),
            skipped: skipped_reasons.len(),
            bytes: verified_targets.iter().map(|(_, _, bytes)| *bytes).sum(),
        });
    }
    let session_id = format!("cd-orphan-{}", Utc::now().format("%Y%m%d-%H%M%S"));
    let plan_hash = cleandisk_safety::compute_approval_hash(&format!(
        "{session_id}|{}",
        verified_targets.len()
    ));

    let store = VaultStore::open(&db_path).map_err(|e| e.to_string())?;
    let mut rep = quarantine_paths_with_mode(
        &store,
        &session_id,
        &plan_hash,
        track_mode,
        &vault_base,
        enforced_cooling,
        &verified_targets,
    )
    .map_err(|e| e.to_string())?;
    rep.skipped_items += skipped_reasons.len();
    rep.skipped_reasons.extend(skipped_reasons);
    Ok(OrphanOutcome::Executed(rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn backdate_file(path: &Path, days_ago: i64) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{FILETIME, HANDLE};
        use windows::Win32::Storage::FileSystem::SetFileTime;

        let target = Utc::now() - Duration::days(days_ago);
        // Windows FILETIME: 100-ns intervals since 1601-01-01
        let unix_secs = target.timestamp();
        let ft_val = ((unix_secs + 11_644_473_600) as u64) * 10_000_000;
        let ft = FILETIME {
            dwLowDateTime: (ft_val & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ft_val >> 32) as u32,
        };
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        unsafe {
            SetFileTime(HANDLE(f.as_raw_handle()), Some(&ft), Some(&ft), Some(&ft)).unwrap();
        }
    }

    #[cfg(windows)]
    fn backdate_dir(path: &Path, days_ago: i64) {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{FILETIME, HANDLE};
        use windows::Win32::Storage::FileSystem::{SetFileTime, FILE_FLAG_BACKUP_SEMANTICS};

        let target = Utc::now() - Duration::days(days_ago);
        let ft_val = ((target.timestamp() + 11_644_473_600) as u64) * 10_000_000;
        let ft = FILETIME {
            dwLowDateTime: (ft_val & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ft_val >> 32) as u32,
        };
        let f = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
            .unwrap();
        unsafe {
            SetFileTime(HANDLE(f.as_raw_handle()), Some(&ft), Some(&ft), Some(&ft)).unwrap();
        }
    }

    #[test]
    fn decodes_local_file_uris_and_skips_remote_schemes() {
        assert_eq!(
            decode_local_file_uri("file:///d%3A/projects/old-demo").as_deref(),
            Some(r"D:\projects\old-demo")
        );
        assert_eq!(
            decode_local_file_uri("file:///c%3A/Users/dev/%E9%A1%B9%E7%9B%AE/my%20app").as_deref(),
            Some(r"C:\Users\dev\项目\my app")
        );
        // Remote / virtual / UNC URIs MUST be skipped!
        for remote in [
            "vscode-remote://wsl%2Bubuntu/home/dev/repo",
            "vscode-remote://ssh-remote%2Bprod/srv/app",
            "vscode-remote://dev-container%2B123/workspace",
            "vscode-vfs://github/org/repo",
            "file://fileserver/share/project",
        ] {
            assert_eq!(
                decode_local_file_uri(remote),
                None,
                "remote/UNC URI must never be treated as deleted local path: {remote}"
            );
        }
    }

    #[test]
    fn parses_jetbrains_product_versions() {
        assert_eq!(
            parse_jetbrains_version_dir("IntelliJIdea2024.2"),
            Some(("IntelliJIdea".into(), 2024, 2))
        );
        assert_eq!(
            parse_jetbrains_version_dir("PyCharm2025.1"),
            Some(("PyCharm".into(), 2025, 1))
        );
        assert_eq!(
            parse_jetbrains_version_dir("RustRover2025.10"),
            Some(("RustRover".into(), 2025, 10))
        );
        assert_eq!(parse_jetbrains_version_dir("consentOptions"), None);
        assert_eq!(parse_jetbrains_version_dir("Toolbox"), None);
    }

    #[cfg(windows)]
    #[test]
    fn detects_orphan_ide_workspaces_respecting_remote_offline_and_age() {
        let base = std::env::temp_dir().join(format!("cleandisk-ws-test-{}", uuid::Uuid::new_v4()));
        let ws_root = base.join(r"Code\User\workspaceStorage");
        let live_proj = base.join("live_project");
        std::fs::create_dir_all(&live_proj).unwrap();

        let make_ws = |hash: &str, uri: &str, days_ago: i64| {
            let d = ws_root.join(hash);
            std::fs::create_dir_all(&d).unwrap();
            let json = serde_json::json!({ "folder": uri }).to_string();
            let jp = d.join("workspace.json");
            let db = d.join("state.vscdb");
            std::fs::write(&jp, json).unwrap();
            std::fs::write(&db, b"sqlite-data").unwrap();
            backdate_file(&jp, days_ago);
            backdate_file(&db, days_ago);
            backdate_dir(&d, days_ago);
            d
        };

        let missing_old = make_ws(
            "hash_orphan_old",
            "file:///c%3A/cleandisk_nonexistent_workspace_99999/old",
            30,
        );
        let _missing_recent = make_ws(
            "hash_orphan_recent",
            "file:///c%3A/cleandisk_nonexistent_workspace_99999/new",
            3,
        );
        let _remote_old = make_ws(
            "hash_remote",
            "vscode-remote://wsl%2Bubuntu/home/dev/deleted",
            90,
        );
        let _offline_drive = make_ws("hash_usb", "file:///z%3A/external_drive_project", 90);
        let live_uri = format!(
            "file:///{}",
            live_proj
                .to_string_lossy()
                .replace('\\', "/")
                .replace(':', "%3A")
        );
        let _existing_old = make_ws("hash_live", &live_uri, 90);

        let mut online = HashSet::new();
        online.insert("C:".to_string());
        let mut out = Vec::new();
        scan_ide_workspace_storage_dir(
            &ws_root,
            "VS Code",
            &online,
            &ReparseGraph::default(),
            SystemTime::now(),
            14,
            &mut out,
        );

        assert_eq!(out.len(), 1, "expected only hash_orphan_old, got: {out:?}");
        assert_eq!(out[0].path, missing_old.to_string_lossy());
        assert_eq!(out[0].confidence, OrphanConfidence::High);

        // Verify 72h Quarantine & one-click Rollback also succeeds (including state.vscdb!)
        let _guard = crate::test_mutation_guard();
        let vault_dir = base.join(".Vault");
        let db_path = base.join("state.db");
        let mut request = QuarantineOrphansRequest {
            items: vec![QuarantineOrphanItem {
                kind: "ide_workspace".into(),
                path: missing_old.to_string_lossy().to_string(),
            }],
            track_mode: VaultMode::SameVolume,
            cross_vault_drive: None,
            cooling_hours: Some(24), // Must be clamped up to >= 72h!
            dry_run: true,
            expected_preflight: None,
        };
        let run = |req: &QuarantineOrphansRequest| {
            quarantine_orphan_candidates(
                req,
                &ReparseGraph::default(),
                Some(&db_path),
                Some(&vault_dir),
            )
        };
        let OrphanOutcome::Preview {
            preflight_token, ..
        } = run(&request).unwrap()
        else {
            panic!()
        };
        assert!(missing_old.exists());
        request.dry_run = false;
        assert!(run(&request).is_err());
        request.expected_preflight = Some(preflight_token);
        let OrphanOutcome::Executed(qrep) = run(&request).unwrap() else {
            panic!()
        };
        assert_eq!(qrep.moved_items, 1);
        assert!(!missing_old.exists());

        let store = VaultStore::open(&db_path).unwrap();
        let rb = cleandisk_vault::rollback_session(&store, &qrep.session_id).unwrap();
        assert_eq!(rb.restored_items, 1, "{:?}", rb.errors);
        assert!(missing_old.join("state.vscdb").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn detects_only_obsolete_jetbrains_versions_older_than_30d() {
        let base = std::env::temp_dir().join(format!("cleandisk-jb-test-{}", uuid::Uuid::new_v4()));
        let jb = base.join("JetBrains");
        for (name, days) in [
            ("PyCharm2024.2", 45),
            ("PyCharm2025.1", 2),
            ("RustRover2024.3", 90), // Only version -> keep!
        ] {
            let d = jb.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let f = d.join("index.dat");
            std::fs::write(&f, b"index").unwrap();
            backdate_file(&f, days);
            backdate_dir(&d, days);
        }

        let mut out = Vec::new();
        scan_jetbrains_roots(
            &[("local", jb.clone())],
            None,
            &ReparseGraph::default(),
            SystemTime::now(),
            30,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].app_or_project_name, "JetBrains PyCharm2024.2");
        assert_eq!(out[0].confidence, OrphanConfidence::High);

        // When index is provided and RustRover is NOT installed, standalone RustRover2024.3 (>60d) is also detected.
        let mut idx = InstalledSoftwareIndex::default();
        idx.add_text("PyCharm Professional");
        let mut out_with_idx = Vec::new();
        scan_jetbrains_roots(
            &[("local", jb.clone())],
            Some(&idx),
            &ReparseGraph::default(),
            SystemTime::now(),
            30,
            &mut out_with_idx,
        );
        assert_eq!(out_with_idx.len(), 2);
        assert!(out_with_idx
            .iter()
            .any(|c| c.app_or_project_name == "JetBrains RustRover2024.3"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn heuristic_appdata_skips_exe_active_installed_and_flags_stale_unowned() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-rev-test-{}", uuid::Uuid::new_v4()));
        let make_dir = |name: &str, size: usize, days: i64, with_exe: bool| {
            let d = base.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let f = d.join("blob.dat");
            std::fs::write(&f, vec![0u8; size]).unwrap();
            backdate_file(&f, days);
            if with_exe {
                let e = d.join("portable.exe");
                std::fs::write(&e, b"MZ").unwrap();
                backdate_file(&e, days);
            }
            backdate_dir(&d, days);
        };

        make_dir("ZombieVendorXYZ", 2048, 90, false); // should flag
        make_dir("PortableWithExe", 2048, 90, true); // has .exe -> skip
        make_dir("FreshUnownedApp", 2048, 10, false); // active < 60d -> skip
        make_dir("TinyUnownedApp", 128, 90, false); // below min_bytes -> skip
        make_dir("KnownStudio", 2048, 90, false); // matches index -> skip

        let mut idx = InstalledSoftwareIndex::default();
        idx.add_text("KnownStudio Editor Pro");
        let protector = AppProtector::build(&cleandisk_rules::ProtectionConfig::default(), false);

        let mut out = Vec::new();
        scan_unowned_appdata_dir(
            &base,
            "AppData\\Roaming",
            &idx,
            &protector,
            &ReparseGraph::default(),
            SystemTime::now(),
            1024,
            60,
            &mut out,
        );
        assert_eq!(out.len(), 1, "expected only ZombieVendorXYZ, got: {out:?}");
        assert_eq!(out[0].app_or_project_name, "ZombieVendorXYZ");
        assert_eq!(out[0].confidence, OrphanConfidence::Review);

        let _ = std::fs::remove_dir_all(&base);
    }
}
