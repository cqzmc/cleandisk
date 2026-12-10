//! Discovery and read-only storage audit for major Chinese IM & office applications
//! (WeChat classic, WeChat 4.0+ xwechat, WeCom/WXWork, QQ/NTQQ, DingTalk, Feishu/Lark).
//!
//! Tracks user-relocated storage roots on non-system drives (D:/E:), surfaces L0-protected
//! chat database sizes for user confidence, and extracts received attachment directories
//! for lossless same-volume NTFS hardlink deduplication.

use cleandisk_rules::expand_windows_env;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImStorageRoot {
    /// `"wechat" | "xwechat" | "wxwork" | "ntqq" | "dingtalk" | "feishu"`
    pub app_id: String,
    pub app_name_zh: String,
    pub app_name_en: String,
    pub root_path: String,
    /// `"config_ini" | "registry" | "default_path"`
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImAppSummary {
    pub app_id: String,
    pub app_name_zh: String,
    pub app_name_en: String,
    pub root_path: String,
    /// L0 permanently protected chat database bytes (`Msg`, `db_storage`, `nt_db`, etc.)
    pub chat_db_protected_bytes: u64,
    /// Attachment folders (`FileStorage\File`, `FileStorage\Video`, `FileRecv`, etc.)
    pub attachment_dirs: Vec<String>,
    pub attachment_bytes: u64,
    /// Safe pure technical caches (`WMPFRunningCache`, `CefResources`, `Temp`, `Crash`, logs)
    pub pure_cache_dirs: Vec<String>,
    pub pure_cache_bytes: u64,
    /// True when the data root resides on `%SYSTEMDRIVE%` (e.g. `C:`)
    pub is_on_system_drive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImStorageAudit {
    pub apps: Vec<ImAppSummary>,
    pub total_protected_db_bytes: u64,
    pub total_attachment_bytes: u64,
    pub total_pure_cache_bytes: u64,
    pub all_attachment_dirs: Vec<String>,
}

fn norm_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim()
        .strip_prefix(r"\\?\")
        .unwrap_or(path.to_string_lossy().trim())
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn system_drive_upper() -> String {
    std::env::var("SYSTEMDRIVE")
        .ok()
        .map(|s| s.trim().trim_end_matches(['\\', '/']).to_ascii_uppercase())
        .filter(|s| s.len() == 2 && s.ends_with(':'))
        .unwrap_or_else(|| "C:".to_string())
}

fn is_on_system_drive(path: &Path, sys_drive: &str) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().strip_prefix(r"\\?\").unwrap_or(raw.trim());
    trimmed.len() >= 2 && trimmed[..2].eq_ignore_ascii_case(sys_drive)
}

fn user_documents_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(personal) = read_hkcu_string(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
            "Personal",
        ) {
            let expanded = expand_windows_env(personal.trim()).unwrap_or(personal);
            let p = PathBuf::from(expanded.trim().trim_matches('"'));
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Documents"))
}

fn read_text_file_flexible(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return Some(String::from_utf16_lossy(&u16s));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return Some(String::from_utf16_lossy(&u16s));
    }
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Resolves a WeChat classic `3ebffe94.ini` or registry `FileSavePath` value to the actual
/// `WeChat Files` directory path.
pub fn parse_wechat_root_value(
    raw: &str,
    documents_dir: Option<&Path>,
    folder_name: &str,
) -> Option<PathBuf> {
    let cleaned = raw
        .trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '"' || c == '\u{feff}')
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.eq_ignore_ascii_case("MyDocument:") || cleaned.eq_ignore_ascii_case("MyDocument") {
        return documents_dir.map(|d| d.join(folder_name));
    }
    let p = PathBuf::from(cleaned.replace('/', "\\").trim_end_matches('\\'));
    let bytes = p.to_string_lossy();
    if bytes.len() < 3 || !bytes.as_bytes()[0].is_ascii_alphabetic() || bytes.as_bytes()[1] != b':'
    {
        return None;
    }
    if p.file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(folder_name))
    {
        Some(p)
    } else {
        let nested = p.join(folder_name);
        if nested.is_dir() {
            Some(nested)
        } else {
            Some(p)
        }
    }
}

/// Parses a WeChat 4.0+ (`xwechat`) `.ini` config file for custom `xwechat_files` paths.
pub fn parse_xwechat_ini_root(content: &str, documents_dir: Option<&Path>) -> Option<PathBuf> {
    for raw_line in content.lines() {
        let line = raw_line.trim().trim_matches('\0');
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with('[')
        {
            continue;
        }
        let val = if let Some((_, rhs)) = line.split_once('=') {
            rhs.trim()
        } else {
            line
        };
        if let Some(p) = parse_wechat_root_value(val, documents_dir, "xwechat_files") {
            return Some(p);
        }
    }
    None
}

/// Parses QQ / NTQQ `%PUBLIC%\Documents\Tencent\QQ\UserDataInfo.ini`.
pub fn parse_qq_userdata_ini_root(content: &str, documents_dir: Option<&Path>) -> Option<PathBuf> {
    let mut path_type: Option<String> = None;
    let mut custom_path: Option<String> = None;
    for raw_line in content.lines() {
        let line = raw_line.trim().trim_matches('\0');
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("UserDataSavePathType") {
            path_type = Some(val.to_string());
        } else if key.eq_ignore_ascii_case("UserDataSavePath") && !val.is_empty() {
            custom_path = Some(val.to_string());
        }
    }
    if path_type.as_deref() == Some("2") || (path_type.is_none() && custom_path.is_some()) {
        if let Some(cp) = custom_path {
            return parse_wechat_root_value(&cp, documents_dir, "Tencent Files");
        }
    }
    if path_type.as_deref() == Some("1") {
        return documents_dir.map(|d| d.join("Tencent Files"));
    }
    None
}

#[cfg(windows)]
fn read_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    let wide_sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide_sub.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    }
    .is_err()
    {
        return None;
    }

    let wide_val: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut val_type = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 2048];
    let mut len = buf.len() as u32;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide_val.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if res.is_err() || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) || len < 2 {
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

#[cfg(not(windows))]
fn read_hkcu_string(_subkey: &str, _value_name: &str) -> Option<String> {
    None
}

/// Discovers active local & custom-relocated IM storage roots on this machine.
pub fn discover_im_storage_roots() -> Vec<ImStorageRoot> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let mut push_if_exists = |app_id: &str, zh: &str, en: &str, path: PathBuf, source: &str| {
        if !path.is_dir() {
            return;
        }
        let key = (app_id.to_string(), norm_key(&path));
        if seen.insert(key) {
            out.push(ImStorageRoot {
                app_id: app_id.to_string(),
                app_name_zh: zh.to_string(),
                app_name_en: en.to_string(),
                root_path: path.to_string_lossy().to_string(),
                source: source.to_string(),
            });
        }
    };

    let docs = user_documents_dir();
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let userprofile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let public_dir = std::env::var_os("PUBLIC").map(PathBuf::from);

    // 1. WeChat classic (3ebffe94.ini + HKCU FileSavePath + default Documents\WeChat Files)
    if let Some(ref ad) = appdata {
        let ini = ad.join(r"Tencent\WeChat\All Users\config\3ebffe94.ini");
        if let Some(raw) = read_text_file_flexible(&ini) {
            if let Some(p) = parse_wechat_root_value(&raw, docs.as_deref(), "WeChat Files") {
                push_if_exists(
                    "wechat",
                    "微信（经典版）",
                    "WeChat (Classic)",
                    p,
                    "config_ini",
                );
            }
        }
    }
    if let Some(raw) = read_hkcu_string(r"Software\Tencent\WeChat", "FileSavePath") {
        if let Some(p) = parse_wechat_root_value(&raw, docs.as_deref(), "WeChat Files") {
            push_if_exists(
                "wechat",
                "微信（经典版）",
                "WeChat (Classic)",
                p,
                "registry",
            );
        }
    }
    if let Some(ref d) = docs {
        push_if_exists(
            "wechat",
            "微信（经典版）",
            "WeChat (Classic)",
            d.join("WeChat Files"),
            "default_path",
        );
    }

    // 2. WeChat 4.0+ (xwechat config\*.ini + default Documents\xwechat_files)
    if let Some(ref ad) = appdata {
        for cfg_sub in [
            r"Tencent\xwechat\config",
            r"Tencent\xwechat\all_users\config",
        ] {
            let cfg_dir = ad.join(cfg_sub);
            if let Ok(rd) = std::fs::read_dir(&cfg_dir) {
                for entry in rd.flatten() {
                    let ep = entry.path();
                    if ep
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("ini"))
                    {
                        if let Some(content) = read_text_file_flexible(&ep) {
                            if let Some(p) = parse_xwechat_ini_root(&content, docs.as_deref()) {
                                push_if_exists(
                                    "xwechat",
                                    "微信 4.0+",
                                    "WeChat 4.0+",
                                    p,
                                    "config_ini",
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(ref d) = docs {
        push_if_exists(
            "xwechat",
            "微信 4.0+",
            "WeChat 4.0+",
            d.join("xwechat_files"),
            "default_path",
        );
    }

    // 3. WeCom / 企业微信 (WXWork registry DataRootPath / DataLocationPath + default Documents\WXWork)
    for val_name in ["DataRootPath", "DataLocationPath"] {
        if let Some(raw) = read_hkcu_string(r"Software\Tencent\WXWork", val_name) {
            if let Some(p) = parse_wechat_root_value(&raw, docs.as_deref(), "WXWork") {
                push_if_exists("wxwork", "企业微信", "WeCom (WXWork)", p, "registry");
            }
        }
    }
    if let Some(ref d) = docs {
        push_if_exists(
            "wxwork",
            "企业微信",
            "WeCom (WXWork)",
            d.join("WXWork"),
            "default_path",
        );
    }

    // 4. QQ / NTQQ (%PUBLIC%\Documents\Tencent\QQ\UserDataInfo.ini + default Documents\Tencent Files)
    if let Some(ref pub_d) = public_dir {
        let ini = pub_d.join(r"Documents\Tencent\QQ\UserDataInfo.ini");
        if let Some(content) = read_text_file_flexible(&ini) {
            if let Some(p) = parse_qq_userdata_ini_root(&content, docs.as_deref()) {
                push_if_exists("ntqq", "QQ / NTQQ", "QQ / NTQQ", p, "config_ini");
            }
        }
    }
    if let Some(ref d) = docs {
        push_if_exists(
            "ntqq",
            "QQ / NTQQ",
            "QQ / NTQQ",
            d.join("Tencent Files"),
            "default_path",
        );
    }

    // 5. DingTalk (钉钉)
    let mut has_dingtalk = false;
    if let Some(ref d) = docs {
        let p = d.join("DingTalk");
        if p.is_dir() {
            has_dingtalk = true;
            push_if_exists("dingtalk", "钉钉", "DingTalk", p, "default_path");
        }
    }
    if let Some(ref up) = userprofile {
        let p = up.join("Downloads").join("DingTalk");
        if p.is_dir() {
            has_dingtalk = true;
            push_if_exists("dingtalk", "钉钉", "DingTalk", p, "default_path");
        }
    }
    if !has_dingtalk {
        if let Some(ref ad) = appdata {
            push_if_exists(
                "dingtalk",
                "钉钉",
                "DingTalk",
                ad.join("DingTalk"),
                "default_path",
            );
        }
    }

    // 6. Feishu / Lark (飞书)
    let mut has_feishu = false;
    if let Some(ref d) = docs {
        for sub in ["Feishu", "Lark"] {
            let p = d.join(sub);
            if p.is_dir() {
                has_feishu = true;
                push_if_exists("feishu", "飞书 / Lark", "Feishu / Lark", p, "default_path");
            }
        }
    }
    if !has_feishu {
        if let Some(ref ad) = appdata {
            push_if_exists(
                "feishu",
                "飞书 / Lark",
                "Feishu / Lark",
                ad.join("LarkShell"),
                "default_path",
            );
        }
    }

    out
}

fn push_unique_dir(list: &mut Vec<String>, seen: &mut HashSet<String>, dir: PathBuf) {
    if !dir.is_dir() {
        return;
    }
    let key = norm_key(&dir);
    if seen.insert(key) {
        list.push(dir.to_string_lossy().to_string());
    }
}

fn is_skip_account_name(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "all users" | "applet" | "wmpf" | "config" | "global" | "log" | "logs" | "temp" | "cache"
    )
}

fn collect_layout_for_root(
    app_id: &str,
    root: &Path,
    appdata: Option<&Path>,
    include_global_caches: bool,
) -> (Vec<PathBuf>, Vec<String>, Vec<String>) {
    let mut protected_db_paths: Vec<PathBuf> = Vec::new();
    let mut attachment_dirs: Vec<String> = Vec::new();
    let mut pure_cache_dirs: Vec<String> = Vec::new();
    let mut seen_attach = HashSet::new();
    let mut seen_cache = HashSet::new();

    let subdirs: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();

    match app_id {
        "wechat" => {
            for acc in &subdirs {
                let name_l = acc
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if is_skip_account_name(&name_l) {
                    continue;
                }
                let msg = acc.join("Msg");
                if msg.is_dir() {
                    protected_db_paths.push(msg);
                }
                let fs_dir = acc.join("FileStorage");
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, fs_dir.join("File"));
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, fs_dir.join("Video"));
                push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, fs_dir.join("Cache"));
                push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, fs_dir.join("Temp"));
            }
            if include_global_caches {
                if let Some(ad) = appdata {
                    let base = ad.join(r"Tencent\WeChat");
                    push_unique_dir(
                        &mut pure_cache_dirs,
                        &mut seen_cache,
                        base.join(r"XPlugin\Plugins\WMPFRunningCache"),
                    );
                    push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join("log"));
                    let wmpf = base.join(r"XPlugin\Plugins\WMPFRuntime");
                    if let Ok(rd) = std::fs::read_dir(&wmpf) {
                        for e in rd.flatten() {
                            push_unique_dir(
                                &mut pure_cache_dirs,
                                &mut seen_cache,
                                e.path().join("logs"),
                            );
                        }
                    }
                }
            }
        }
        "xwechat" => {
            for acc in &subdirs {
                let name_l = acc
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if is_skip_account_name(&name_l) {
                    continue;
                }
                let db = acc.join("db_storage");
                if db.is_dir() {
                    protected_db_paths.push(db);
                }
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    acc.join(r"msg\file"),
                );
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    acc.join(r"msg\video"),
                );
                push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, acc.join("cache"));
                push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, acc.join("temp"));
            }
            if include_global_caches {
                if let Some(ad) = appdata {
                    let base = ad.join(r"Tencent\xwechat");
                    push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join("log"));
                    push_unique_dir(
                        &mut pure_cache_dirs,
                        &mut seen_cache,
                        base.join("crashinfo"),
                    );
                }
            }
        }
        "wxwork" => {
            for acc in &subdirs {
                let name_l = acc
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if is_skip_account_name(&name_l) {
                    continue;
                }
                let data_dir = acc.join("Data");
                if data_dir.is_dir() {
                    protected_db_paths.push(data_dir);
                }
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    acc.join(r"Cache\File"),
                );
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    acc.join(r"Cache\Video"),
                );
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, acc.join("File"));
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, acc.join("Video"));
                push_unique_dir(
                    &mut pure_cache_dirs,
                    &mut seen_cache,
                    acc.join(r"Cache\Temp"),
                );
            }
            if include_global_caches {
                if let Some(ad) = appdata {
                    let base = ad.join(r"Tencent\WXWork");
                    push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join("Log"));
                    push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join("Crash"));
                    push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join("CefCache"));
                }
            }
        }
        "ntqq" => {
            for acc in &subdirs {
                let name_l = acc
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if is_skip_account_name(&name_l) {
                    continue;
                }
                let nt_db = acc.join(r"nt_qq\nt_db");
                if nt_db.is_dir() {
                    protected_db_paths.push(nt_db);
                }
                let legacy_db = acc.join("Msg3.0.db");
                if legacy_db.is_file() {
                    protected_db_paths.push(legacy_db);
                }
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, acc.join("FileRecv"));
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    acc.join(r"nt_qq\nt_data\File"),
                );
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    acc.join(r"nt_qq\nt_data\Video"),
                );
                push_unique_dir(
                    &mut pure_cache_dirs,
                    &mut seen_cache,
                    acc.join(r"nt_qq\nt_temp"),
                );
            }
        }
        "dingtalk" => {
            let root_lower = norm_key(root);
            if root_lower.contains(r"\documents\dingtalk")
                || root_lower.contains(r"\downloads\dingtalk")
            {
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, root.to_path_buf());
            } else {
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    root.join("FileRecv"),
                );
                push_unique_dir(
                    &mut attachment_dirs,
                    &mut seen_attach,
                    root.join("download"),
                );
                let storage = root.join("storage");
                if storage.is_dir() {
                    protected_db_paths.push(storage);
                }
            }
            if include_global_caches {
                if let Some(ad) = appdata {
                    let base = ad.join("DingTalk");
                    for sub in ["Cache", "Code Cache", "GPUCache", "logs"] {
                        push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join(sub));
                    }
                }
            }
        }
        "feishu" => {
            let root_lower = norm_key(root);
            if root_lower.contains(r"\documents\feishu") || root_lower.contains(r"\documents\lark")
            {
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, root.to_path_buf());
            } else {
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, root.join("receive"));
                push_unique_dir(&mut attachment_dirs, &mut seen_attach, root.join("files"));
            }
            if include_global_caches {
                if let Some(ad) = appdata {
                    let base = ad.join("LarkShell");
                    for sub in ["Cache", "Code Cache", "GPUCache", r"sdk_storage\log"] {
                        push_unique_dir(&mut pure_cache_dirs, &mut seen_cache, base.join(sub));
                    }
                }
            }
        }
        _ => {}
    }

    (protected_db_paths, attachment_dirs, pure_cache_dirs)
}

/// Fast discovery of all existing IM attachment directories (no recursive byte sizing)
/// for one-click lossless hardlink deduplication inside `DuplicatesPanel`.
pub fn discover_im_attachment_dirs() -> Vec<String> {
    let roots = discover_im_storage_roots();
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        let (_, attach, _) = collect_layout_for_root(
            &root.app_id,
            Path::new(&root.root_path),
            appdata.as_deref(),
            false,
        );
        for d in attach {
            let key = norm_key(Path::new(&d));
            if seen.insert(key) {
                out.push(d);
            }
        }
    }
    out
}

/// Performs a full read-only, non-hydrating storage audit across all discovered IM apps.
pub fn inspect_im_storage() -> ImStorageAudit {
    let roots = discover_im_storage_roots();
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let sys_drive = system_drive_upper();
    let mut seen_global_apps: HashSet<String> = HashSet::new();
    let mut all_attach_seen: HashSet<String> = HashSet::new();
    let mut all_attachment_dirs: Vec<String> = Vec::new();
    let mut apps: Vec<ImAppSummary> = Vec::new();

    for root in roots {
        let include_global = seen_global_apps.insert(root.app_id.clone());
        let summary = audit_single_root(&root, appdata.as_deref(), include_global, &sys_drive);
        for d in &summary.attachment_dirs {
            if all_attach_seen.insert(norm_key(Path::new(d))) {
                all_attachment_dirs.push(d.clone());
            }
        }
        apps.push(summary);
    }

    apps.sort_by(|a, b| {
        (b.attachment_bytes + b.pure_cache_bytes + b.chat_db_protected_bytes)
            .cmp(&(a.attachment_bytes + a.pure_cache_bytes + a.chat_db_protected_bytes))
    });

    let total_protected_db_bytes = apps.iter().map(|a| a.chat_db_protected_bytes).sum();
    let total_attachment_bytes = apps.iter().map(|a| a.attachment_bytes).sum();
    let total_pure_cache_bytes = apps.iter().map(|a| a.pure_cache_bytes).sum();

    ImStorageAudit {
        apps,
        total_protected_db_bytes,
        total_attachment_bytes,
        total_pure_cache_bytes,
        all_attachment_dirs,
    }
}

fn audit_single_root(
    root: &ImStorageRoot,
    appdata: Option<&Path>,
    include_global_caches: bool,
    sys_drive: &str,
) -> ImAppSummary {
    let root_path = Path::new(&root.root_path);
    let (db_paths, attachment_dirs, pure_cache_dirs) =
        collect_layout_for_root(&root.app_id, root_path, appdata, include_global_caches);

    let chat_db_protected_bytes: u64 = db_paths.iter().map(|p| path_bytes_no_hydrate(p)).sum();
    let attachment_bytes: u64 = attachment_dirs
        .iter()
        .map(|p| path_bytes_no_hydrate(Path::new(p)))
        .sum();
    let pure_cache_bytes: u64 = pure_cache_dirs
        .iter()
        .map(|p| path_bytes_no_hydrate(Path::new(p)))
        .sum();

    ImAppSummary {
        app_id: root.app_id.clone(),
        app_name_zh: root.app_name_zh.clone(),
        app_name_en: root.app_name_en.clone(),
        root_path: root.root_path.clone(),
        chat_db_protected_bytes,
        attachment_dirs,
        attachment_bytes,
        pure_cache_dirs,
        pure_cache_bytes,
        is_on_system_drive: is_on_system_drive(root_path, sys_drive),
    }
}

/// Non-hydrating recursive byte counter that skips NTFS reparse points & cloud-only placeholders.
fn path_bytes_no_hydrate(root: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return 0;
    };
    if is_reparse_or_cloud(&meta, true) {
        return 0;
    }
    if meta.is_file() {
        return if is_cloud_placeholder(&meta) {
            0
        } else {
            meta.len()
        };
    }
    let mut total = 0u64;
    let mut stack = vec![(root.to_path_buf(), 0u32)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 12 {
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
            if is_reparse_or_cloud(&md, false) {
                continue;
            }
            if md.is_dir() {
                stack.push((p, depth + 1));
            } else if md.is_file() && !is_cloud_placeholder(&md) {
                total = total.saturating_add(md.len());
            }
        }
    }
    total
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

fn is_reparse_or_cloud(md: &std::fs::Metadata, allow_root_junction: bool) -> bool {
    if allow_root_junction {
        return false;
    }
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (md.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wechat_xwechat_and_qq_ini_paths() {
        let docs = Path::new(r"C:\Users\alice\Documents");
        assert_eq!(
            parse_wechat_root_value("MyDocument:\r\n", Some(docs), "WeChat Files"),
            Some(PathBuf::from(r"C:\Users\alice\Documents\WeChat Files"))
        );
        assert_eq!(
            parse_wechat_root_value(r"D:\ChatData\WeChat Files", Some(docs), "WeChat Files"),
            Some(PathBuf::from(r"D:\ChatData\WeChat Files"))
        );
        assert_eq!(
            parse_xwechat_ini_root("save_path=D:\\Data\\xwechat_files\n", Some(docs)),
            Some(PathBuf::from(r"D:\Data\xwechat_files"))
        );
        assert_eq!(
            parse_qq_userdata_ini_root(
                "[UserDataSet]\r\nUserDataSavePathType=2\r\nUserDataSavePath=E:\\QQData\\Tencent Files\r\n",
                Some(docs),
            ),
            Some(PathBuf::from(r"E:\QQData\Tencent Files"))
        );
        assert_eq!(
            parse_qq_userdata_ini_root(
                "[UserDataSet]\r\nUserDataSavePathType=1\r\nUserDataSavePath=\r\n",
                Some(docs),
            ),
            Some(PathBuf::from(r"C:\Users\alice\Documents\Tencent Files"))
        );
    }

    #[test]
    fn audits_synthetic_wechat_xwechat_and_ntqq_layouts_separating_protected_db() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-im-audit-{}", uuid::Uuid::new_v4()));

        // WeChat classic on synthetic root
        let wc_root = base.join("WeChat Files");
        std::fs::create_dir_all(wc_root.join(r"wxid_demo\Msg")).unwrap();
        std::fs::create_dir_all(wc_root.join(r"wxid_demo\FileStorage\File\2026-12")).unwrap();
        std::fs::create_dir_all(wc_root.join(r"wxid_demo\FileStorage\Cache")).unwrap();
        std::fs::write(wc_root.join(r"wxid_demo\Msg\MSG0.db"), vec![1u8; 4096]).unwrap();
        std::fs::write(
            wc_root.join(r"wxid_demo\FileStorage\File\2026-12\plan.pdf"),
            vec![2u8; 2048],
        )
        .unwrap();
        std::fs::write(
            wc_root.join(r"wxid_demo\FileStorage\Cache\thumb.tmp"),
            vec![3u8; 512],
        )
        .unwrap();

        let summary = audit_single_root(
            &ImStorageRoot {
                app_id: "wechat".into(),
                app_name_zh: "微信".into(),
                app_name_en: "WeChat".into(),
                root_path: wc_root.to_string_lossy().to_string(),
                source: "config_ini".into(),
            },
            None,
            false,
            "C:",
        );
        assert_eq!(summary.chat_db_protected_bytes, 4096);
        assert_eq!(summary.attachment_bytes, 2048);
        assert_eq!(summary.pure_cache_bytes, 512);
        assert_eq!(summary.attachment_dirs.len(), 1);
        assert!(summary.attachment_dirs[0].ends_with(r"FileStorage\File"));

        // WeChat 4.0+ (xwechat)
        let xw_root = base.join("xwechat_files");
        std::fs::create_dir_all(xw_root.join(r"wxid_40\db_storage")).unwrap();
        std::fs::create_dir_all(xw_root.join(r"wxid_40\msg\video")).unwrap();
        std::fs::write(
            xw_root.join(r"wxid_40\db_storage\message.db"),
            vec![4u8; 1024],
        )
        .unwrap();
        std::fs::write(xw_root.join(r"wxid_40\msg\video\clip.mp4"), vec![5u8; 3000]).unwrap();
        let xw_sum = audit_single_root(
            &ImStorageRoot {
                app_id: "xwechat".into(),
                app_name_zh: "微信 4.0+".into(),
                app_name_en: "WeChat 4.0+".into(),
                root_path: xw_root.to_string_lossy().to_string(),
                source: "config_ini".into(),
            },
            None,
            false,
            "D:",
        );
        assert_eq!(xw_sum.chat_db_protected_bytes, 1024);
        assert_eq!(xw_sum.attachment_bytes, 3000);

        // NTQQ
        let qq_root = base.join("Tencent Files");
        std::fs::create_dir_all(qq_root.join(r"123456\nt_qq\nt_db")).unwrap();
        std::fs::create_dir_all(qq_root.join(r"123456\FileRecv")).unwrap();
        std::fs::write(
            qq_root.join(r"123456\nt_qq\nt_db\nt_msg.db"),
            vec![6u8; 777],
        )
        .unwrap();
        std::fs::write(qq_root.join(r"123456\FileRecv\spec.docx"), vec![7u8; 888]).unwrap();
        let qq_sum = audit_single_root(
            &ImStorageRoot {
                app_id: "ntqq".into(),
                app_name_zh: "QQ / NTQQ".into(),
                app_name_en: "QQ / NTQQ".into(),
                root_path: qq_root.to_string_lossy().to_string(),
                source: "config_ini".into(),
            },
            None,
            false,
            "C:",
        );
        assert_eq!(qq_sum.chat_db_protected_bytes, 777);
        assert_eq!(qq_sum.attachment_bytes, 888);

        let _ = std::fs::remove_dir_all(&base);
    }
}
