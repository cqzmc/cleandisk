use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DehydrationReport {
    pub root_path: String,
    pub dry_run: bool,
    pub eligible_files: usize,
    pub dehydrated_files: usize,
    pub skipped_pinned_files: usize,
    pub skipped_already_cloud: usize,
    pub failed_files: usize,
    pub reclaimable_bytes: u64,
    pub sample_paths: Vec<String>,
    pub errors: Vec<String>,
}

/// Safely frees local C: space inside an active OneDrive sync folder WITHOUT DELETING ANY FILES!
/// Uses Windows Cloud Files attribute transition (`FILE_ATTRIBUTE_UNPINNED` = 0x0010_0000,
/// clearing `FILE_ATTRIBUTE_PINNED` = 0x0008_0000 via `SetFileAttributesW` — identical to Explorer's
/// "Free up space" / `attrib +U -P`), causing Windows Cloud Filter (`cldflt.sys`) to convert
/// cold hydrated copies back into 0-byte on-demand placeholders with 100% cloud data preserved.
pub fn dehydrate_onedrive_folder(
    root: &Path,
    min_age_days: u64,
    dry_run: bool,
) -> Result<DehydrationReport, String> {
    if !root.is_dir() {
        return Err(format!(
            "OneDrive folder does not exist: {}",
            root.display()
        ));
    }

    let root_lower = root.to_string_lossy().to_ascii_lowercase();
    if !root_lower.contains("onedrive") {
        return Err("Safety guard: cloud dehydration is restricted to OneDrive sync roots".into());
    }

    let cutoff = SystemTime::from(Utc::now() - Duration::days(min_age_days as i64));
    let mut eligible = 0usize;
    let mut dehydrated = 0usize;
    let mut skipped_pinned = 0usize;
    let mut skipped_cloud = 0usize;
    let mut failed = 0usize;
    let mut bytes = 0u64;
    let mut samples = Vec::new();
    let mut errors = Vec::new();

    let mut stack = vec![(root.to_path_buf(), 0u32)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 14 {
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
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    let attrs = md.file_attributes();
                    const ATTR_OFFLINE: u32 = 0x0000_1000;
                    const ATTR_RECALL_DATA: u32 = 0x0040_0000;
                    const ATTR_PINNED: u32 = 0x0008_0000;
                    const ATTR_UNPINNED: u32 = 0x0010_0000;

                    if (attrs & (ATTR_OFFLINE | ATTR_RECALL_DATA)) != 0 {
                        skipped_cloud += 1;
                        continue;
                    }
                    if (attrs & ATTR_PINNED) != 0 {
                        // Respect user's explicit "Always keep on this device" pin!
                        skipped_pinned += 1;
                        continue;
                    }
                    if md.modified().map(|m| m >= cutoff).unwrap_or(true) {
                        continue;
                    }

                    let file_len = md.len();
                    if file_len == 0 {
                        continue;
                    }
                    eligible += 1;
                    bytes += file_len;
                    if samples.len() < 15 {
                        samples.push(p.to_string_lossy().to_string());
                    }

                    if !dry_run {
                        let new_attrs = (attrs & !ATTR_PINNED) | ATTR_UNPINNED;
                        match set_win32_file_attributes(&p, new_attrs) {
                            Ok(()) => dehydrated += 1,
                            Err(e) => {
                                failed += 1;
                                if errors.len() < 10 {
                                    errors.push(format!("{}: {e}", p.display()));
                                }
                            }
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    let _ = (
                        cutoff,
                        &mut eligible,
                        &mut bytes,
                        &mut dehydrated,
                        &mut skipped_pinned,
                        &mut skipped_cloud,
                        &mut failed,
                        &mut samples,
                        &mut errors,
                    );
                }
            }
        }
    }

    Ok(DehydrationReport {
        root_path: root.to_string_lossy().to_string(),
        dry_run,
        eligible_files: eligible,
        dehydrated_files: dehydrated,
        skipped_pinned_files: skipped_pinned,
        skipped_already_cloud: skipped_cloud,
        failed_files: failed,
        reclaimable_bytes: bytes,
        sample_paths: samples,
        errors,
    })
}

#[cfg(windows)]
fn set_win32_file_attributes(path: &Path, attrs: u32) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_FLAGS_AND_ATTRIBUTES};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }
        .map_err(|e| e.to_string())
}
