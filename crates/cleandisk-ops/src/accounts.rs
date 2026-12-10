use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutlookStoreAudit {
    pub path: String,
    pub file_name: String,
    pub kind: String, // "ost" | "pst" | "nst"
    pub size_bytes: u64,
    pub modified_at: Option<DateTime<Utc>>,
    pub is_protected_pst: bool,
    pub likely_orphan: bool,
    pub recommendation_en: String,
    pub recommendation_zh: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OneDriveFolderAudit {
    pub path: String,
    pub account_email: Option<String>,
    pub is_registered_active: bool,
    pub has_cloud_reparse_tag: bool,
    pub apparent_bytes: u64,
    pub ondisk_bytes: u64,
    pub cloud_only_files: u64,
    pub local_hydrated_files: u64,
    pub recommendation_en: String,
    pub recommendation_zh: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfileAudit {
    pub sid: String,
    pub profile_path: String,
    pub username: String,
    pub exists_on_disk: bool,
    pub is_current_user: bool,
    pub is_special_system: bool,
    pub is_loaded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountsAuditReport {
    pub outlook_profiles: Vec<String>,
    pub outlook_stores: Vec<OutlookStoreAudit>,
    pub onedrive_folders: Vec<OneDriveFolderAudit>,
    pub user_profiles: Vec<UserProfileAudit>,
    pub wam_cache_bytes: u64,
}

/// Strictly read-only diagnostic audit for Microsoft 365 multi-account leftovers
/// (Outlook .ost/.pst, OneDrive active vs orphaned sync folders, WAM caches, and Windows User Profiles).
pub fn inspect_ms365_and_profiles() -> AccountsAuditReport {
    let outlook_profiles = read_outlook_profile_names();
    let outlook_stores = inspect_outlook_stores();
    let onedrive_folders = inspect_onedrive_folders();
    let user_profiles = inspect_user_profiles();
    let wam_cache_bytes = measure_wam_caches();

    AccountsAuditReport {
        outlook_profiles,
        outlook_stores,
        onedrive_folders,
        user_profiles,
        wam_cache_bytes,
    }
}

fn inspect_outlook_stores() -> Vec<OutlookStoreAudit> {
    let mut out = Vec::new();
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return out;
    };
    let dir = PathBuf::from(local).join("Microsoft").join("Outlook");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    let stale_cutoff = Utc::now() - Duration::days(30);

    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "ost" | "pst" | "nst") {
            continue;
        }
        let Ok(meta) = p.metadata() else {
            continue;
        };
        let modified_at: Option<DateTime<Utc>> = meta.modified().ok().map(DateTime::<Utc>::from);
        let is_protected_pst = ext == "pst";
        let likely_orphan =
            !is_protected_pst && modified_at.map(|m| m < stale_cutoff).unwrap_or(false);

        let (rec_en, rec_zh) = if is_protected_pst {
            (
                "L0 PROTECTED: Local Outlook archive (.pst). Deleting permanently loses emails."
                    .to_string(),
                "L0 永久保护：Outlook 本地邮件归档 (.pst)，删除将永久丢失邮件，绝不可删！"
                    .to_string(),
            )
        } else if likely_orphan {
            (
                "No writes in >30 days. Likely orphaned cache from a removed/previous account; verify Outlook Profiles then quarantine.".to_string(),
                "超过 30 天未写入，疑似他人或已移除账号的孤儿缓存；核对 Outlook 配置后可安全隔离。".to_string(),
            )
        } else {
            (
                "Active Exchange offline cache. Shrink via Outlook Sync Slider (e.g. 3 months) instead of deleting.".to_string(),
                "当前活跃 Exchange 离线缓存。建议在 Outlook 内将同步范围缩短为 3 个月，勿直接强删。".to_string(),
            )
        };

        out.push(OutlookStoreAudit {
            path: p.to_string_lossy().to_string(),
            file_name: p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            kind: ext,
            size_bytes: meta.len(),
            modified_at,
            is_protected_pst,
            likely_orphan,
            recommendation_en: rec_en,
            recommendation_zh: rec_zh,
        });
    }

    out.sort_by_key(|item| std::cmp::Reverse(item.size_bytes));
    out
}

fn inspect_onedrive_folders() -> Vec<OneDriveFolderAudit> {
    let mut out = Vec::new();
    let registered = read_onedrive_registered_accounts();
    let active_paths_lower: HashSet<String> = registered
        .iter()
        .map(|(folder, _)| folder.trim_end_matches('\\').to_ascii_lowercase())
        .collect();

    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let user_root = PathBuf::from(profile);
        if let Ok(rd) = std::fs::read_dir(&user_root) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("onedrive") && entry.path().is_dir() {
                    candidate_dirs.push(entry.path());
                }
            }
        }
    }

    for (folder, _) in &registered {
        let p = PathBuf::from(folder);
        if p.is_dir() && !candidate_dirs.iter().any(|c| c.eq_ignore_ascii_case(&p)) {
            candidate_dirs.push(p);
        }
    }

    for dir in candidate_dirs {
        let key = dir
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_ascii_lowercase();
        let is_registered_active = active_paths_lower.contains(&key);
        let account_email = registered
            .iter()
            .find(|(f, _)| f.trim_end_matches('\\').eq_ignore_ascii_case(&key))
            .and_then(|(_, email)| email.clone());

        let has_cloud_reparse_tag = check_has_cloud_tag(&dir);
        let (app, ondisk, cloud_files, local_files) = measure_cloud_folder_shallow(&dir);

        let (rec_en, rec_zh) = if is_registered_active || has_cloud_reparse_tag {
            if ondisk > 500 * 1024 * 1024 {
                (
                    "Active OneDrive sync root with significant local copies. NEVER delete files; use Cloud Dehydration (Free up space) to reclaim local disk safely.".to_string(),
                    "活跃 OneDrive 同步目录且本地存有实体文件。严禁直接删除（会删云端！），请使用「云端安全脱水」释放本地空间。".to_string(),
                )
            } else {
                (
                    "Active OneDrive sync root — mostly cloud-only placeholders (minimal actual local disk usage).".to_string(),
                    "活跃 OneDrive 同步目录，绝大部分为 0 字节云占位符，实际几乎不占 C 盘（属假警报）。".to_string(),
                )
            }
        } else {
            (
                "Unbound / orphaned OneDrive folder (not linked to any active account in registry). Review contents before archiving or quarantining.".to_string(),
                "已解绑的孤儿 OneDrive 目录（注册表中无对应活跃账号）。人工确认无遗留本地资料后可迁出或隔离。".to_string(),
            )
        };

        out.push(OneDriveFolderAudit {
            path: dir.to_string_lossy().to_string(),
            account_email,
            is_registered_active,
            has_cloud_reparse_tag,
            apparent_bytes: app,
            ondisk_bytes: ondisk,
            cloud_only_files: cloud_files,
            local_hydrated_files: local_files,
            recommendation_en: rec_en,
            recommendation_zh: rec_zh,
        });
    }

    out
}

fn measure_cloud_folder_shallow(root: &Path) -> (u64, u64, u64, u64) {
    let mut app = 0u64;
    let mut ondisk = 0u64;
    let mut cloud = 0u64;
    let mut local = 0u64;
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
            if md.is_dir() {
                stack.push((p, depth + 1));
            } else if md.is_file() {
                let len = md.len();
                app += len;
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    let attrs = md.file_attributes();
                    let is_placeholder = (attrs & 0x0040_1000) != 0;
                    if is_placeholder {
                        cloud += 1;
                    } else {
                        ondisk += len;
                        local += 1;
                    }
                }
                #[cfg(not(windows))]
                {
                    ondisk += len;
                    local += 1;
                }
            }
        }
    }
    (app, ondisk, cloud, local)
}

fn measure_wam_caches() -> u64 {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return 0;
    };
    let base = PathBuf::from(local).join("Microsoft");
    let dirs = [
        base.join("OneAuth"),
        base.join("IdentityCache"),
        base.join("TokenBroker"),
    ];
    let mut total = 0u64;
    for d in dirs {
        if d.is_dir() {
            let mut stack = vec![d];
            while let Some(cur) = stack.pop() {
                if let Ok(rd) = std::fs::read_dir(cur) {
                    for e in rd.flatten() {
                        if let Ok(m) = std::fs::symlink_metadata(e.path()) {
                            if m.is_dir() && !m.file_type().is_symlink() {
                                stack.push(e.path());
                            } else if m.is_file() {
                                total += m.len();
                            }
                        }
                    }
                }
            }
        }
    }
    total
}

#[cfg(windows)]
fn check_has_cloud_tag(dir: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    if let Ok(md) = std::fs::symlink_metadata(dir) {
        if (md.file_attributes() & 0x0400) != 0 {
            if let Some((kind, _)) = cleandisk_core::read_reparse_target(dir) {
                return kind == cleandisk_core::ReparseKind::Cloud;
            }
        }
    }
    false
}

#[cfg(not(windows))]
fn check_has_cloud_tag(_dir: &Path) -> bool {
    false
}

#[cfg(windows)]
fn read_outlook_profile_names() -> Vec<String> {
    enum_subkey_names(
        windows::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Software\Microsoft\Office\16.0\Outlook\Profiles",
    )
}

#[cfg(not(windows))]
fn read_outlook_profile_names() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
fn read_onedrive_registered_accounts() -> Vec<(String, Option<String>)> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    let base = r"Software\Microsoft\OneDrive\Accounts";
    let mut out = Vec::new();
    for sub in enum_subkey_names(HKEY_CURRENT_USER, base) {
        let full = format!(r"{base}\{sub}");
        if let Some(folder) = read_reg_string(HKEY_CURRENT_USER, &full, "UserFolder") {
            let email = read_reg_string(HKEY_CURRENT_USER, &full, "UserEmail");
            if !folder.is_empty() {
                out.push((folder, email));
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn read_onedrive_registered_accounts() -> Vec<(String, Option<String>)> {
    Vec::new()
}

#[cfg(windows)]
fn inspect_user_profiles() -> Vec<UserProfileAudit> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let base = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
    let current_profile = std::env::var("USERPROFILE")
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mut out = Vec::new();
    for sid in enum_subkey_names(HKEY_LOCAL_MACHINE, base) {
        let full = format!(r"{base}\{sid}");
        let Some(raw_path) = read_reg_string(HKEY_LOCAL_MACHINE, &full, "ProfileImagePath") else {
            continue;
        };
        let lower_path = raw_path.to_ascii_lowercase();
        let is_special = sid == "S-1-5-18"
            || sid == "S-1-5-19"
            || sid == "S-1-5-20"
            || sid.starts_with("S-1-5-80-")
            || sid.starts_with("S-1-5-82-")
            || sid.starts_with("S-1-5-90-")
            || sid.len() < 16
            || lower_path.contains(r"\serviceprofiles\");
        let path_obj = PathBuf::from(&raw_path);
        let username = path_obj
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| sid.clone());
        let is_current = raw_path.to_ascii_lowercase() == current_profile;

        let is_loaded = is_profile_hive_loaded(&sid);
        out.push(UserProfileAudit {
            sid,
            profile_path: raw_path,
            username,
            exists_on_disk: path_obj.is_dir(),
            is_current_user: is_current,
            is_special_system: is_special,
            is_loaded,
        });
    }
    out
}

#[cfg(not(windows))]
fn inspect_user_profiles() -> Vec<UserProfileAudit> {
    Vec::new()
}

#[cfg(windows)]
fn enum_subkey_names(hive: windows::Win32::System::Registry::HKEY, subkey: &str) -> Vec<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, KEY_READ,
    };

    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut buf = [0u16; 256];
    loop {
        let mut len = buf.len() as u32;
        if unsafe {
            RegEnumKeyExW(
                hkey,
                idx,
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
        idx += 1;
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    out
}

#[cfg(windows)]
fn read_reg_string(
    hive: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    val_name: &str,
) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ,
        REG_VALUE_TYPE,
    };

    let wide_sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(hive, PCWSTR(wide_sub.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
        return None;
    }

    let wide_val: Vec<u16> = val_name.encode_utf16().chain(std::iter::once(0)).collect();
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
    if res.is_err() {
        return None;
    }
    if (val_type != REG_SZ && val_type != REG_EXPAND_SZ) || len < 2 {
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
pub fn is_profile_hive_loaded(sid: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_USERS, KEY_READ,
    };

    let wide: Vec<u16> = sid.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_USERS, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) }.is_ok() {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        true
    } else {
        false
    }
}

#[cfg(not(windows))]
pub fn is_profile_hive_loaded(_sid: &str) -> bool {
    false
}

trait PathExtEq {
    fn eq_ignore_ascii_case(&self, other: &Path) -> bool;
}
impl PathExtEq for PathBuf {
    fn eq_ignore_ascii_case(&self, other: &Path) -> bool {
        self.to_string_lossy()
            .eq_ignore_ascii_case(&other.to_string_lossy())
    }
}
