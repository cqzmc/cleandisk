use cleandisk_rules::{expand_windows_env, ProtectionConfig};
use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtectionVerdict {
    Allowed,
    Blocked { reason: String },
}

/// Gate 1: Combines L0 immutable built-in prefixes, runtime-bundle regexes,
/// protected credential/archive filenames, AND dynamically discovered Windows installed app roots.
#[derive(Debug, Clone)]
pub struct AppProtector {
    prefixes_lower: HashSet<String>,
    dynamic_app_roots_lower: HashSet<String>,
    curated_cache_prefixes_lower: HashSet<String>,
    curated_program_caches_lower: HashSet<String>,
    regex_set: RegexSet,
    regexes: Vec<(String, Regex)>,
    exact_filenames_lower: HashSet<String>,
    suffix_filenames_lower: Vec<String>,
}

/// Hardcoded built-in allowlist of narrow, verified pure-download patch/installer caches
/// residing under `%PROGRAMFILES(X86)%`. Never configurable by external rule packs, and still
/// subject to runtime regexes (`app.asar`, `resources\app`, `plugins`) and protected filenames.
const CURATED_PROGRAM_DOWNLOAD_CACHES: &[&str] = &[
    "%PROGRAMFILES(X86)%\\Ivanti\\EPM Agent\\sdmcache",
    "%PROGRAMFILES(X86)%\\Google\\GoogleUpdater\\crx_cache",
    "%PROGRAMFILES(X86)%\\Common Files\\VMware\\InstallerCache",
];

impl AppProtector {
    pub fn build(cfg: &ProtectionConfig, discover_installed_apps: bool) -> Self {
        let mut prefix_set = HashSet::new();
        for raw in &cfg.prefixes {
            if let Some(exp) = expand_windows_env(raw) {
                prefix_set.insert(normalize(&exp));
            }
        }

        let mut dyn_roots = HashSet::new();
        if discover_installed_apps {
            for r in discover_registry_install_locations() {
                let norm = normalize(&r);
                // Ignore overly broad roots like "C:\" or "D:\"
                if norm.len() > 4 {
                    dyn_roots.insert(norm);
                }
            }
        }

        let regexes: Vec<(String, Regex)> = cfg
            .regexes
            .iter()
            .filter_map(|p| Regex::new(p).ok().map(|r| (p.clone(), r)))
            .collect();
        let regex_set = RegexSet::new(regexes.iter().map(|(p, _)| p.as_str()))
            .unwrap_or_else(|_| RegexSet::empty());

        let mut exact_filenames_lower = HashSet::new();
        let mut suffix_filenames_lower = Vec::new();
        for f in &cfg.filenames {
            let low = f.to_ascii_lowercase();
            if let Some(ext) = low.strip_prefix('*') {
                suffix_filenames_lower.push(ext.to_string());
            } else {
                exact_filenames_lower.insert(low);
            }
        }

        let mut curated_set = HashSet::new();
        for raw in &cfg.curated_cache_prefixes {
            if let Some(exp) = expand_windows_env(raw) {
                let norm = normalize(&exp);
                if norm.len() > 4 {
                    curated_set.insert(norm);
                }
            }
        }

        let mut program_cache_set = HashSet::new();
        for raw in CURATED_PROGRAM_DOWNLOAD_CACHES {
            if let Some(exp) = expand_windows_env(raw) {
                let norm = normalize(&exp);
                if norm.len() > 8 {
                    program_cache_set.insert(norm);
                }
            }
        }

        Self {
            prefixes_lower: prefix_set,
            dynamic_app_roots_lower: dyn_roots,
            curated_cache_prefixes_lower: curated_set,
            curated_program_caches_lower: program_cache_set,
            regex_set,
            regexes,
            exact_filenames_lower,
            suffix_filenames_lower,
        }
    }

    pub fn add_protected_prefix(&mut self, path: &str) {
        let norm = normalize(path);
        if norm.len() > 3 {
            self.prefixes_lower.insert(norm);
        }
    }

    pub fn add_dynamic_app_root(&mut self, path: &str) {
        let norm = normalize(path);
        if norm.len() > 4 {
            self.dynamic_app_roots_lower.insert(norm);
        }
    }

    pub fn installed_app_root_count(&self) -> usize {
        self.dynamic_app_roots_lower.len()
    }

    /// Zero-allocation O(depth) ancestor-or-exact lookup in `set`.
    /// Mathematically identical to `set.iter().find(|p| norm == *p || norm.starts_with("{p}\\"))`.
    fn find_matching_prefix<'a>(set: &'a HashSet<String>, norm: &str) -> Option<&'a str> {
        if set.is_empty() {
            return None;
        }
        let mut cur = norm;
        loop {
            if let Some(found) = set.get(cur) {
                return Some(found.as_str());
            }
            let slash = cur.rfind('\\')?;
            if slash < 3 {
                return None;
            }
            cur = &cur[..slash];
        }
    }

    pub fn check_path(&self, path: &str) -> ProtectionVerdict {
        let norm = normalize(path);
        if norm.len() <= 3 {
            return ProtectionVerdict::Blocked {
                reason: "Drive root is permanently protected".into(),
            };
        }

        let is_curated_program_cache =
            Self::find_matching_prefix(&self.curated_program_caches_lower, &norm).is_some();

        // Check L0 immutable prefixes (walking ancestors in O(depth), zero heap allocations).
        {
            let mut cur: &str = &norm;
            loop {
                if let Some(p) = self.prefixes_lower.get(cur) {
                    if !(is_curated_program_cache
                        && (p.ends_with("\\program files") || p.ends_with("\\program files (x86)")))
                    {
                        return ProtectionVerdict::Blocked {
                            reason: format!("Matches L0 immutable prefix: {p}"),
                        };
                    }
                }
                let Some(slash) = cur.rfind('\\') else {
                    break;
                };
                if slash < 3 {
                    break;
                }
                cur = &cur[..slash];
            }
        }

        // Check dynamically discovered installed app roots (O(depth), zero heap allocations).
        if let Some(r) = self.dynamic_app_roots_lower.get(&norm) {
            return ProtectionVerdict::Blocked {
                reason: format!("Matches dynamically discovered installed app root: {r}"),
            };
        }
        if !self.dynamic_app_roots_lower.is_empty() {
            let mut cur: &str = &norm;
            while let Some(slash) = cur.rfind('\\') {
                if slash < 3 {
                    break;
                }
                cur = &cur[..slash];
                if let Some(r) = self.dynamic_app_roots_lower.get(cur) {
                    let allowed_curated = is_curated_program_cache
                        || Self::find_matching_prefix(&self.curated_cache_prefixes_lower, &norm)
                            .is_some_and(|c| {
                                c.len() > r.len()
                                    && c.starts_with(r.as_str())
                                    && c.as_bytes().get(r.len()) == Some(&b'\\')
                            });
                    if !allowed_curated {
                        return ProtectionVerdict::Blocked {
                            reason: format!(
                                "Inside dynamically discovered installed app root: {r}"
                            ),
                        };
                    }
                }
            }
        }

        // Single-pass RegexSet scan (1 DFA pass instead of 32 separate regex passes per file).
        let local_path: Cow<'_, str> = if path.contains('/') || path.starts_with(r"\\?\") {
            Cow::Owned(norm_path_separators(path))
        } else {
            Cow::Borrowed(path)
        };
        let needs_raw_check = local_path.as_ref() != path;
        if self.regex_set.is_match(&local_path)
            || (needs_raw_check && self.regex_set.is_match(path))
        {
            for (pat, rx) in &self.regexes {
                if rx.is_match(&local_path) || (needs_raw_check && rx.is_match(path)) {
                    if is_curated_program_cache
                        && pat.starts_with("(?i)^[a-z]:\\\\(?:program files")
                    {
                        continue;
                    }
                    return ProtectionVerdict::Blocked {
                        reason: format!("Matches app runtime protection regex: {pat}"),
                    };
                }
            }
        }

        if let Some(fname) = norm.rsplit('\\').next() {
            if self.exact_filenames_lower.contains(fname) {
                return ProtectionVerdict::Blocked {
                    reason: format!("Matches protected credential/database file: {fname}"),
                };
            }
            for ext in &self.suffix_filenames_lower {
                if fname.ends_with(ext.as_str()) {
                    return ProtectionVerdict::Blocked {
                        reason: format!("Matches protected file pattern: *{ext}"),
                    };
                }
            }
        }

        ProtectionVerdict::Allowed
    }
}

fn norm_path_separators(path: &str) -> String {
    let path = path.trim().replace('/', "\\");
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
}

fn normalize(path: &str) -> String {
    let mut s = path.trim().replace('/', "\\").to_ascii_lowercase();
    while s.ends_with('\\') && s.len() > 3 {
        s.pop();
    }
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_string();
    }
    s
}

const SYSTEM_UNINSTALL_HOSTS: &[&str] = &[
    "msiexec.exe",
    "rundll32.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "regsvr32.exe",
];

fn expand_if_needed(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains('%') {
        expand_windows_env(trimmed).unwrap_or_else(|| trimmed.to_string())
    } else {
        trimmed.to_string()
    }
}

/// Parses an executable or icon path from a Windows Uninstall registry `DisplayIcon` value,
/// stripping quotes and trailing icon index suffixes like `,0` or `,-101`.
pub fn parse_path_from_display_icon(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        rest[..end].trim().to_string()
    } else if let Some((head, tail)) = trimmed.rsplit_once(',') {
        let tail_t = tail.trim();
        let is_index = !tail_t.is_empty()
            && tail_t
                .strip_prefix('-')
                .unwrap_or(tail_t)
                .chars()
                .all(|c| c.is_ascii_digit());
        if is_index {
            head.trim().trim_matches('"').to_string()
        } else {
            trimmed.trim_matches('"').to_string()
        }
    } else {
        trimmed.trim_matches('"').to_string()
    };

    let expanded = expand_if_needed(&candidate);
    let lower = expanded.to_ascii_lowercase();
    if expanded.len() >= 6
        && expanded.as_bytes()[0].is_ascii_alphabetic()
        && expanded.as_bytes()[1] == b':'
        && (lower.ends_with(".exe") || lower.ends_with(".ico") || lower.ends_with(".dll"))
    {
        Some(expanded)
    } else {
        None
    }
}

/// Extracts the first full `.exe` path from a Windows Uninstall registry `UninstallString` value.
pub fn parse_exe_from_uninstall_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let inner = rest[..end].trim();
        if inner.to_ascii_lowercase().ends_with(".exe") {
            inner.to_string()
        } else {
            return None;
        }
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let mut search_from = 0usize;
        let mut found = None;
        while let Some(rel) = lower[search_from..].find(".exe") {
            let end = search_from + rel + 4;
            let boundary_ok = match trimmed.as_bytes().get(end) {
                None => true,
                Some(b) => b.is_ascii_whitespace() || matches!(*b, b',' | b'/' | b';' | b'"'),
            };
            if boundary_ok {
                found = Some(trimmed[..end].trim().trim_matches('"').to_string());
                break;
            }
            search_from = end;
        }
        found?
    };

    let expanded = expand_if_needed(&candidate);
    if expanded.len() >= 6
        && expanded.as_bytes()[0].is_ascii_alphabetic()
        && expanded.as_bytes()[1] == b':'
        && expanded.to_ascii_lowercase().ends_with(".exe")
    {
        Some(expanded)
    } else {
        None
    }
}

fn is_system_uninstall_host(exe_path: &Path) -> bool {
    let norm = normalize(&exe_path.to_string_lossy());
    let windir = std::env::var("WINDIR")
        .map(|w| normalize(&w))
        .unwrap_or_else(|_| r"c:\windows".to_string());
    if norm == windir
        || norm.starts_with(&format!("{windir}\\"))
        || norm.starts_with(r"c:\windows\")
    {
        return true;
    }
    if let Some(fname) = Path::new(&norm).file_name().and_then(|n| n.to_str()) {
        if SYSTEM_UNINSTALL_HOSTS.contains(&fname) {
            return true;
        }
    }
    false
}

/// Validates that a dynamically inferred installation root is specific enough
/// (not a drive root, not `Users\<user>`, not `AppData\Local` top-level, depth >= 2 segments).
pub fn is_safe_dynamic_app_root(dir: &Path) -> bool {
    let norm = normalize(&dir.to_string_lossy());
    let bytes = norm.as_bytes();
    if bytes.len() < 5 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    let parts: Vec<&str> = norm[3..].split('\\').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return false;
    }
    if parts[0] == "windows" {
        return false;
    }
    if parts[0] == "programdata" && (parts.len() == 1 || parts == ["programdata", "package cache"])
    {
        return false;
    }
    if parts[0] == "users" {
        if parts.len() <= 2 {
            // Reject Users\<user>
            return false;
        }
        let sub = &parts[2..];
        if matches!(
            sub,
            ["appdata"]
                | ["appdata", "local"]
                | ["appdata", "roaming"]
                | ["appdata", "locallow"]
                | ["appdata", "local", "temp"]
                | ["appdata", "local", "programs"]
                | ["appdata", "local", "microsoft"]
                | ["desktop"]
                | ["documents"]
                | ["downloads"]
                | ["pictures"]
                | ["videos"]
        ) {
            return false;
        }
    }

    static ENV_ROOTS: OnceLock<Vec<String>> = OnceLock::new();
    let env_roots = ENV_ROOTS.get_or_init(|| {
        [
            "WINDIR",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "PROGRAMDATA",
            "PROGRAMFILES",
            "PROGRAMFILES(X86)",
            "TEMP",
            "TMP",
        ]
        .iter()
        .filter_map(|v| std::env::var(v).ok().map(|val| normalize(&val)))
        .collect()
    });
    if env_roots.contains(&norm) {
        return false;
    }
    true
}

/// Resolves an application root directory from an executable/icon path:
/// filters system uninstall hosts, takes parent dir (or grandparent when parent is `bin`),
/// and validates `is_safe_dynamic_app_root`.
pub fn resolve_app_root_from_binary(binary_path: &Path) -> Option<PathBuf> {
    if is_system_uninstall_host(binary_path) {
        return None;
    }
    let parent = binary_path.parent()?;
    let candidate = if parent
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
    {
        parent.parent()?
    } else {
        parent
    };
    if is_safe_dynamic_app_root(candidate) {
        Some(candidate.to_path_buf())
    } else {
        None
    }
}

/// Resolves candidate install roots in priority order: `InstallLocation` -> `DisplayIcon` -> `UninstallString`.
pub fn resolve_install_root_candidates(
    install_location: Option<&str>,
    display_icon: Option<&str>,
    uninstall_string: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(loc) = install_location {
        let trimmed = expand_if_needed(loc.trim().trim_matches('"'));
        let cleaned = trimmed.trim().trim_matches('"');
        if !cleaned.is_empty() {
            let p = PathBuf::from(cleaned);
            if is_safe_dynamic_app_root(&p) {
                out.push(p);
            }
        }
    }
    if let Some(icon) = display_icon.and_then(parse_path_from_display_icon) {
        if let Some(root) = resolve_app_root_from_binary(Path::new(&icon)) {
            if !out
                .iter()
                .any(|x| normalize(&x.to_string_lossy()) == normalize(&root.to_string_lossy()))
            {
                out.push(root);
            }
        }
    }
    if let Some(uninst) = uninstall_string.and_then(parse_exe_from_uninstall_string) {
        if let Some(root) = resolve_app_root_from_binary(Path::new(&uninst)) {
            if !out
                .iter()
                .any(|x| normalize(&x.to_string_lossy()) == normalize(&root.to_string_lossy()))
            {
                out.push(root);
            }
        }
    }
    out
}

#[cfg(windows)]
fn visit_uninstall_keys(mut visit: impl FnMut(windows::Win32::System::Registry::HKEY)) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ,
    };

    let hives_and_paths: &[(HKEY, &str)] = &[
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

    for &(hive, subkey) in hives_and_paths {
        let wide_sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(hive, PCWSTR(wide_sub.as_ptr()), 0, KEY_READ, &mut hkey) }
            .is_err()
        {
            continue;
        }

        let mut index = 0u32;
        let mut name_buf = [0u16; 256];
        loop {
            let mut name_len = name_buf.len() as u32;
            let st = unsafe {
                RegEnumKeyExW(
                    hkey,
                    index,
                    windows::core::PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    windows::core::PWSTR::null(),
                    None,
                    None,
                )
            };
            if st.is_err() {
                break;
            }
            index += 1;
            name_buf[name_len as usize] = 0;

            let mut sub_hkey = HKEY::default();
            if unsafe { RegOpenKeyExW(hkey, PCWSTR(name_buf.as_ptr()), 0, KEY_READ, &mut sub_hkey) }
                .is_ok()
            {
                visit(sub_hkey);
                unsafe {
                    let _ = RegCloseKey(sub_hkey);
                }
            }
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
    }
}

#[cfg(windows)]
fn query_reg_sz(hkey: windows::Win32::System::Registry::HKEY, val_name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegQueryValueExW, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };
    let wide_val: Vec<u16> = val_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut val_type = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 2048];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide_val.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if ok.is_err() || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) || len < 2 {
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
fn uninstall_hives_stamp() -> [u64; 3] {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryInfoKeyW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ,
    };
    let roots: [(HKEY, &str); 3] = [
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
    let mut stamps = [0u64; 3];
    for (idx, (hive, subkey)) in roots.iter().enumerate() {
        let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(*hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_ok() {
            let mut ft = FILETIME::default();
            if unsafe {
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
            }
            .is_ok()
            {
                stamps[idx] = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
            }
            unsafe {
                let _ = RegCloseKey(hkey);
            }
        }
    }
    stamps
}

#[cfg(windows)]
fn discover_registry_install_locations() -> Vec<String> {
    struct RegRootsCache {
        stamps: [u64; 3],
        built_at: std::time::Instant,
        roots: Vec<String>,
    }
    static CACHE: OnceLock<Mutex<Option<RegRootsCache>>> = OnceLock::new();

    let current_stamps = uninstall_hives_stamp();
    {
        let guard = CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap();
        if let Some(ref c) = *guard {
            if c.stamps == current_stamps && c.built_at.elapsed().as_secs() < 60 {
                return c.roots.clone();
            }
        }
    }

    let is_local_dir = |candidate: &PathBuf| {
        !cleandisk_core::is_network_path(&candidate.to_string_lossy()) && candidate.is_dir()
    };
    let mut roots = Vec::new();
    visit_uninstall_keys(|key| {
        let install_location = query_reg_sz(key, "InstallLocation");
        let root = resolve_install_root_candidates(install_location.as_deref(), None, None)
            .into_iter()
            .find(is_local_dir)
            .or_else(|| {
                let display_icon = query_reg_sz(key, "DisplayIcon");
                let uninstall = query_reg_sz(key, "UninstallString");
                resolve_install_root_candidates(None, display_icon.as_deref(), uninstall.as_deref())
                    .into_iter()
                    .find(is_local_dir)
            });
        if let Some(root) = root {
            roots.push(root.to_string_lossy().into_owned());
        }
    });

    let mut guard = CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap();
    *guard = Some(RegRootsCache {
        stamps: current_stamps,
        built_at: std::time::Instant::now(),
        roots: roots.clone(),
    });
    roots
}

#[derive(serde::Serialize)]
pub struct InstalledAppStorage {
    pub name: String,
    pub version: Option<String>,
    pub install_path: Option<String>,
    pub reported_bytes: Option<u64>,
}

#[cfg(windows)]
pub fn installed_app_storage() -> Vec<InstalledAppStorage> {
    use std::collections::BTreeMap;
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_DWORD};
    let mut apps = BTreeMap::new();
    visit_uninstall_keys(|key| {
        let dword = |name| {
            let mut value = 0u32;
            let mut len = 4;
            unsafe {
                RegGetValueW(
                    key,
                    None,
                    name,
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&mut value as *mut u32).cast()),
                    Some(&mut len),
                )
                .ok()
                .ok()?;
            }
            Some(value)
        };
        let Some(name) = query_reg_sz(key, "DisplayName").filter(|name| !name.trim().is_empty())
        else {
            return;
        };
        if dword(w!("SystemComponent")) == Some(1)
            || query_reg_sz(key, "ParentKeyName").is_some_and(|parent| !parent.is_empty())
        {
            return;
        }
        let version = query_reg_sz(key, "DisplayVersion").filter(|value| !value.trim().is_empty());
        let install_location = query_reg_sz(key, "InstallLocation");
        let display_icon = query_reg_sz(key, "DisplayIcon");
        let install_path = resolve_install_root_candidates(
            install_location.as_deref(),
            display_icon.as_deref(),
            None,
        )
        .into_iter()
        .find(|path| {
            !cleandisk_core::is_network_path(&path.to_string_lossy())
                && cleandisk_core::reparse::has_plain_cleanup_ancestry(path)
                && path.is_dir()
        })
        .map(|path| path.to_string_lossy().into_owned());
        let reported_bytes = dword(w!("EstimatedSize"))
            .filter(|size| *size != 0)
            .map(|size| u64::from(size) * 1024);
        let id = (
            name.to_lowercase(),
            version.clone(),
            install_path.as_deref().map(normalize),
        );
        let app = apps.entry(id).or_insert(InstalledAppStorage {
            name,
            version,
            install_path,
            reported_bytes,
        });
        app.reported_bytes = app.reported_bytes.max(reported_bytes);
    });
    let mut apps: Vec<_> = apps.into_values().collect();
    apps.sort_by(|a, b| {
        b.reported_bytes
            .cmp(&a.reported_bytes)
            .then(a.name.cmp(&b.name))
    });
    apps
}

#[cfg(not(windows))]
pub fn installed_app_storage() -> Vec<InstalledAppStorage> {
    Vec::new()
}

#[cfg(not(windows))]
fn discover_registry_install_locations() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_display_icon_and_uninstall_string_fallbacks() {
        // DisplayIcon with quotes, trailing icon index, and `bin` parent
        let c1 = resolve_install_root_candidates(
            None,
            Some(r#""D:\Apps\MyStudio\bin\MyStudio.exe",0"#),
            None,
        );
        assert_eq!(c1, vec![PathBuf::from(r"D:\Apps\MyStudio")]);

        // Unquoted DisplayIcon with negative icon resource index
        let c2 = resolve_install_root_candidates(
            Some(""),
            Some(r"D:\Vendor\Cool Tool\app.exe,-101"),
            None,
        );
        assert_eq!(c2, vec![PathBuf::from(r"D:\Vendor\Cool Tool")]);

        // UninstallString fallback (unquoted path with spaces + flags)
        let c3 = resolve_install_root_candidates(
            None,
            None,
            Some(r"D:\Games\Space Odyssey\unins000.exe /VERYSILENT"),
        );
        assert_eq!(c3, vec![PathBuf::from(r"D:\Games\Space Odyssey")]);

        // Quoted UninstallString
        let c4 = resolve_install_root_candidates(
            None,
            Some(r"C:\Windows\System32\msiexec.exe,0"),
            Some(r#""D:\Tools\FastViewer\uninstall.exe" --quiet"#),
        );
        assert_eq!(c4, vec![PathBuf::from(r"D:\Tools\FastViewer")]);
    }

    #[test]
    fn filters_system_uninstall_hosts_and_broad_roots() {
        for raw in [
            r"MsiExec.exe /X{12345678-1234-1234-1234-1234567890AB}",
            r"C:\Windows\System32\msiexec.exe /I{ABCD}",
            r"C:\Windows\System32\rundll32.exe setupapi.dll,InstallHinfSection",
            r"C:\Windows\System32\cmd.exe /c del foo",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -File uninst.ps1",
        ] {
            assert!(
                resolve_install_root_candidates(None, None, Some(raw)).is_empty(),
                "must reject system uninstall host: {raw}"
            );
        }

        // Overly broad parents must never become protected app roots
        for bad_exe in [
            r"D:\foo.exe",
            r"D:\bin\foo.exe",
            r"D:\SingleLevel\foo.exe",
            r"C:\Users\alice\foo.exe",
            r"C:\Users\alice\bin\foo.exe",
            r"C:\Users\alice\AppData\Local\foo.exe",
            r"C:\Users\alice\AppData\Local\bin\foo.exe",
            r"C:\Users\alice\AppData\Roaming\foo.exe",
            r"C:\Users\alice\AppData\Local\Temp\foo.exe",
        ] {
            assert_eq!(
                resolve_app_root_from_binary(Path::new(bad_exe)),
                None,
                "must reject broad root inferred from: {bad_exe}"
            );
        }
    }

    #[test]
    fn dynamic_root_from_display_icon_blocks_internal_cache() {
        let mut protector = AppProtector::build(&ProtectionConfig::default(), false);
        let roots = resolve_install_root_candidates(
            None,
            Some(r#""D:\Vendor\CustomApp\CustomApp.exe",0"#),
            None,
        );
        for r in roots {
            protector.add_dynamic_app_root(&r.to_string_lossy());
        }
        assert!(matches!(
            protector.check_path(r"D:\Vendor\CustomApp\cache"),
            ProtectionVerdict::Blocked { .. }
        ));
    }

    #[test]
    fn curated_builtin_cache_subpath_allowed_inside_dynamic_install_root_while_binaries_stay_blocked(
    ) {
        let mut cfg = ProtectionConfig::default();
        cfg.curated_cache_prefixes
            .push(r"C:\Users\dev\.bun\install\cache".into());
        cfg.regexes.push(r"(?i)\\app\.asar(\\|$)".into());
        let mut protector = AppProtector::build(&cfg, false);
        protector.add_dynamic_app_root(r"C:\Users\dev\.bun");

        assert!(matches!(
            protector.check_path(r"C:\Users\dev\.bun"),
            ProtectionVerdict::Blocked { .. }
        ));
        assert!(matches!(
            protector.check_path(r"C:\Users\dev\.bun\bin\bun.exe"),
            ProtectionVerdict::Blocked { .. }
        ));
        assert_eq!(
            protector.check_path(r"C:\Users\dev\.bun\install\cache"),
            ProtectionVerdict::Allowed
        );
        assert_eq!(
            protector.check_path(r"C:\Users\dev\.bun\install\cache\typescript@5.9.3"),
            ProtectionVerdict::Allowed
        );
        // L0 regexes still apply even inside a curated cache subpath
        assert!(matches!(
            protector.check_path(r"C:\Users\dev\.bun\install\cache\evil\app.asar"),
            ProtectionVerdict::Blocked { .. }
        ));
    }

    #[test]
    fn curated_program_download_caches_allow_only_narrow_cache_leaves() {
        let packs = cleandisk_rules::load_builtin_packs().unwrap();
        let cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&cfg, false);

        if let Some(sdm) = expand_windows_env(r"%PROGRAMFILES(X86)%\Ivanti\EPM Agent\sdmcache") {
            assert_eq!(protector.check_path(&sdm), ProtectionVerdict::Allowed);
            assert_eq!(
                protector.check_path(&format!(r"{sdm}\patch.msu")),
                ProtectionVerdict::Allowed
            );
            // Protected filenames & app runtime regexes STILL block inside the cache
            assert!(matches!(
                protector.check_path(&format!(r"{sdm}\auth.json")),
                ProtectionVerdict::Blocked { .. }
            ));
            assert!(matches!(
                protector.check_path(&format!(r"{sdm}\resources\app\index.js")),
                ProtectionVerdict::Blocked { .. }
            ));
        }
        if let Some(epm_exe) =
            expand_windows_env(r"%PROGRAMFILES(X86)%\Ivanti\EPM Agent\EPMAgent.exe")
        {
            assert!(matches!(
                protector.check_path(&epm_exe),
                ProtectionVerdict::Blocked { .. }
            ));
        }
    }
}
