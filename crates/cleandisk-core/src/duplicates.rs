//! Fast, low-memory multi-stage duplicate file finder inspired by `fclones` and `czkawka`.
//!
//! Pipeline:
//! 1. Win32 `FindFirstFileExW` enumeration with exact byte-size bucketing (discards unique sizes).
//!    Hard-skips Windows system directories, installed app bundles, cloud-only placeholders,
//!    and NTFS reparse points (never hydrates OneDrive, never touches OS files).
//! 2. Parallel BLAKE3 partial pre-hash (first 4 KiB + last 4 KiB) with bounded worker threads.
//! 3. NTFS hardlink collapse via `GetFileInformationByHandle` (existing hardlinks share 1 physical
//!    copy and are NOT reported as wasted space) + streaming 64 KiB full BLAKE3 verification.
//! 4. Group sorting by reclaimable wasted bytes descending + smart recommended survivor selection.

use crate::model::{is_system_protected_path, CoreError, CoreResult};
use crate::scanner::{lower_current_thread_priority, resolve_worker_threads, ScanCancelToken};
use crate::volume::query_windows_file_id;
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

const PARTIAL_CHUNK_SIZE: usize = 4096;
const STREAM_BUF_SIZE: usize = 256 * 1024;
const CANCEL_CHECK_INTERVAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CACHED_DUPLICATE_HASHES: usize = 8192;

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct DuplicateHashKey {
    file_id: (u32, u64),
    size: u64,
    modified: SystemTime,
    created: SystemTime,
}

fn duplicate_hash_key(file: &File, file_id: Option<(u32, u64)>) -> Option<DuplicateHashKey> {
    let meta = file.metadata().ok()?;
    Some(DuplicateHashKey {
        file_id: file_id?,
        size: meta.len(),
        modified: meta.modified().ok()?,
        created: meta.created().ok()?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum DuplicateFileCategory {
    #[default]
    All,
    Video,
    Image,
    Archive,
    Installer,
    Document,
    Audio,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateScanOptions {
    pub root_paths: Vec<String>,
    /// Supplied by the desktop from the local retention store, never from IPC.
    #[serde(skip)]
    pub excluded_roots: Vec<String>,
    /// Maximum number of subdirectory levels relative to each root.
    #[serde(default)]
    pub max_depth: Option<u32>,
    /// Ignore tiny files below this threshold (default: 1 MiB).
    #[serde(default = "default_min_dup_size")]
    pub min_file_size: u64,
    #[serde(default)]
    pub category: DuplicateFileCategory,
    /// Optional worker thread cap (keeps CPU/IO low when balanced).
    #[serde(default)]
    pub max_threads: Option<usize>,
    #[serde(default = "default_true")]
    pub low_priority: bool,
    /// Maximum duplicate groups returned to keep UI snappy.
    #[serde(default = "default_max_groups")]
    pub max_groups: usize,
}

fn default_min_dup_size() -> u64 {
    1024 * 1024 // 1 MiB
}

fn default_true() -> bool {
    true
}

fn default_max_groups() -> usize {
    500
}

impl Default for DuplicateScanOptions {
    fn default() -> Self {
        Self {
            root_paths: Vec::new(),
            excluded_roots: Vec::new(),
            max_depth: None,
            min_file_size: default_min_dup_size(),
            category: DuplicateFileCategory::All,
            max_threads: None,
            low_priority: true,
            max_groups: default_max_groups(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateScanProgress {
    pub stage: String,
    pub scanned_files: u64,
    pub candidate_files: u64,
    pub hashed_files: u64,
    pub elapsed_ms: u64,
}

pub type DuplicateProgressCallback = Arc<dyn Fn(DuplicateScanProgress) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateFileItem {
    pub path: String,
    pub name: String,
    pub dir_path: String,
    pub size_bytes: u64,
    pub modified_at: Option<DateTime<Utc>>,
    pub keep_recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroup {
    pub hash: String,
    pub size_bytes: u64,
    pub wasted_bytes: u64,
    pub extension: String,
    pub same_volume: bool,
    pub files: Vec<DuplicateFileItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateScanReport {
    pub scanned_roots: Vec<String>,
    pub duration_ms: u64,
    pub total_files_seen: u64,
    pub skipped_protected_or_cloud: u64,
    pub hardlink_collapsed: u64,
    pub group_count: usize,
    pub duplicate_file_count: usize,
    pub total_wasted_bytes: u64,
    pub groups: Vec<DuplicateGroup>,
}

type NtfsFileId = (u32, u64);
type IdentifiedCandidate = (Option<NtfsFileId>, CandidateFile);
type PartialHashResult = ([u8; 32], Option<NtfsFileId>);

#[derive(Debug, Clone)]
struct CandidateFile {
    path: PathBuf,
    size_bytes: u64,
    modified_at: Option<DateTime<Utc>>,
}

/// Scans one or more directories for exact binary duplicate files using a 4-stage progressive
/// size -> partial-BLAKE3 -> NTFS-hardlink-filter -> full-BLAKE3 pipeline.
pub fn scan_duplicates(
    options: DuplicateScanOptions,
    cancel: ScanCancelToken,
    progress_cb: Option<DuplicateProgressCallback>,
) -> CoreResult<DuplicateScanReport> {
    if options.root_paths.is_empty() {
        return Err(CoreError::InvalidPath("No root paths provided".to_string()));
    }

    let started = Instant::now();
    let scanned_files = AtomicU64::new(0);
    let skipped_counter = AtomicU64::new(0);
    let last_emit_ms = AtomicU64::new(0);

    let emit = |stage: &str, candidates: u64, hashed: u64, force: bool| {
        let Some(cb) = &progress_cb else {
            return;
        };
        let elapsed = started.elapsed().as_millis() as u64;
        let last = last_emit_ms.load(Ordering::Relaxed);
        if force
            || (elapsed.saturating_sub(last) >= 120
                && last_emit_ms
                    .compare_exchange(last, elapsed, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok())
        {
            cb(DuplicateScanProgress {
                stage: stage.to_string(),
                scanned_files: scanned_files.load(Ordering::Relaxed),
                candidate_files: candidates,
                hashed_files: hashed,
                elapsed_ms: elapsed,
            });
        }
    };

    // Validate roots (hard-reject pure Windows OS roots)
    let mut valid_roots = Vec::new();
    for raw in &options.root_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if crate::volume::is_network_path(trimmed) {
            return Err(CoreError::InvalidPath(format!(
                "仅支持扫描本地磁盘，不支持网络路径: {trimmed}"
            )));
        }
        let p = PathBuf::from(trimmed);
        if !p.is_absolute()
            || excluded(&p, &options)
            || !p.is_dir()
            || p.ancestors().any(|part| {
                should_skip_dir_for_duplicates(part)
                    || !std::fs::symlink_metadata(part)
                        .is_ok_and(|m| !crate::reparse::is_cleanup_reparse(&m))
            })
        {
            return Err(CoreError::InvalidPath(trimmed.to_string()));
        }
        if is_system_protected_path(trimmed) {
            return Err(CoreError::InvalidPath(format!(
                "系统保护目录禁止重复文件扫描: {trimmed}"
            )));
        }
        if !valid_roots.iter().any(|root: &PathBuf| p.starts_with(root)) {
            valid_roots.retain(|root| !root.starts_with(&p));
            valid_roots.push(p);
        }
    }
    if valid_roots.is_empty() {
        return Err(CoreError::InvalidPath(
            "No valid directories to scan".to_string(),
        ));
    }

    let num_threads = resolve_worker_threads(
        options.max_threads,
        options.low_priority,
        options.root_paths.iter().map(String::as_str),
    );
    let low_prio = options.low_priority;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(num_threads)
        .start_handler(move |_| {
            if low_prio {
                lower_current_thread_priority();
            }
        })
        .build();

    // Stage 1: Parallel Win32 enumeration + lock-free per-branch size bucketing
    emit("enumerate", 0, 0, true);
    let max_depth = options.max_depth.unwrap_or(u32::MAX);
    let stage1_work = || -> CoreResult<HashMap<u64, Vec<CandidateFile>>> {
        let maps: Vec<HashMap<u64, Vec<CandidateFile>>> = valid_roots
            .par_iter()
            .map(|root| {
                collect_candidates_parallel(
                    root,
                    max_depth,
                    0,
                    &options,
                    &cancel,
                    &scanned_files,
                    &skipped_counter,
                    &|| emit("enumerate", 0, 0, false),
                )
            })
            .collect::<CoreResult<Vec<_>>>()?;
        let mut merged: HashMap<u64, Vec<CandidateFile>> = HashMap::new();
        for map in maps {
            for (sz, list) in map {
                merged.entry(sz).or_default().extend(list);
            }
        }
        Ok(merged)
    };
    let mut size_buckets = match &pool {
        Ok(p) => match p.install(stage1_work) {
            Ok(v) => v,
            Err(e) => {
                if let Ok(p) = pool {
                    std::thread::spawn(move || drop(p));
                }
                return Err(e);
            }
        },
        Err(_) => stage1_work()?,
    };

    if cancel.load(Ordering::Relaxed) {
        if let Ok(p) = pool {
            std::thread::spawn(move || drop(p));
        }
        return Err(CoreError::Cancelled);
    }

    // Deduplicate overlapping roots only on buckets that have >= 2 entries.
    let dedup_roots = valid_roots.len() > 1;
    let size_candidates: Vec<CandidateFile> = size_buckets
        .drain()
        .filter_map(|(_, mut v)| {
            if v.len() < 2 {
                return None;
            }
            if dedup_roots {
                let mut seen = HashSet::with_capacity(v.len());
                v.retain(|c| seen.insert(c.path.to_string_lossy().to_ascii_lowercase()));
                if v.len() < 2 {
                    return None;
                }
            }
            Some(v)
        })
        .flatten()
        .collect();

    let total_size_candidates = size_candidates.len() as u64;
    emit("prehash", total_size_candidates, 0, true);

    if size_candidates.is_empty() {
        return Ok(DuplicateScanReport {
            scanned_roots: valid_roots
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            duration_ms: started.elapsed().as_millis() as u64,
            total_files_seen: scanned_files.load(Ordering::Relaxed),
            skipped_protected_or_cloud: skipped_counter.load(Ordering::Relaxed),
            hardlink_collapsed: 0,
            group_count: 0,
            duplicate_file_count: 0,
            total_wasted_bytes: 0,
            groups: Vec::new(),
        });
    }

    // Stage 2: Parallel partial pre-hash (first 4 KiB + last 4 KiB) + NTFS File ID fetch
    // Collapsing existing NTFS hardlinks here avoids gigabytes of wasted full-file hashing in Stage 3!
    let hashed_stage2 = AtomicU64::new(0);
    let prehash_results: Vec<_> = {
        let work = || {
            size_candidates
                .into_par_iter()
                .map(|cand| {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let (h, file_id) =
                        compute_partial_hash_and_id(&cand.path, cand.size_bytes).ok()?;
                    let done = hashed_stage2.fetch_add(1, Ordering::Relaxed) + 1;
                    if done.is_multiple_of(16) {
                        emit("prehash", total_size_candidates, done, false);
                    }
                    Some(((cand.size_bytes, h), file_id, cand))
                })
                .collect()
        };
        match &pool {
            Ok(p) => p.install(work),
            Err(_) => work(),
        }
    };

    if cancel.load(Ordering::Relaxed) {
        if let Ok(p) = pool {
            std::thread::spawn(move || drop(p));
        }
        return Err(CoreError::Cancelled);
    }

    let mut prehash_buckets: HashMap<(u64, [u8; 32]), Vec<IdentifiedCandidate>> = HashMap::new();
    for item in prehash_results.into_iter().flatten() {
        prehash_buckets
            .entry(item.0)
            .or_default()
            .push((item.1, item.2));
    }

    let mut hardlink_collapsed = 0u64;
    let mut final_buckets: HashMap<(u64, String), Vec<IdentifiedCandidate>> = HashMap::new();
    let mut stage3_candidates: Vec<IdentifiedCandidate> = Vec::new();

    for ((size_bytes, partial_hash), entries) in prehash_buckets {
        if entries.len() < 2 {
            continue;
        }
        // Collapse already-hardlinked physical files BEFORE full-file hashing!
        let mut seen_ids: HashSet<NtfsFileId> = HashSet::new();
        let mut physical: Vec<IdentifiedCandidate> = Vec::with_capacity(entries.len());
        for (fid, cand) in entries {
            if let Some(id) = fid {
                if !seen_ids.insert(id) {
                    hardlink_collapsed += 1;
                    continue;
                }
            }
            physical.push((fid, cand));
        }
        if physical.len() < 2 {
            continue;
        }
        // Files <= 8 KiB were already 100% hashed in Stage 2; skip redundant Stage 3 disk reads!
        if size_bytes <= (PARTIAL_CHUNK_SIZE as u64) * 2 {
            let full_hex = blake3::Hash::from_bytes(partial_hash).to_hex().to_string();
            final_buckets.insert((size_bytes, full_hex), physical);
        } else {
            stage3_candidates.extend(physical);
        }
    }

    let total_stage3 = stage3_candidates.len() as u64;
    emit("fullhash", total_stage3, 0, true);

    // Stage 3: Streaming full BLAKE3 verification (256 KiB buffer)
    let hashed_stage3 = AtomicU64::new(0);
    let fullhash_results: Vec<_> = {
        let work = || {
            stage3_candidates
                .into_par_iter()
                .map(|(pre_fid, cand)| {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let (full_hex, file_id) = scan_hash_and_id(&cand.path, &cancel).ok()?;
                    let done = hashed_stage3.fetch_add(1, Ordering::Relaxed) + 1;
                    if done.is_multiple_of(4) {
                        emit("fullhash", total_stage3, done, false);
                    }
                    Some(((cand.size_bytes, full_hex), file_id.or(pre_fid), cand))
                })
                .collect()
        };
        match &pool {
            Ok(p) => p.install(work),
            Err(_) => work(),
        }
    };

    if cancel.load(Ordering::Relaxed) {
        if let Ok(p) = pool {
            std::thread::spawn(move || drop(p));
        }
        return Err(CoreError::Cancelled);
    }

    // Stage 4: Assemble final duplicate groups
    for item in fullhash_results.into_iter().flatten() {
        final_buckets
            .entry(item.0)
            .or_default()
            .push((item.1, item.2));
    }

    let mut groups: Vec<DuplicateGroup> = Vec::new();

    for ((size_bytes, hash_hex), entries) in final_buckets {
        if entries.len() < 2 {
            continue;
        }
        // Collapse entries sharing the same NTFS (volume_serial, file_index)
        let mut seen_ids: HashSet<(u32, u64)> = HashSet::new();
        let mut physical_copies: Vec<CandidateFile> = Vec::new();

        for (fid, cand) in entries {
            if let Some(id) = fid {
                if !seen_ids.insert(id) {
                    hardlink_collapsed += 1;
                    continue;
                }
            }
            physical_copies.push(cand);
        }

        if physical_copies.len() < 2 {
            continue;
        }

        // Order so the cleanest, earliest copy is recommended to keep
        physical_copies.sort_by(|a, b| {
            let a_copy_penalty = looks_like_duplicate_name(&a.path);
            let b_copy_penalty = looks_like_duplicate_name(&b.path);
            a_copy_penalty
                .cmp(&b_copy_penalty)
                .then_with(|| a.modified_at.cmp(&b.modified_at))
                .then_with(|| a.path.as_os_str().len().cmp(&b.path.as_os_str().len()))
                .then_with(|| a.path.cmp(&b.path))
        });

        let drive_set: HashSet<String> = physical_copies
            .iter()
            .filter_map(|c| drive_prefix(&c.path))
            .collect();
        let same_volume = drive_set.len() <= 1;

        let ext = physical_copies[0]
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        let files: Vec<DuplicateFileItem> = physical_copies
            .into_iter()
            .enumerate()
            .map(|(idx, c)| {
                let path_str = c.path.to_string_lossy().to_string();
                let name = c
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path_str.clone());
                let dir_path = c
                    .path
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                DuplicateFileItem {
                    path: path_str,
                    name,
                    dir_path,
                    size_bytes: c.size_bytes,
                    modified_at: c.modified_at,
                    keep_recommended: idx == 0,
                }
            })
            .collect();

        let wasted_bytes = size_bytes.saturating_mul((files.len() - 1) as u64);
        groups.push(DuplicateGroup {
            hash: hash_hex,
            size_bytes,
            wasted_bytes,
            extension: ext,
            same_volume,
            files,
        });
    }

    groups.sort_by_key(|group| std::cmp::Reverse(group.wasted_bytes));
    let total_wasted_bytes: u64 = groups.iter().map(|g| g.wasted_bytes).sum();
    let duplicate_file_count: usize = groups.iter().map(|g| g.files.len().saturating_sub(1)).sum();
    let total_group_count = groups.len();
    groups.truncate(options.max_groups);

    emit("done", total_stage3, total_stage3, true);

    Ok(DuplicateScanReport {
        scanned_roots: valid_roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        duration_ms: started.elapsed().as_millis() as u64,
        total_files_seen: scanned_files.load(Ordering::Relaxed),
        skipped_protected_or_cloud: skipped_counter.load(Ordering::Relaxed),
        hardlink_collapsed,
        group_count: total_group_count,
        duplicate_file_count,
        total_wasted_bytes,
        groups,
    })
}

/// Safely deduplicates `dup_path` by replacing it with an NTFS hardlink to `keep_path`.
/// Both files remain accessible at their original paths while occupying only ONE physical copy.
/// Re-verifies exact size + full BLAKE3 equality immediately before linking and uses an atomic
/// `.hlbak` fallback so a failed link never loses data.
pub fn dedupe_file_with_hardlink(
    keep_path: &str,
    dup_path: &str,
    expected_hash: &str,
) -> Result<u64, String> {
    let keep = Path::new(keep_path);
    let dup = Path::new(dup_path);
    if drive_prefix(keep) != drive_prefix(dup) {
        return Err("硬链接合并仅支持同一磁盘分区内的重复文件".to_string());
    }

    let (size, already_linked) = verify_duplicate_pair(keep, dup, expected_hash)?;
    if already_linked {
        return Ok(0); // Already hardlinked
    }

    let bak = PathBuf::from(format!(
        "{dup_path}.{}.__cleandisk_hlbak",
        uuid::Uuid::new_v4()
    ));
    std::fs::rename(dup, &bak).map_err(|e| format!("无法锁定重复文件（可能正被占用）: {e}"))?;

    if let Err(link_err) = std::fs::hard_link(keep, dup) {
        let _ = std::fs::rename(&bak, dup);
        return Err(format!("创建硬链接失败（已自动还原原文件）: {link_err}"));
    }

    // Hardlink verified in place; remove temporary backup copy to reclaim disk space
    let _ = std::fs::remove_file(&bak);
    Ok(size)
}

pub fn verify_duplicate_pair(
    keep: &Path,
    duplicate: &Path,
    expected_hash: &str,
) -> Result<(u64, bool), String> {
    let checked_size = |path: &Path| {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            || path.ancestors().any(|part| {
                should_skip_dir_for_duplicates(part)
                    || !std::fs::symlink_metadata(part).is_ok_and(|md| {
                        #[cfg(windows)]
                        {
                            use std::os::windows::fs::MetadataExt;
                            // Reparse, offline, recall-on-open, pinned, recall-on-data-access.
                            md.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x80000 | 0x400000)
                                == 0
                        }
                        #[cfg(not(windows))]
                        !md.file_type().is_symlink()
                    })
            })
        {
            return Err("文件或其上级目录受保护、不可读或包含联接。".to_string());
        }
        let md = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        md.is_file()
            .then_some(md.len())
            .ok_or_else(|| "所选路径已不是文件。".into())
    };
    let size = checked_size(keep)?;
    if size != checked_size(duplicate)? {
        return Err("重复文件大小已变更，请重新扫描。".into());
    }
    let mut f1 = File::open(keep).map_err(|e| e.to_string())?;
    let mut f2 = File::open(duplicate).map_err(|e| e.to_string())?;
    let id1 = query_windows_file_id(&f1);
    let id2 = query_windows_file_id(&f2);
    // Fast path: if both paths already resolve to the exact same NTFS file ID, no disk read needed.
    if id1.is_some() && id1 == id2 {
        return Ok((size, true));
    }
    // A matching pair alone is insufficient if both copies were edited after scanning.
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let h1 = hash_open_file(&mut f1, &cancel).map_err(|e| e.to_string())?;
    let h2 = hash_open_file(&mut f2, &cancel).map_err(|e| e.to_string())?;
    if h1 != h2 || h1 != expected_hash {
        return Err("重复文件内容已变更，请重新扫描。".into());
    }
    Ok((size, false))
}

fn excluded(path: &Path, options: &DuplicateScanOptions) -> bool {
    if options.excluded_roots.is_empty() {
        return false;
    }
    let key = path.to_string_lossy().replace('/', "\\").to_lowercase();
    options.excluded_roots.iter().any(|s| {
        let root = s.trim_end_matches('\\');
        key == root
            || key
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('\\'))
    })
}

pub fn protected_office_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_none_or(is_protected_user_file)
        || path.ancestors().any(|dir| {
            let raw = dir
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase();
            (raw.contains("\\kingsoft\\") || raw.contains("\\wps office\\"))
                && (raw.ends_with("\\backup") || raw.ends_with("\\backupcenter"))
        })
}

fn should_skip_dir_for_duplicates(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    if is_system_protected_path(&raw) {
        return true;
    }
    let lower = raw.replace('/', "\\").to_ascii_lowercase();
    if protected_office_file(path) && path.file_name().is_some()
        || lower.contains("\\program files")
        || lower.contains("\\programdata")
        || lower.contains("\\appdata\\local\\programs")
        || lower.contains("\\appdata\\local\\packages")
        || lower.contains("\\appdata\\local\\cleandisk")
        || lower.contains("\\.cleandisk_vault")
        || lower.contains("\\.cleandiskvault")
    {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        name.as_str(),
        ".git"
            | ".svn"
            | ".hg"
            | "node_modules"
            | ".cargo"
            | ".rustup"
            | ".venv"
            | "venv"
            | "__pycache__"
            | "target"
            | ".vs"
            | ".idea"
            | "$recycle.bin"
    )
}

fn matches_category(path: &Path, category: DuplicateFileCategory) -> bool {
    if category == DuplicateFileCategory::All {
        return true;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match category {
        DuplicateFileCategory::All => true,
        DuplicateFileCategory::Video => matches!(
            ext.as_str(),
            "mp4" | "mkv" | "mov" | "avi" | "wmv" | "flv" | "webm" | "m4v" | "ts" | "rmvb" | "3gp"
        ),
        DuplicateFileCategory::Image => matches!(
            ext.as_str(),
            "jpg"
                | "jpeg"
                | "png"
                | "webp"
                | "avif"
                | "gif"
                | "bmp"
                | "heic"
                | "heif"
                | "svg"
                | "ico"
                | "tif"
                | "tiff"
                | "raw"
                | "cr2"
                | "nef"
                | "psd"
        ),
        DuplicateFileCategory::Archive => matches!(
            ext.as_str(),
            "zip"
                | "7z"
                | "rar"
                | "tar"
                | "gz"
                | "tgz"
                | "xz"
                | "zst"
                | "bz2"
                | "iso"
                | "img"
                | "cab"
        ),
        DuplicateFileCategory::Installer => matches!(
            ext.as_str(),
            "exe"
                | "msi"
                | "msix"
                | "msixbundle"
                | "appx"
                | "appxbundle"
                | "msp"
                | "apk"
                | "dmg"
                | "pkg"
        ),
        DuplicateFileCategory::Document => matches!(
            ext.as_str(),
            "pdf"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "ppt"
                | "pptx"
                | "wps"
                | "et"
                | "dps"
                | "rtf"
                | "odt"
                | "ods"
                | "odp"
                | "csv"
                | "txt"
                | "md"
                | "epub"
                | "xmind"
        ),
        DuplicateFileCategory::Audio => matches!(
            ext.as_str(),
            "mp3"
                | "flac"
                | "wav"
                | "aac"
                | "m4a"
                | "ogg"
                | "wma"
                | "opus"
                | "ape"
                | "amr"
                | "silk"
        ),
    }
}

fn looks_like_duplicate_name(path: &Path) -> u8 {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if stem.ends_with(")") && stem.contains(" (")
        || stem.contains(" - copy")
        || stem.contains(" - 副本")
        || stem.ends_with("_copy")
        || stem.ends_with(" 副本")
    {
        1
    } else {
        0
    }
}

fn drive_prefix(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let b = trimmed.as_bytes();
    if b.len() >= 2 && b[1] == b':' {
        Some(format!("{}:", (b[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn collect_candidates_parallel(
    dir: &Path,
    remaining_depth: u32,
    depth: u32,
    options: &DuplicateScanOptions,
    cancel: &ScanCancelToken,
    scanned_files: &AtomicU64,
    skipped_counter: &AtomicU64,
    tick: &(dyn Fn() + Sync),
) -> CoreResult<HashMap<u64, Vec<CandidateFile>>> {
    let mut local_buckets: HashMap<u64, Vec<CandidateFile>> = HashMap::new();
    let subdirs = scan_dup_dir_win(
        dir,
        remaining_depth > 0,
        options,
        cancel,
        scanned_files,
        skipped_counter,
        &mut local_buckets,
        tick,
    )?;

    if subdirs.is_empty() || remaining_depth == 0 {
        return Ok(local_buckets);
    }

    if depth <= 3 && subdirs.len() > 1 {
        let child_maps: Vec<HashMap<u64, Vec<CandidateFile>>> = subdirs
            .into_par_iter()
            .map(|sub| {
                collect_candidates_parallel(
                    &sub,
                    remaining_depth - 1,
                    depth + 1,
                    options,
                    cancel,
                    scanned_files,
                    skipped_counter,
                    tick,
                )
            })
            .collect::<CoreResult<Vec<_>>>()?;
        for cmap in child_maps {
            for (sz, list) in cmap {
                local_buckets.entry(sz).or_default().extend(list);
            }
        }
    } else {
        let mut stack: Vec<(PathBuf, u32)> = subdirs
            .into_iter()
            .map(|sub| (sub, remaining_depth - 1))
            .collect();
        while let Some((cur, rem)) = stack.pop() {
            let children = scan_dup_dir_win(
                &cur,
                rem > 0,
                options,
                cancel,
                scanned_files,
                skipped_counter,
                &mut local_buckets,
                tick,
            )?;
            if rem > 0 {
                for ch in children {
                    stack.push((ch, rem - 1));
                }
            }
        }
    }
    Ok(local_buckets)
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn scan_dup_dir_win(
    dir: &Path,
    collect_subdirs: bool,
    options: &DuplicateScanOptions,
    cancel: &ScanCancelToken,
    scanned_files: &AtomicU64,
    skipped_counter: &AtomicU64,
    size_buckets: &mut HashMap<u64, Vec<CandidateFile>>,
    tick: &(dyn Fn() + Sync),
) -> CoreResult<Vec<PathBuf>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
        WIN32_FIND_DATAW,
    };

    if cancel.load(Ordering::Relaxed) {
        return Err(CoreError::Cancelled);
    }
    if excluded(dir, options) || should_skip_dir_for_duplicates(dir) {
        skipped_counter.fetch_add(1, Ordering::Relaxed);
        return Ok(Vec::new());
    }

    let raw = dir.to_string_lossy();
    let trimmed = raw.trim_end_matches('\\');
    let pattern = if raw.starts_with(r"\\?\") || raw.starts_with(r"\\") {
        format!(r"{trimmed}\*")
    } else {
        format!(r"\\?\{trimmed}\*")
    };
    let wide: Vec<u16> = std::ffi::OsStr::new(&pattern)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut find_data = WIN32_FIND_DATAW::default();
    let Ok(handle) = (unsafe {
        FindFirstFileExW(
            PCWSTR(wide.as_ptr()),
            FindExInfoBasic,
            &mut find_data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }) else {
        skipped_counter.fetch_add(1, Ordering::Relaxed);
        return Ok(Vec::new());
    };
    if handle == INVALID_HANDLE_VALUE {
        return Ok(Vec::new());
    }

    let cloud_mask = FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;

    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut local_seen = 0u64;
    let mut local_skipped = 0u64;

    loop {
        if (local_seen & 63) == 0 && cancel.load(Ordering::Relaxed) {
            unsafe {
                let _ = FindClose(handle);
            }
            return Err(CoreError::Cancelled);
        }

        let attrs = find_data.dwFileAttributes;
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
        let is_cloud = (attrs & (cloud_mask | 0x80000)) != 0;

        if is_reparse || is_cloud {
            local_skipped += 1;
        } else if is_dir {
            if collect_subdirs {
                let name_len = find_data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(find_data.cFileName.len());
                let slice = &find_data.cFileName[..name_len];
                let is_dot = slice == [b'.' as u16] || slice == [b'.' as u16, b'.' as u16];
                if !is_dot {
                    let name_os = std::ffi::OsString::from_wide(slice);
                    subdirs.push(dir.join(&name_os));
                }
            }
        } else {
            local_seen += 1;
            // ZERO-ALLOCATION FAST PATH: check byte size BEFORE decoding UTF-16 or allocating PathBuf!
            let size_bytes =
                ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
            if size_bytes >= options.min_file_size && size_bytes > 0 {
                let name_len = find_data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(find_data.cFileName.len());
                let name_os = std::ffi::OsString::from_wide(&find_data.cFileName[..name_len]);
                let name_str = name_os.to_string_lossy();
                if !is_protected_user_file(&name_str) {
                    let child = dir.join(&name_os);
                    if !excluded(&child, options) && matches_category(&child, options.category) {
                        let modified_at = filetime_to_utc(
                            find_data.ftLastWriteTime.dwLowDateTime,
                            find_data.ftLastWriteTime.dwHighDateTime,
                        );
                        size_buckets
                            .entry(size_bytes)
                            .or_default()
                            .push(CandidateFile {
                                path: child,
                                size_bytes,
                                modified_at,
                            });
                    }
                }
            }
        }

        if unsafe { FindNextFileW(handle, &mut find_data) }.is_err() {
            let _ = unsafe { GetLastError() } == ERROR_NO_MORE_FILES;
            break;
        }
    }

    unsafe {
        let _ = FindClose(handle);
    }

    if local_seen > 0 {
        let total = scanned_files.fetch_add(local_seen, Ordering::Relaxed) + local_seen;
        if (total & 511) < local_seen {
            tick();
        }
    }
    if local_skipped > 0 {
        skipped_counter.fetch_add(local_skipped, Ordering::Relaxed);
    }

    Ok(subdirs)
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn collect_candidates_parallel(
    dir: &Path,
    remaining_depth: u32,
    _depth: u32,
    options: &DuplicateScanOptions,
    cancel: &ScanCancelToken,
    scanned_files: &AtomicU64,
    skipped_counter: &AtomicU64,
    tick: &(dyn Fn() + Sync),
) -> CoreResult<HashMap<u64, Vec<CandidateFile>>> {
    let mut size_buckets: HashMap<u64, Vec<CandidateFile>> = HashMap::new();
    let mut stack = vec![(dir.to_path_buf(), remaining_depth)];
    while let Some((cur, rem)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CoreError::Cancelled);
        }
        if excluded(&cur, options) || should_skip_dir_for_duplicates(&cur) {
            skipped_counter.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&cur) {
            for entry in entries.flatten() {
                let p = entry.path();
                if let Ok(meta) = std::fs::symlink_metadata(&p) {
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    if meta.is_dir() {
                        if rem > 0 {
                            stack.push((p, rem - 1));
                        }
                    } else {
                        scanned_files.fetch_add(1, Ordering::Relaxed);
                        tick();
                        if meta.len() >= options.min_file_size
                            && meta.len() > 0
                            && !excluded(&p, options)
                            && !protected_office_file(&p)
                            && matches_category(&p, options.category)
                        {
                            size_buckets
                                .entry(meta.len())
                                .or_default()
                                .push(CandidateFile {
                                    path: p,
                                    size_bytes: meta.len(),
                                    modified_at: meta.modified().ok().map(DateTime::<Utc>::from),
                                });
                        }
                    }
                }
            }
        }
    }
    Ok(size_buckets)
}

fn is_protected_user_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".pst")
        || [
            ".db", ".db-wal", ".db-shm", ".sqlite", ".sqlite3", ".edb", ".bak", ".asd", ".wbk",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
        || lower.starts_with("~$")
        || lower.ends_with(".ost")
        || lower.ends_with(".kdbx")
        || lower.ends_with(".sys")
        || lower.ends_with(".dll")
        || lower == "ntuser.dat"
        || lower == "desktop.ini"
}

fn compute_partial_hash_and_id(path: &Path, size: u64) -> std::io::Result<PartialHashResult> {
    let mut file = File::open(path)?;
    let file_id = query_windows_file_id(&file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; PARTIAL_CHUNK_SIZE];

    let n = file.read(&mut buf)?;
    hasher.update(&buf[..n]);

    if size > (PARTIAL_CHUNK_SIZE as u64) * 2 {
        file.seek(SeekFrom::End(-(PARTIAL_CHUNK_SIZE as i64)))?;
        let n2 = file.read(&mut buf)?;
        hasher.update(&buf[..n2]);
    } else if size > PARTIAL_CHUNK_SIZE as u64 {
        let mut rest = Vec::with_capacity((size as usize).saturating_sub(n));
        file.read_to_end(&mut rest)?;
        hasher.update(&rest);
    }

    Ok((*hasher.finalize().as_bytes(), file_id))
}

fn scan_hash_and_id(
    path: &Path,
    cancel: &ScanCancelToken,
) -> std::io::Result<(String, Option<(u32, u64)>)> {
    static CACHE: OnceLock<Mutex<HashMap<DuplicateHashKey, String>>> = OnceLock::new();
    let mut file = File::open(path)?;
    let file_id = query_windows_file_id(&file);
    let key = duplicate_hash_key(&file, file_id);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(key) = key {
        if let Some(hash) = cache.lock().ok().and_then(|index| index.get(&key).cloned()) {
            return Ok((hash, file_id));
        }
    }
    let hash = hash_open_file(&mut file, cancel)?;
    if let Some(key) = key.filter(|key| Some(*key) == duplicate_hash_key(&file, file_id)) {
        if let Ok(mut index) = cache.lock() {
            if index.len() >= MAX_CACHED_DUPLICATE_HASHES {
                index.clear();
            }
            index.insert(key, hash.clone());
        }
    }
    Ok((hash, file_id))
}

fn hash_open_file(file: &mut File, cancel: &ScanCancelToken) -> std::io::Result<String> {
    thread_local! {
        static STREAM_BUF: std::cell::RefCell<Vec<u8>> =
            std::cell::RefCell::new(vec![0u8; STREAM_BUF_SIZE]);
    }
    let mut hasher = blake3::Hasher::new();
    let mut bytes_since_check = 0u64;

    STREAM_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            bytes_since_check += n as u64;
            if bytes_since_check >= CANCEL_CHECK_INTERVAL_BYTES {
                bytes_since_check = 0;
                if cancel.load(Ordering::Relaxed) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "cancelled",
                    ));
                }
            }
        }
        Ok(())
    })?;

    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(windows)]
fn filetime_to_utc(low: u32, high: u32) -> Option<DateTime<Utc>> {
    const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
    let ft = ((high as u64) << 32) | (low as u64);
    if ft < WINDOWS_TO_UNIX_EPOCH_100NS {
        return None;
    }
    let unix_100ns = ft - WINDOWS_TO_UNIX_EPOCH_100NS;
    let secs = (unix_100ns / 10_000_000) as i64;
    let nsecs = ((unix_100ns % 10_000_000) * 100) as u32;
    DateTime::from_timestamp(secs, nsecs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn duplicate_pipeline_detects_exact_and_rejects_partial_collision() {
        let dir = std::env::temp_dir().join(format!("cleandisk_dup_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Two identical 20 KiB files
        let mut payload = vec![0x42u8; 20 * 1024];
        payload[9000] = 0xAA;
        std::fs::write(dir.join("report.bin"), &payload).unwrap();
        std::fs::write(dir.join("report (1).bin"), &payload).unwrap();

        // Same size + same first/last 4 KiB, different middle byte -> MUST NOT match!
        let mut near_dup = payload.clone();
        near_dup[9000] = 0xBB;
        std::fs::write(dir.join("report_diff_mid.bin"), &near_dup).unwrap();

        // Unique size -> dropped in Stage 1
        std::fs::write(dir.join("unique.bin"), vec![1u8; 15 * 1024]).unwrap();

        let opts = DuplicateScanOptions {
            root_paths: vec![dir.to_string_lossy().to_string()],
            excluded_roots: Vec::new(),
            max_depth: None,
            min_file_size: 1024,
            category: DuplicateFileCategory::All,
            max_threads: Some(2),
            low_priority: true,
            max_groups: 100,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let report = scan_duplicates(opts, cancel, None).unwrap();

        assert_eq!(report.group_count, 1);
        assert_eq!(report.groups[0].files.len(), 2);
        assert_eq!(report.groups[0].wasted_bytes, 20 * 1024);
        assert!(report.groups[0].files[0].keep_recommended);
        assert_eq!(report.groups[0].files[0].name, "report.bin");

        assert!(verify_duplicate_pair(
            Path::new(&report.groups[0].files[0].path),
            Path::new(&report.groups[0].files[1].path),
            &blake3::hash(b"before edit").to_hex(),
        )
        .is_err());
        // Now test safe NTFS hardlink deduplication & verify hardlink collapse on re-scan!
        let freed = dedupe_file_with_hardlink(
            &report.groups[0].files[0].path,
            &report.groups[0].files[1].path,
            &report.groups[0].hash,
        )
        .unwrap();
        assert_eq!(freed, 20 * 1024);

        // Re-scanning must see 0 duplicate groups because both paths are now 1 physical NTFS file!
        let rescan = scan_duplicates(
            DuplicateScanOptions {
                root_paths: vec![dir.to_string_lossy().to_string()],
                min_file_size: 1024,
                ..DuplicateScanOptions::default()
            },
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .unwrap();
        assert_eq!(rescan.group_count, 0);
        assert_eq!(rescan.hardlink_collapsed, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reference_scan_excludes_retained_and_edited_office_copies() {
        let dir = std::env::temp_dir().join(format!("office-{}", uuid::Uuid::new_v4()));
        let kept = dir.join("Archive");
        std::fs::create_dir_all(&kept).unwrap();
        for name in [
            "quote.xlsx",
            "quote (1).xlsx",
            "Archive/kept.xlsx",
            "chat.db",
            "mail.pst",
        ] {
            std::fs::write(dir.join(name), b"quote A").unwrap();
        }
        std::fs::write(dir.join("approved.xlsx"), b"quote B").unwrap();
        let result = scan_duplicates(
            DuplicateScanOptions {
                root_paths: vec![dir.to_string_lossy().into_owned()],
                excluded_roots: vec![kept.to_string_lossy().to_lowercase()],
                min_file_size: 1,
                ..Default::default()
            },
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .unwrap();
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].files.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicate_depth_is_relative_to_scan_root() {
        let dir = std::env::temp_dir().join(format!(
            "cleandisk-duplicate-depth-{}",
            uuid::Uuid::new_v4()
        ));
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("copy.bin"), b"matching content").unwrap();
        std::fs::write(sub.join("copy.bin"), b"matching content").unwrap();
        let scan = |depth| {
            scan_duplicates(
                DuplicateScanOptions {
                    root_paths: vec![dir.to_string_lossy().into_owned()],
                    max_depth: Some(depth),
                    min_file_size: 1,
                    ..Default::default()
                },
                Arc::new(AtomicBool::new(false)),
                None,
            )
            .unwrap()
        };
        assert_eq!(scan(0).group_count, 0);
        assert_eq!(scan(1).group_count, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicate_scanner_blocks_windows_system_root() {
        let res = scan_duplicates(
            DuplicateScanOptions {
                root_paths: vec![r"C:\Windows\System32".to_string()],
                ..DuplicateScanOptions::default()
            },
            Arc::new(AtomicBool::new(false)),
            None,
        );
        assert!(res.is_err());
    }
}
