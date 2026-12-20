use crate::quarantine::safe_remove_tree_no_follow;
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecycleBinEntry {
    pub index_path: String,
    pub content_path: String,
    pub original_path: String,
    pub original_size_bytes: u64,
    pub deleted_at: DateTime<Utc>,
    pub format_version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecycleBinQuotaInfo {
    pub drive_root: String,
    pub max_capacity_bytes: u64,
    pub current_used_bytes: u64,
    pub current_item_count: u64,
    pub remaining_bytes: u64,
    pub nuke_on_delete_enabled: bool,
    pub quota_verified: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecycleOutcome {
    Recycled,
    Skipped,
    Unverified,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecycleBinPurgeReport {
    pub purged_count: usize,
    pub failed_count: usize,
    /// Legacy field, the original logical size, not a free-space observation.
    pub freed_bytes_estimate: u64,
    #[serde(default)]
    pub actual_freed_bytes: Option<i64>,
    pub errors: Vec<String>,
}

/// Parses Windows `$Recycle.Bin\<SID>\$I*` binary metadata files
/// (supports Vista/Win7 v1 fixed 544-byte format and Win10/11 v2 dynamic UTF-16 length format).
pub fn parse_recycle_bin_index(index_path: &Path, bytes: &[u8]) -> Option<RecycleBinEntry> {
    if bytes.len() < 26 || bytes.len() > 65_568 {
        return None;
    }

    let version = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    let size_raw = i64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let ft_raw = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    if size_raw < 0 {
        return None;
    }

    let (offset, byte_len) = match version {
        1 => {
            if bytes.len() != 544 {
                return None;
            }
            (24usize, 520usize)
        }
        2 => {
            if bytes.len() < 30 {
                return None;
            }
            let char_len = u32::from_le_bytes(bytes[24..28].try_into().ok()?) as usize;
            if char_len == 0 || char_len > 32_768 || 28 + char_len * 2 > bytes.len() {
                return None;
            }
            (28usize, char_len * 2)
        }
        _ => return None,
    };

    let u16s: Vec<u16> = bytes[offset..offset + byte_len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let nul_pos = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
    let original_path = String::from_utf16(&u16s[..nul_pos]).ok()?;
    if original_path.is_empty() {
        return None;
    }

    let deleted_at = filetime_to_utc(ft_raw)?;
    let suffix = index_path.file_name()?.to_str()?.strip_prefix("$I")?;
    if suffix.is_empty() || suffix.contains(':') {
        return None;
    }
    let content_name = format!("$R{suffix}");
    let content_path = index_path
        .parent()
        .map(|p| p.join(&content_name))
        .unwrap_or_else(|| content_name.into());

    Some(RecycleBinEntry {
        index_path: index_path.to_string_lossy().to_string(),
        content_path: content_path.to_string_lossy().to_string(),
        original_path,
        original_size_bytes: size_raw as u64,
        deleted_at,
        format_version: version,
    })
}

/// Lists all Recycle Bin entries belonging to the current Windows user SID on `drive` (e.g. "C:").
pub fn list_user_recycle_bin(drive: &str) -> Vec<RecycleBinEntry> {
    let Some(sid) = current_user_sid() else {
        return Vec::new();
    };
    let letter = drive
        .trim()
        .chars()
        .next()
        .unwrap_or('C')
        .to_ascii_uppercase();
    let bin_dir = PathBuf::from(format!(r"{letter}:\$Recycle.Bin\{sid}"));
    let Ok(rd) = std::fs::read_dir(&bin_dir) else {
        return Vec::new();
    };

    let index_files: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("$I") {
                Some(entry.path())
            } else {
                None
            }
        })
        .collect();

    let mut entries: Vec<RecycleBinEntry> = if index_files.len() > 32 {
        index_files
            .par_iter()
            .filter_map(|p| available_entry(p))
            .collect()
    } else {
        index_files
            .iter()
            .filter_map(|p| available_entry(p))
            .collect()
    };

    entries.sort_by_key(|entry| std::cmp::Reverse(entry.deleted_at));
    entries
}

fn available_entry(index: &Path) -> Option<RecycleBinEntry> {
    let meta = std::fs::symlink_metadata(index).ok()?;
    if !meta.is_file()
        || meta.len() > 28 + 65_536
        || cleandisk_core::reparse::is_cleanup_reparse(&meta)
    {
        return None;
    }
    let entry = parse_recycle_bin_index(index, &std::fs::read(index).ok()?)?;
    let content = std::fs::symlink_metadata(&entry.content_path).ok()?;
    (!cleandisk_core::reparse::is_cleanup_reparse(&content)
        && (content.is_dir() || content.len() == entry.original_size_bytes))
        .then_some(entry)
}

/// Surgically purges ONLY the selected Recycle Bin entries.
/// Invariant (from xfc-disk-doctor Pitfall #6):
/// Re-verifies `$I*` unchanged -> removes `$R*` content safely (never following junctions) ->
/// confirms `$R*` is completely gone -> ONLY THEN removes `$I*` index!
pub fn purge_recycle_bin_entries(index_paths: &[String]) -> RecycleBinPurgeReport {
    let mut purged = 0usize;
    let mut failed = 0usize;
    let mut freed = 0u64;
    let mut errors = Vec::new();
    let sid = current_user_sid();
    let mut samples = std::collections::BTreeMap::new();
    let mut changed = std::collections::HashSet::new();
    for idx_str in index_paths {
        let idx_path = PathBuf::from(idx_str);
        let eligible = cleandisk_core::volume::normalize_drive_root(idx_str)
            .zip(sid.as_deref())
            .filter(|(root, sid)| {
                let dir = Path::new(root).join("$Recycle.Bin").join(sid);
                idx_path.parent() == Some(&dir)
                    && cleandisk_core::reparse::has_plain_cleanup_ancestry(&idx_path)
            });
        let Some((root, _)) = eligible else {
            failed += 1;
            errors.push(format!("Outside the current user's Recycle Bin: {idx_str}"));
            continue;
        };
        samples
            .entry(root.clone())
            .or_insert_with(|| cleandisk_core::volume::sample_space(&root));
        // Retain the same index handle until its corresponding data is gone.
        let Ok(index) = crate::quarantine::CheckedFile::open(&idx_path) else {
            failed += 1;
            errors.push(format!("Cannot lock Recycle Bin index: {idx_str}"));
            continue;
        };
        let Some(entry) = available_entry(&idx_path) else {
            failed += 1;
            errors.push(format!("Unavailable Recycle Bin item: {idx_str}"));
            continue;
        };
        let content = PathBuf::from(&entry.content_path);
        let remove_content = || -> Result<(), String> {
            if content.is_dir() {
                return safe_remove_tree_no_follow(&content).map_err(|e| e.to_string());
            }
            let file = crate::quarantine::CheckedFile::open(&content)?;
            if file.file().metadata().map_err(|e| e.to_string())?.len() != entry.original_size_bytes
            {
                return Err("Recycle Bin content size changed".into());
            }
            file.remove()
        };
        if let Err(e) = remove_content() {
            failed += 1;
            errors.push(format!(
                "Retained $I index because $R content could not be deleted ({}): {e}",
                entry.original_path
            ));
            continue;
        }
        if !matches!(content.try_exists(), Ok(false)) {
            failed += 1;
            errors.push(format!(
                "Retained $I index because $R still exists after removal: {}",
                entry.content_path
            ));
            continue;
        }

        changed.insert(root);
        match index.remove() {
            Ok(()) => {
                purged += 1;
                freed = freed.saturating_add(entry.original_size_bytes);
            }
            Err(e) => {
                failed += 1;
                errors.push(format!("Content purged but failed to remove $I index: {e}"));
            }
        }
    }

    let readings: Vec<_> = changed
        .iter()
        .map(|root| {
            (
                samples[root].as_ref(),
                cleandisk_core::volume::sample_space(root),
            )
        })
        .collect();
    let actual_freed_bytes =
        cleandisk_core::volume::source_space_delta(readings.iter().map(|(a, b)| (*a, b.as_ref())));
    RecycleBinPurgeReport {
        actual_freed_bytes,
        purged_count: purged,
        failed_count: failed,
        freed_bytes_estimate: freed,
        errors,
    }
}

/// Queries current Recycle Bin usage and configured maximum quota for `drive` before sending items.
#[cfg(windows)]
pub fn check_recycle_bin_quota(drive: &str) -> RecycleBinQuotaInfo {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};

    let letter = drive
        .trim()
        .chars()
        .next()
        .unwrap_or('C')
        .to_ascii_uppercase();
    let root = format!(r"{letter}:\");
    let wide: Vec<u16> = std::ffi::OsStr::new(&root)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    let usage_verified = unsafe { SHQueryRecycleBinW(PCWSTR(wide.as_ptr()), &mut info) }.is_ok();
    let used = info.i64Size.max(0) as u64;
    let items = info.i64NumItems.max(0) as u64;

    let configured_quota = read_bitbucket_volume_quota(&root);
    let (max_bytes, nuke) = configured_quota.unwrap_or_else(|| {
        // Fallback estimate: 5% of volume total size if not customized in Registry
        let fallback = cleandisk_core::probe_volume_info(&root)
            .map(|v| v.total_bytes / 20)
            .unwrap_or(10 * 1024 * 1024 * 1024);
        (fallback, false)
    });

    RecycleBinQuotaInfo {
        drive_root: root,
        max_capacity_bytes: max_bytes,
        current_used_bytes: used,
        current_item_count: items,
        remaining_bytes: max_bytes.saturating_sub(used),
        nuke_on_delete_enabled: nuke,
        quota_verified: usage_verified && configured_quota.is_some(),
    }
}

#[cfg(not(windows))]
pub fn check_recycle_bin_quota(drive: &str) -> RecycleBinQuotaInfo {
    RecycleBinQuotaInfo {
        drive_root: drive.to_string(),
        max_capacity_bytes: 0,
        current_used_bytes: 0,
        current_item_count: 0,
        remaining_bytes: 0,
        nuke_on_delete_enabled: false,
        quota_verified: false,
    }
}

pub fn preflight_recycle_bin(drive: &str, estimated_bytes: u64) -> Result<(), String> {
    let quota = check_recycle_bin_quota(drive);
    if !quota.quota_verified {
        return Err(format!(
            "Could not verify the Recycle Bin quota for {drive}. Choose a quarantine vault."
        ));
    }
    if quota.nuke_on_delete_enabled {
        return Err(format!(
            "Recycling is disabled on {drive}. Choose a quarantine vault."
        ));
    }
    if estimated_bytes > quota.remaining_bytes {
        return Err(format!(
            "Insufficient Recycle Bin quota on {drive}. Choose a quarantine vault."
        ));
    }
    Ok(())
}

/// Returns one result per path. Only a verified Shell receipt counts as recycled.
#[cfg(windows)]
pub fn send_to_recycle_bin_checked(
    drive: &str,
    paths: &[PathBuf],
    total_estimated_bytes: u64,
) -> Result<Vec<RecycleOutcome>, String> {
    use crate::recycle_sink::{RecycleReceipt, RecycleSink};
    use std::sync::{Arc, Mutex};
    use windows::core::HSTRING;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
        SHCreateItemFromParsingName, FILEOPERATION_FLAGS, FOFX_ADDUNDORECORD, FOFX_EARLYFAILURE,
        FOFX_RECYCLEONDELETE, FOF_NOERRORUI, FOF_NO_CONNECTED_ELEMENTS, FOF_SILENT,
        FOF_WANTNUKEWARNING,
    };

    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if paths.iter().any(|path| {
        cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy()).as_deref()
            != Some(drive)
    }) {
        return Err("Recycle Bin batch contains an item from another volume".into());
    }
    preflight_recycle_bin(drive, total_estimated_bytes)?;

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|err| err.to_string())?;
        struct ComGuard;
        impl Drop for ComGuard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        let _com = ComGuard;

        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance(IFileOperation) failed: {e}"))?;

        let flags = FILEOPERATION_FLAGS(
            FOFX_RECYCLEONDELETE.0
                | FOFX_ADDUNDORECORD.0
                | FOFX_EARLYFAILURE.0
                | FOF_WANTNUKEWARNING.0
                | FOF_SILENT.0
                | FOF_NO_CONNECTED_ELEMENTS.0
                | FOF_NOERRORUI.0,
        );
        op.SetOperationFlags(flags)
            .map_err(|e| format!("SetOperationFlags failed: {e}"))?;

        let mut receipts = Vec::with_capacity(paths.len());
        for p in paths {
            let hstr = HSTRING::from(p.as_os_str());
            let item: IShellItem = SHCreateItemFromParsingName(&hstr, None)
                .map_err(|err| format!("Could not queue {}: {err}", p.display()))?;
            let receipt = Arc::new(Mutex::new(RecycleReceipt::default()));
            let sink: IFileOperationProgressSink =
                RecycleSink(receipt.clone(), item.clone()).into();
            op.DeleteItem(&item, &sink)
                .map_err(|err| format!("Could not queue {}: {err}", p.display()))?;
            receipts.push(receipt);
        }

        let performed = op.PerformOperations();
        let aborted = op.GetAnyOperationsAborted();
        let interrupted = performed.is_err() || aborted.is_ok_and(|value| value.as_bool());
        Ok(receipts
            .iter()
            .map(|receipt| {
                let receipt = receipt.lock().unwrap();
                receipt
                    .outcome
                    .unwrap_or(if interrupted && !receipt.started {
                        RecycleOutcome::Skipped
                    } else {
                        RecycleOutcome::Unverified
                    })
            })
            .collect())
    }
}

#[cfg(not(windows))]
pub fn send_to_recycle_bin_checked(
    _drive: &str,
    _paths: &[PathBuf],
    _total_estimated_bytes: u64,
) -> Result<Vec<RecycleOutcome>, String> {
    Err("Recycle Bin API is only available on Windows".into())
}

#[cfg(windows)]
fn read_bitbucket_volume_quota(root: &str) -> Option<(u64, bool)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
        REG_VALUE_TYPE,
    };

    let wide_root: Vec<u16> = std::ffi::OsStr::new(root)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut vol_guid = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide_root.as_ptr()), &mut vol_guid) }.ok()?;
    let end = vol_guid
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(vol_guid.len());
    let guid_full = String::from_utf16_lossy(&vol_guid[..end]);
    let guid_brace = guid_full
        .trim_start_matches(r"\\?\Volume")
        .trim_end_matches('\\');

    let subkey = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid_brace}"
    );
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

    let read_dword = |name: &str| -> Option<u32> {
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut vt = REG_VALUE_TYPE::default();
        let mut val = 0u32;
        let mut len = 4u32;
        let r = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(w.as_ptr()),
                None,
                Some(&mut vt),
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut len),
            )
        };
        if r.is_ok() && vt == REG_DWORD {
            Some(val)
        } else {
            None
        }
    };

    let max_mb = read_dword("MaxCapacity");
    let nuke = read_dword("NukeOnDelete").unwrap_or(0) != 0;
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    max_mb.map(|mb| (mb as u64 * 1024 * 1024, nuke))
}

#[cfg(windows)]
fn current_user_sid() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let res = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        res.ok()?;

        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut str_sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut str_sid).ok()?;
        let mut len = 0usize;
        while *str_sid.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(str_sid.0, len);
        let s = String::from_utf16_lossy(slice);
        let _ = LocalFree(HLOCAL(str_sid.0 as *mut _));
        Some(s)
    }
}

#[cfg(not(windows))]
fn current_user_sid() -> Option<String> {
    None
}

fn filetime_to_utc(ft: u64) -> Option<DateTime<Utc>> {
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    if ft < EPOCH_DIFF {
        return None;
    }
    let unix_100ns = ft - EPOCH_DIFF;
    let secs = (unix_100ns / 10_000_000) as i64;
    let nsecs = ((unix_100ns % 10_000_000) * 100) as u32;
    DateTime::from_timestamp(secs, nsecs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "Touches Windows Recycle Bin with a newly generated synthetic file"]
    fn shell_recycle_reports_a_restorable_synthetic_file() {
        let nonce = uuid::Uuid::new_v4().to_string();
        let sandbox = std::env::temp_dir().join(format!("cleandisk-recycle-{}", nonce));
        let drive =
            cleandisk_core::volume::normalize_drive_root(&sandbox.to_string_lossy()).unwrap();
        preflight_recycle_bin(&drive, nonce.len() as u64).unwrap();
        std::fs::create_dir(&sandbox).unwrap();
        let fixture = sandbox.join("test.txt");
        std::fs::write(&fixture, &nonce).unwrap();
        let result =
            send_to_recycle_bin_checked(&drive, std::slice::from_ref(&fixture), nonce.len() as u64);
        let entry = list_user_recycle_bin(&drive).into_iter().find(|item| {
            Path::new(&item.original_path) == fixture
                && std::fs::read(&item.content_path).is_ok_and(|bytes| bytes == nonce.as_bytes())
        });
        let has_receipt = entry.is_some();
        if let Some(entry) = entry {
            let report = purge_recycle_bin_entries(&[entry.index_path]);
            assert_eq!(report.purged_count, 1, "{}", report.errors.join(" | "));
        }
        if std::fs::read(&fixture).is_ok_and(|bytes| bytes == nonce.as_bytes()) {
            std::fs::remove_file(&fixture).unwrap();
        }
        std::fs::remove_dir(&sandbox).unwrap();
        assert_eq!(result.unwrap(), vec![RecycleOutcome::Recycled]);
        assert!(
            has_receipt,
            "Windows could not locate the matching test item"
        );
    }

    #[test]
    fn parses_win10_win11_v2_recycle_bin_index() {
        let orig = r"C:\Users\dev\AppData\Local\Temp\old.etl";
        let utf16: Vec<u16> = orig.encode_utf16().chain(std::iter::once(0)).collect();
        let mut buf = Vec::new();
        buf.extend_from_slice(&2u64.to_le_bytes());
        buf.extend_from_slice(&4096i64.to_le_bytes());
        let ft = (1_767_225_600u64 * 10_000_000) + 116_444_736_000_000_000;
        buf.extend_from_slice(&ft.to_le_bytes());
        buf.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
        for w in utf16 {
            buf.extend_from_slice(&w.to_le_bytes());
        }

        let root = std::env::temp_dir().join(format!("cd-bin-index-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let index = root.join("$ITEST.etl");
        let data = root.join("$RTEST.etl");
        std::fs::write(&index, &buf).unwrap();
        assert!(available_entry(&index).is_none());
        std::fs::write(&data, [0; 9]).unwrap();
        assert!(available_entry(&index).is_none());
        assert!(parse_recycle_bin_index(Path::new("$Iitem:stream"), &buf).is_none());
        std::fs::write(&data, [0; 4096]).unwrap();
        assert!(available_entry(&index).is_some());
        let report = purge_recycle_bin_entries(&[index.to_string_lossy().into_owned()]);
        assert_eq!((report.purged_count, report.failed_count), (0, 1));
        assert_eq!(report.actual_freed_bytes, None);
        assert_eq!(report.freed_bytes_estimate, 0);
        assert!(index.exists() && data.exists());
        std::fs::remove_file(index).unwrap();
        std::fs::remove_file(data).unwrap();
        std::fs::remove_dir(root).unwrap();

        let entry =
            parse_recycle_bin_index(Path::new(r"C:\$Recycle.Bin\S-1-5-21\$IABCDEF.etl"), &buf)
                .expect("must parse v2 $I index");
        assert_eq!(entry.original_path, orig);
        assert_eq!(entry.original_size_bytes, 4096);
        assert_eq!(entry.format_version, 2);
        assert!(entry.content_path.ends_with("$RABCDEF.etl"));
    }
}
