use crate::model::{
    classify_path_hint, is_system_protected_path, CategoryBreakdown, CloudRootSummary, CoreError,
    CoreResult, DirNode, LargeFileEntry, ReparseEdge, ReparseKind, RuleCategory, ScanOptions,
    ScanPreview, ScanPreviewEntry, ScanProgress, ScanSnapshot, VolumeAccounting,
};
use crate::reparse::{classify_reparse_tag, read_reparse_target};
use crate::volume::{is_elevated, normalize_drive_root, probe_volume_info};
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use uuid::Uuid;

pub type ScanCancelToken = Arc<AtomicBool>;
pub type ScanProgressCallback = Arc<dyn Fn(ScanProgress) + Send + Sync>;

#[cfg(all(test, windows))]
mod progress_tests {
    use super::*;

    #[test]
    fn publishes_completed_top_level_folders_as_scan_preview() {
        let root = std::env::temp_dir().join(format!("cleandisk-preview-{}", Uuid::new_v4()));
        let folder = root.join("Photos");
        std::fs::create_dir_all(&folder).unwrap();
        let sample = folder.join("test.bin");
        std::fs::write(&sample, vec![42; 21 * 1024 * 1024]).unwrap();
        let progress = Arc::new(Mutex::new(Vec::new()));
        let events = progress.clone();
        let result = scan_path(
            ScanOptions {
                root_path: root.to_string_lossy().into_owned(),
                ..ScanOptions::default()
            },
            Arc::new(AtomicBool::new(false)),
            Some(Arc::new(move |event| events.lock().unwrap().push(event))),
        );
        std::fs::remove_file(&sample).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        std::fs::remove_dir(&root).unwrap();
        let snapshot = result.unwrap();
        let events = progress.lock().unwrap();
        let preview = events.last().unwrap();
        assert_eq!(preview.root_path, snapshot.root_path);
        assert_eq!(preview.scanned_files, 1);
        assert_eq!(preview.preview.folders.len(), 1);
        assert_eq!(Path::new(&preview.preview.folders[0].path), folder);
        assert_eq!(Path::new(&preview.preview.files[0].path), sample);
        assert_eq!(
            preview.preview.folders[0].bytes,
            snapshot.accounting.measured_ondisk_bytes
        );
    }
}

const CATEGORY_COUNT: usize = 10;

const ALL_CATEGORIES: [RuleCategory; CATEGORY_COUNT] = [
    RuleCategory::SystemCore,
    RuleCategory::WindowsUpdate,
    RuleCategory::SystemTemp,
    RuleCategory::Ms365Accounts,
    RuleCategory::CloudSync,
    RuleCategory::AiAgent,
    RuleCategory::DevToolchain,
    RuleCategory::BrowserCache,
    RuleCategory::DesktopApp,
    RuleCategory::UnknownLarge,
];

#[inline]
fn category_index(cat: RuleCategory) -> usize {
    match cat {
        RuleCategory::SystemCore => 0,
        RuleCategory::WindowsUpdate => 1,
        RuleCategory::SystemTemp => 2,
        RuleCategory::Ms365Accounts => 3,
        RuleCategory::CloudSync => 4,
        RuleCategory::AiAgent => 5,
        RuleCategory::DevToolchain => 6,
        RuleCategory::BrowserCache => 7,
        RuleCategory::DesktopApp => 8,
        RuleCategory::UnknownLarge => 9,
    }
}

#[derive(Default)]
struct SubtreeResult {
    apparent_bytes: u64,
    ondisk_bytes: u64,
    file_count: u64,
    dir_count: u64,
    cloud_only_files: u64,
    cloud_only_apparent_bytes: u64,
    local_hydrated_files: u64,
    inaccessible_dirs: u64,
    elevatable_denied_dirs: u64,
    category_stats: [(u64, u64, u64); CATEGORY_COUNT],
    nodes: Vec<DirNode>,
    reparse_edges: Vec<ReparseEdge>,
    cloud_roots: Vec<CloudRootSummary>,
    large_files: Vec<LargeFileEntry>,
}

struct SharedScanState {
    options: ScanOptions,
    root_drive: Option<String>,
    elevated: bool,
    cancel: ScanCancelToken,
    progress_cb: Option<ScanProgressCallback>,
    started: Instant,
    files_counter: AtomicU64,
    dirs_counter: AtomicU64,
    ondisk_counter: AtomicU64,
    apparent_counter: AtomicU64,
    last_emit_ms: AtomicU64,
    top_files_min_threshold: AtomicU64,
    preview: Mutex<ScanPreview>,
}

#[cfg(windows)]
fn trim_large_files(files: &mut Vec<LargeFileEntry>, shared: &SharedScanState) {
    let count = shared.options.top_large_files;
    if count == 0 || files.len() <= count.saturating_mul(3) {
        return;
    }
    files.select_nth_unstable_by(count - 1, |a, b| b.ondisk_bytes.cmp(&a.ondisk_bytes));
    let cutoff = files[count - 1].ondisk_bytes;
    files.truncate(count);
    shared
        .top_files_min_threshold
        .fetch_max(cutoff, Ordering::Relaxed);
}

impl SharedScanState {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn maybe_emit_progress(&self, current_path: &str) {
        if self.is_cancelled() {
            return;
        }
        if self.progress_cb.is_none() {
            return;
        }
        let elapsed = self.started.elapsed().as_millis() as u64;
        let last = self.last_emit_ms.load(Ordering::Relaxed);
        if elapsed.saturating_sub(last) >= 120
            && self
                .last_emit_ms
                .compare_exchange(last, elapsed, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            self.emit_progress(current_path, elapsed);
        }
    }

    fn emit_progress(&self, current_path: &str, elapsed: u64) {
        if let Some(cb) = &self.progress_cb {
            let preview = self
                .preview
                .lock()
                .map(|value| value.clone())
                .unwrap_or_default();
            cb(ScanProgress {
                root_path: self.options.root_path.clone(),
                scanned_files: self.files_counter.load(Ordering::Relaxed),
                scanned_dirs: self.dirs_counter.load(Ordering::Relaxed),
                ondisk_bytes: self.ondisk_counter.load(Ordering::Relaxed),
                apparent_bytes: self.apparent_counter.load(Ordering::Relaxed),
                current_path: current_path.to_string(),
                elapsed_ms: elapsed,
                preview,
            });
        }
    }

    #[cfg(windows)]
    fn publish_folder(&self, folder: &Path, result: &SubtreeResult) {
        if result.file_count == 0 {
            return;
        }
        if let Ok(mut preview) = self.preview.lock() {
            preview.folders.push(ScanPreviewEntry {
                path: folder.to_string_lossy().into_owned(),
                bytes: result.ondisk_bytes,
            });
            preview
                .folders
                .sort_unstable_by_key(|row| std::cmp::Reverse(row.bytes));
            preview.folders.truncate(16);
        }
        self.maybe_emit_progress(&folder.to_string_lossy());
    }

    #[cfg(windows)]
    fn publish_files(&self, directory: &str, files: &[LargeFileEntry]) {
        if files.is_empty() || self.progress_cb.is_none() {
            return;
        }
        if let Ok(mut preview) = self.preview.lock() {
            let min_bytes = preview.files.get(15).map_or(0, |row| row.bytes);
            preview.files.extend(
                files
                    .iter()
                    .filter(|file| file.ondisk_bytes > min_bytes)
                    .map(|file| ScanPreviewEntry {
                        path: file.path.clone(),
                        bytes: file.ondisk_bytes,
                    }),
            );
            preview
                .files
                .sort_unstable_by_key(|row| std::cmp::Reverse(row.bytes));
            preview.files.truncate(16);
        }
        self.maybe_emit_progress(directory);
    }
}

pub fn scan_path(
    options: ScanOptions,
    cancel: ScanCancelToken,
    progress_cb: Option<ScanProgressCallback>,
) -> CoreResult<ScanSnapshot> {
    if crate::volume::is_network_path(&options.root_path) {
        return Err(CoreError::InvalidPath(format!(
            "仅支持扫描本地磁盘，不支持网络路径: {}",
            options.root_path
        )));
    }
    let root = PathBuf::from(&options.root_path);
    if !root.is_dir() {
        return Err(CoreError::InvalidPath(options.root_path.clone()));
    }

    let started = Instant::now();
    let root_drive = normalize_drive_root(&options.root_path);
    let volume = root_drive.as_deref().and_then(probe_volume_info);
    let original_id = root_drive.as_deref().and_then(crate::volume::volume_guid);

    let elevated = is_elevated();
    let shared = Arc::new(SharedScanState {
        options: options.clone(),
        root_drive,
        elevated,
        cancel,
        progress_cb,
        started,
        files_counter: AtomicU64::new(0),
        dirs_counter: AtomicU64::new(0),
        ondisk_counter: AtomicU64::new(0),
        apparent_counter: AtomicU64::new(0),
        last_emit_ms: AtomicU64::new(0),
        top_files_min_threshold: AtomicU64::new(20 * 1024 * 1024), // 20 MiB initial bar
        preview: Mutex::default(),
    });

    let num_threads = resolve_worker_threads(
        options.max_threads,
        options.low_priority,
        std::iter::once(options.root_path.as_str()),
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

    let mut result = match pool {
        Ok(p) => {
            let out = p.install(|| walk_dir_recursive(&root, None, 0, false, &shared));
            if shared.is_cancelled() || out.is_err() {
                // Detach thread-pool teardown so cancellation returns immediately to caller.
                std::thread::spawn(move || drop(p));
            }
            out?
        }
        Err(_) => walk_dir_recursive(&root, None, 0, false, &shared)?,
    };

    if shared.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    // Sort large files descending and truncate to requested Top-N
    result
        .large_files
        .sort_by_key(|file| std::cmp::Reverse(file.ondisk_bytes));
    result.large_files.truncate(options.top_large_files);

    // Sort directories by depth ascending, then ondisk descending
    result.nodes.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| b.ondisk_bytes.cmp(&a.ondisk_bytes))
    });

    let mut categories: Vec<CategoryBreakdown> = ALL_CATEGORIES
        .iter()
        .enumerate()
        .filter_map(|(idx, &category)| {
            let (ondisk, apparent, files) = result.category_stats[idx];
            if files == 0 && ondisk == 0 && apparent == 0 {
                return None;
            }
            Some(CategoryBreakdown {
                category,
                ondisk_bytes: ondisk,
                apparent_bytes: apparent,
                file_count: files,
            })
        })
        .collect();
    categories.sort_by_key(|item| std::cmp::Reverse(item.ondisk_bytes));

    let volume_used = volume.as_ref().map(|v| v.used_bytes).unwrap_or(0);
    let ntfs_gap = if volume_used > 0 && is_volume_root(&options.root_path) {
        volume_used as i64 - result.ondisk_bytes as i64
    } else {
        0
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    shared.emit_progress(&options.root_path, duration_ms);

    if shared.is_cancelled() {
        return Err(CoreError::Cancelled);
    }
    let comparison_scope = original_id
        .filter(|id| {
            shared
                .root_drive
                .as_deref()
                .and_then(crate::volume::volume_guid)
                .as_ref()
                == Some(id)
        })
        .map(|id| {
            format!(
                "v1|{id}|{}|{}|{}",
                options.max_cloud_depth, options.max_stored_depth, options.min_stored_bytes
            )
        });
    Ok(ScanSnapshot {
        comparison_scope,
        id: Uuid::new_v4().to_string(),
        root_path: options.root_path,
        scanned_at: Utc::now(),
        duration_ms,
        scan_mode: if options.low_priority {
            "win32_balanced".to_string()
        } else {
            "win32_fast".to_string()
        },
        volume,
        accounting: VolumeAccounting {
            volume_used_bytes: volume_used,
            measured_ondisk_bytes: result.ondisk_bytes,
            measured_apparent_bytes: result.apparent_bytes,
            cloud_only_apparent_bytes: result.cloud_only_apparent_bytes,
            ntfs_gap_bytes: ntfs_gap,
            inaccessible_dirs: result.inaccessible_dirs,
            elevatable_denied_dirs: result.elevatable_denied_dirs,
            is_elevated: elevated,
        },
        total_files: result.file_count,
        total_dirs: result.dir_count,
        dirs: result.nodes,
        cloud_roots: result.cloud_roots,
        reparse_edges: result.reparse_edges,
        top_large_files: result.large_files,
        categories,
    })
}

fn is_volume_root(p: &str) -> bool {
    let t = p.trim();
    t.len() <= 3 && t.as_bytes().get(1) == Some(&b':')
}

struct ChildDirEntry {
    path: PathBuf,
    is_reparse: bool,
    reparse_tag: u32,
}

#[cfg(windows)]
fn walk_dir_recursive(
    dir: &Path,
    parent: Option<&str>,
    depth: u32,
    in_cloud_root: bool,
    shared: &Arc<SharedScanState>,
) -> CoreResult<SubtreeResult> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FIND_FIRST_EX_LARGE_FETCH,
        WIN32_FIND_DATAW,
    };

    if shared.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    let dir_str = dir.to_string_lossy().to_string();
    shared.dirs_counter.fetch_add(1, Ordering::Relaxed);
    shared.maybe_emit_progress(&dir_str);

    // Guard against deep cloud placeholder trees or infinite cycles
    if in_cloud_root && depth > shared.options.max_cloud_depth {
        return Ok(SubtreeResult::default());
    }

    let pattern = make_long_search_pattern(dir);
    let wide: Vec<u16> = pattern
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut find_data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(wide.as_ptr()),
            FindExInfoBasic,
            &mut find_data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };

    let Ok(handle) = handle else {
        let can_elevate = !shared.elevated && !is_system_protected_path(&dir_str);
        let mut res = SubtreeResult {
            inaccessible_dirs: 1,
            elevatable_denied_dirs: u64::from(can_elevate),
            ..SubtreeResult::default()
        };
        if depth <= shared.options.max_stored_depth {
            let (risk_hint, category_hint) = classify_path_hint(&dir_str);
            res.nodes.push(DirNode {
                path: dir_str.clone(),
                name: dir_display_name(dir),
                parent_path: parent.map(|s| s.to_string()),
                depth,
                apparent_bytes: 0,
                ondisk_bytes: 0,
                file_count: 0,
                dir_count: 0,
                cloud_only_files: 0,
                cloud_only_apparent_bytes: 0,
                is_reparse_point: false,
                reparse_target: None,
                risk_hint,
                category_hint,
                access_denied: true,
                can_elevate,
            });
        }
        return Ok(res);
    };

    if handle == INVALID_HANDLE_VALUE {
        return Ok(SubtreeResult::default());
    }

    let mut res = SubtreeResult::default();
    let mut subdirs: Vec<ChildDirEntry> = Vec::new();
    let mut direct_ondisk = 0u64;
    let mut direct_apparent = 0u64;
    let mut direct_files = 0u64;

    let special_size_mask = FILE_ATTRIBUTE_COMPRESSED.0
        | FILE_ATTRIBUTE_SPARSE_FILE.0
        | FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
        | FILE_ATTRIBUTE_REPARSE_POINT.0;

    let cloud_mask = FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;

    let mut seen_entries = 0u64;
    let track_large = shared.options.top_large_files > 0;
    loop {
        seen_entries += 1;
        if (seen_entries & 15) == 0 && shared.is_cancelled() {
            unsafe {
                let _ = FindClose(handle);
            }
            return Err(CoreError::Cancelled);
        }

        let attrs = find_data.dwFileAttributes;
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;

        if is_dir {
            let name_len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let slice = &find_data.cFileName[..name_len];
            let is_dot = slice == [b'.' as u16] || slice == [b'.' as u16, b'.' as u16];
            if !is_dot {
                let name_os = std::ffi::OsString::from_wide(slice);
                let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
                subdirs.push(ChildDirEntry {
                    path: dir.join(&name_os),
                    is_reparse,
                    reparse_tag: if is_reparse { find_data.dwReserved0 } else { 0 },
                });
            }
        } else {
            // ZERO-ALLOCATION FAST PATH: ~99.9% of local files never decode cFileName or allocate PathBuf!
            let apparent =
                ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
            let is_special = (attrs & special_size_mask) != 0;
            let threshold = if track_large {
                shared.top_files_min_threshold.load(Ordering::Relaxed)
            } else {
                u64::MAX
            };

            let mut child_path_opt: Option<(PathBuf, std::ffi::OsString)> = None;
            let ondisk = if is_special {
                if shared.is_cancelled() {
                    unsafe {
                        let _ = FindClose(handle);
                    }
                    return Err(CoreError::Cancelled);
                }
                let name_len = find_data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(find_data.cFileName.len());
                let name_os = std::ffi::OsString::from_wide(&find_data.cFileName[..name_len]);
                let child_path = dir.join(&name_os);
                let sz = query_compressed_size(&child_path).unwrap_or(apparent);
                child_path_opt = Some((child_path, name_os));
                sz
            } else {
                apparent
            };

            let is_cloud_only =
                ondisk == 0 && apparent > 0 && ((attrs & cloud_mask) != 0 || in_cloud_root);

            direct_apparent += apparent;
            direct_ondisk += ondisk;
            direct_files += 1;

            if is_cloud_only {
                res.cloud_only_files += 1;
                res.cloud_only_apparent_bytes += apparent;
            } else if in_cloud_root {
                res.local_hydrated_files += 1;
            }

            if track_large && ondisk >= threshold {
                let (child_path, name_os) = child_path_opt.unwrap_or_else(|| {
                    let name_len = find_data
                        .cFileName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(find_data.cFileName.len());
                    let name_os = std::ffi::OsString::from_wide(&find_data.cFileName[..name_len]);
                    let child_path = dir.join(&name_os);
                    (child_path, name_os)
                });
                res.large_files.push(LargeFileEntry {
                    path: child_path.to_string_lossy().into_owned(),
                    name: name_os.to_string_lossy().into_owned(),
                    apparent_bytes: apparent,
                    ondisk_bytes: ondisk,
                    modified_at: filetime_to_utc(
                        find_data.ftLastWriteTime.dwLowDateTime,
                        find_data.ftLastWriteTime.dwHighDateTime,
                    ),
                    is_cloud_only,
                });
                trim_large_files(&mut res.large_files, shared);
            }
        }

        if unsafe { FindNextFileW(handle, &mut find_data) }.is_err() {
            let err = unsafe { GetLastError() };
            if err == ERROR_NO_MORE_FILES {
                break;
            }
            break;
        }
    }

    unsafe {
        let _ = FindClose(handle);
    }

    res.apparent_bytes += direct_apparent;
    res.ondisk_bytes += direct_ondisk;
    res.file_count += direct_files;
    res.dir_count += subdirs.len() as u64;

    let mut cached_hint = None;
    if direct_files > 0 {
        shared
            .files_counter
            .fetch_add(direct_files, Ordering::Relaxed);
        shared
            .ondisk_counter
            .fetch_add(direct_ondisk, Ordering::Relaxed);
        shared
            .apparent_counter
            .fetch_add(direct_apparent, Ordering::Relaxed);

        let hint = classify_path_hint(&dir_str);
        cached_hint = Some(hint);
        let slot = &mut res.category_stats[category_index(hint.1)];
        slot.0 += direct_ondisk;
        slot.1 += direct_apparent;
        slot.2 += direct_files;
    }

    shared.publish_files(&dir_str, &res.large_files);

    // Parallelize top-level and second-level branches with rayon; run deeper branches sequentially
    // to keep stack overhead minimal and cache locality hot.
    let walk_child = |child: ChildDirEntry| -> CoreResult<SubtreeResult> {
        if shared.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let child_str = child.path.to_string_lossy().to_string();
        if child.is_reparse {
            let tag_kind = classify_reparse_tag(child.reparse_tag);
            match tag_kind {
                ReparseKind::Cloud => {
                    // OneDrive cloud placeholder folder! Walk metadata ONLY (never hydrate),
                    // and record CloudRootSummary at the entry boundary.
                    let mut sub =
                        walk_dir_recursive(&child.path, Some(&dir_str), depth + 1, true, shared)?;
                    if !in_cloud_root {
                        sub.cloud_roots.push(CloudRootSummary {
                            path: child_str,
                            apparent_bytes: sub.apparent_bytes,
                            ondisk_bytes: sub.ondisk_bytes,
                            cloud_only_files: sub.cloud_only_files,
                            local_hydrated_files: sub.local_hydrated_files,
                        });
                    }
                    return Ok(sub);
                }
                ReparseKind::Junction | ReparseKind::Symlink => {
                    if shared.is_cancelled() {
                        return Err(CoreError::Cancelled);
                    }
                    // NEVER follow Junctions/Symlinks into targets (prevents double-counting D: drive
                    // and prevents infinite cycles). Record the edge for the live-data graph!
                    let mut sub = SubtreeResult::default();
                    let target = read_reparse_target(&child.path)
                        .map(|(_, t)| t)
                        .unwrap_or_default();
                    if shared.is_cancelled() {
                        return Err(CoreError::Cancelled);
                    }
                    let target_exists = !target.is_empty()
                        && !crate::volume::is_network_path(&target)
                        && Path::new(&target).exists();
                    let target_drive = normalize_drive_root(&target);
                    let cross_volume = target_drive.is_some() && target_drive != shared.root_drive;

                    sub.reparse_edges.push(ReparseEdge {
                        source_path: child_str.clone(),
                        target_path: target.clone(),
                        kind: tag_kind,
                        target_exists,
                        cross_volume,
                    });

                    if depth < shared.options.max_stored_depth {
                        let (risk_hint, category_hint) = classify_path_hint(&child_str);
                        sub.nodes.push(DirNode {
                            path: child_str,
                            name: dir_display_name(&child.path),
                            parent_path: Some(dir_str.clone()),
                            depth: depth + 1,
                            apparent_bytes: 0,
                            ondisk_bytes: 0,
                            file_count: 0,
                            dir_count: 0,
                            cloud_only_files: 0,
                            cloud_only_apparent_bytes: 0,
                            is_reparse_point: true,
                            reparse_target: if target.is_empty() {
                                None
                            } else {
                                Some(target)
                            },
                            risk_hint,
                            category_hint,
                            access_denied: false,
                            can_elevate: false,
                        });
                    }
                    return Ok(sub);
                }
                ReparseKind::Other => {
                    return Ok(SubtreeResult::default());
                }
            }
        }

        walk_dir_recursive(
            &child.path,
            Some(&dir_str),
            depth + 1,
            in_cloud_root,
            shared,
        )
    };
    let process_child = |child: ChildDirEntry| -> CoreResult<SubtreeResult> {
        let preview_path = (depth == 0 && shared.progress_cb.is_some()).then(|| child.path.clone());
        let result = walk_child(child)?;
        if let Some(path) = preview_path {
            shared.publish_folder(&path, &result);
        }
        Ok(result)
    };

    let child_results: Vec<SubtreeResult> = if depth <= 4 && subdirs.len() > 1 {
        subdirs
            .into_par_iter()
            .map(process_child)
            .collect::<CoreResult<Vec<SubtreeResult>>>()?
    } else {
        let mut out = Vec::with_capacity(subdirs.len());
        for child in subdirs {
            if shared.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            out.push(process_child(child)?);
        }
        out
    };

    for sub in child_results {
        if shared.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        res.apparent_bytes += sub.apparent_bytes;
        res.ondisk_bytes += sub.ondisk_bytes;
        res.file_count += sub.file_count;
        res.dir_count += sub.dir_count;
        res.cloud_only_files += sub.cloud_only_files;
        res.cloud_only_apparent_bytes += sub.cloud_only_apparent_bytes;
        res.local_hydrated_files += sub.local_hydrated_files;
        res.inaccessible_dirs += sub.inaccessible_dirs;
        res.elevatable_denied_dirs += sub.elevatable_denied_dirs;
        for i in 0..CATEGORY_COUNT {
            res.category_stats[i].0 += sub.category_stats[i].0;
            res.category_stats[i].1 += sub.category_stats[i].1;
            res.category_stats[i].2 += sub.category_stats[i].2;
        }
        res.nodes.extend(sub.nodes);
        res.reparse_edges.extend(sub.reparse_edges);
        res.cloud_roots.extend(sub.cloud_roots);
        res.large_files.extend(sub.large_files);
        trim_large_files(&mut res.large_files, shared);
    }

    // Store node if within configured depth and size budget (always store depths 0..=2)
    let keep_node = depth <= 2
        || (depth <= shared.options.max_stored_depth
            && (res.ondisk_bytes >= shared.options.min_stored_bytes
                || res.cloud_only_apparent_bytes >= shared.options.min_stored_bytes));
    if keep_node {
        let (risk_hint, category_hint) =
            cached_hint.unwrap_or_else(|| classify_path_hint(&dir_str));
        res.nodes.push(DirNode {
            path: dir_str,
            name: dir_display_name(dir),
            parent_path: parent.map(|s| s.to_string()),
            depth,
            apparent_bytes: res.apparent_bytes,
            ondisk_bytes: res.ondisk_bytes,
            file_count: res.file_count,
            dir_count: res.dir_count,
            cloud_only_files: res.cloud_only_files,
            cloud_only_apparent_bytes: res.cloud_only_apparent_bytes,
            is_reparse_point: false,
            reparse_target: None,
            risk_hint,
            category_hint,
            access_denied: false,
            can_elevate: false,
        });
    }

    Ok(res)
}

#[cfg(not(windows))]
fn walk_dir_recursive(
    dir: &Path,
    parent: Option<&str>,
    depth: u32,
    _in_cloud_root: bool,
    shared: &Arc<SharedScanState>,
) -> CoreResult<SubtreeResult> {
    let dir_str = dir.to_string_lossy().to_string();
    let mut res = SubtreeResult::default();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    let sub = walk_dir_recursive(&p, Some(&dir_str), depth + 1, false, shared)?;
                    res.apparent_bytes += sub.apparent_bytes;
                    res.ondisk_bytes += sub.ondisk_bytes;
                    res.file_count += sub.file_count;
                    res.dir_count += sub.dir_count + 1;
                    res.nodes.extend(sub.nodes);
                } else {
                    res.apparent_bytes += meta.len();
                    res.ondisk_bytes += meta.len();
                    res.file_count += 1;
                }
            }
        }
    }
    if depth <= shared.options.max_stored_depth {
        let (risk_hint, category_hint) = classify_path_hint(&dir_str);
        res.nodes.push(DirNode {
            path: dir_str,
            name: dir_display_name(dir),
            parent_path: parent.map(|s| s.to_string()),
            depth,
            apparent_bytes: res.apparent_bytes,
            ondisk_bytes: res.ondisk_bytes,
            file_count: res.file_count,
            dir_count: res.dir_count,
            cloud_only_files: 0,
            cloud_only_apparent_bytes: 0,
            is_reparse_point: false,
            reparse_target: None,
            risk_hint,
            category_hint,
            access_denied: false,
            can_elevate: false,
        });
    }
    Ok(res)
}

pub(crate) fn resolve_worker_threads<'a>(
    max_threads: Option<usize>,
    low_priority: bool,
    roots: impl IntoIterator<Item = &'a str>,
) -> usize {
    if let Some(n) = max_threads {
        return n.clamp(1, 16);
    }
    if roots
        .into_iter()
        .any(crate::volume::volume_incurs_seek_penalty)
    {
        return if low_priority { 1 } else { 2 };
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    if low_priority {
        (cpus / 2).clamp(4, 8)
    } else {
        cpus.clamp(4, 16)
    }
}

#[cfg(windows)]
pub(crate) fn lower_current_thread_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
pub(crate) fn lower_current_thread_priority() {}

#[cfg(windows)]
fn make_long_search_pattern(dir: &Path) -> PathBuf {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim_end_matches('\\');
    if raw.starts_with(r"\\") {
        PathBuf::from(format!(r"{trimmed}\*"))
    } else {
        PathBuf::from(format!(r"\\?\{trimmed}\*"))
    }
}

#[cfg(windows)]
fn query_compressed_size(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, NO_ERROR};
    use windows::Win32::Storage::FileSystem::GetCompressedFileSizeW;

    let raw = path.to_string_lossy();
    let extended = if raw.starts_with(r"\\?\") || raw.starts_with(r"\\") {
        raw.to_string()
    } else {
        format!(r"\\?\{raw}")
    };
    let wide: Vec<u16> = std::ffi::OsStr::new(&extended)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(wide.as_ptr()), Some(&mut high)) };
    if low == u32::MAX && unsafe { GetLastError() } != NO_ERROR {
        return None;
    }
    Some(((high as u64) << 32) | (low as u64))
}

fn dir_display_name(dir: &Path) -> String {
    dir.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| dir.to_string_lossy().to_string())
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

/// High-throughput, read-only directory size & file-count measurement using Win32
/// `FindFirstFileExW` (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`) with rayon
/// parallelism across top-level subdirectories and zero heap allocations for leaf files.
/// Never follows junctions/symlinks (and skips cloud-only offline placeholders).
pub fn measure_dir_fast_parallel(
    root: &Path,
    max_depth: u32,
    follow_cloud_reparse: bool,
    cancel: &AtomicBool,
) -> (u64, u64) {
    if cancel.load(Ordering::Acquire) {
        return (0, 0);
    }
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return (0, 0);
    };
    if meta.file_type().is_symlink() {
        return (0, 0);
    }
    if meta.is_file() {
        return (meta.len(), 1);
    }
    if !meta.is_dir() {
        return (0, 0);
    }

    #[cfg(windows)]
    {
        measure_dir_fast_parallel_win(root, max_depth, follow_cloud_reparse, cancel)
    }

    #[cfg(not(windows))]
    {
        let _ = follow_cloud_reparse;
        let mut bytes = 0u64;
        let mut files = 0u64;
        let mut stack = vec![(root.to_path_buf(), 0u32)];
        while let Some((dir, depth)) = stack.pop() {
            if cancel.load(Ordering::Acquire) || depth > max_depth {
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
                if md.file_type().is_symlink() {
                    continue;
                }
                if md.is_dir() {
                    stack.push((p, depth + 1));
                } else if md.is_file() {
                    bytes = bytes.saturating_add(md.len());
                    files = files.saturating_add(1);
                }
            }
        }
        (bytes, files)
    }
}

#[cfg(windows)]
fn measure_dir_fast_parallel_win(
    root: &Path,
    max_depth: u32,
    follow_cloud_reparse: bool,
    cancel: &AtomicBool,
) -> (u64, u64) {
    use crate::reparse::is_cloud_reparse_tag;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
    };

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }

    const CLOUD_PLACEHOLDER_MASK: u32 =
        FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0;

    fn scan_single_dir(
        dir: &Path,
        follow_cloud_reparse: bool,
        collect_subdirs: bool,
        subdirs_out: &mut Vec<PathBuf>,
        cancel: &AtomicBool,
    ) -> (u64, u64) {
        if cancel.load(Ordering::Acquire) {
            return (0, 0);
        }
        let pattern = make_long_search_pattern(dir);
        let wide: Vec<u16> = pattern
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut data = WIN32_FIND_DATAW::default();
        let handle = match unsafe {
            FindFirstFileExW(
                PCWSTR(wide.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut _ as *mut std::ffi::c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } {
            Ok(h) if h != INVALID_HANDLE_VALUE => h,
            _ => return (0, 0),
        };
        let _guard = FindGuard(handle);

        let mut bytes = 0u64;
        let mut files = 0u64;
        let mut seen = 0u64;

        loop {
            seen += 1;
            if (seen & 15) == 0 && cancel.load(Ordering::Acquire) {
                return (0, 0);
            }
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

            if is_dir {
                if collect_subdirs
                    && (!is_reparse
                        || (follow_cloud_reparse && is_cloud_reparse_tag(data.dwReserved0)))
                {
                    let name_len = data
                        .cFileName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(data.cFileName.len());
                    let slice = &data.cFileName[..name_len];
                    let is_dot = slice == [b'.' as u16] || slice == [b'.' as u16, b'.' as u16];
                    if !is_dot {
                        let name_os = std::ffi::OsString::from_wide(slice);
                        subdirs_out.push(dir.join(&name_os));
                    }
                }
            } else if (!is_reparse || follow_cloud_reparse) && (attrs & CLOUD_PLACEHOLDER_MASK) == 0
            {
                let sz = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
                bytes = bytes.saturating_add(sz);
                files = files.saturating_add(1);
            }

            if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                break;
            }
        }

        (bytes, files)
    }

    fn walk_subtree_iter(
        start: PathBuf,
        start_depth: u32,
        max_depth: u32,
        follow_cloud_reparse: bool,
        cancel: &AtomicBool,
    ) -> (u64, u64) {
        let mut total_bytes = 0u64;
        let mut total_files = 0u64;
        let mut stack: Vec<(PathBuf, u32)> = vec![(start, start_depth)];
        let mut children = Vec::with_capacity(32);

        while let Some((dir, depth)) = stack.pop() {
            if cancel.load(Ordering::Acquire) {
                return (0, 0);
            }
            children.clear();
            let descend = depth < max_depth;
            let (b, f) =
                scan_single_dir(&dir, follow_cloud_reparse, descend, &mut children, cancel);
            total_bytes = total_bytes.saturating_add(b);
            total_files = total_files.saturating_add(f);
            if descend {
                for sub in children.drain(..) {
                    stack.push((sub, depth + 1));
                }
            }
        }

        (total_bytes, total_files)
    }

    let mut top_subdirs = Vec::with_capacity(64);
    let (root_bytes, root_files) = scan_single_dir(
        root,
        follow_cloud_reparse,
        max_depth > 0,
        &mut top_subdirs,
        cancel,
    );
    if cancel.load(Ordering::Acquire) {
        return (0, 0);
    }

    let (sub_bytes, sub_files) = if top_subdirs.len() > 1 {
        top_subdirs
            .into_par_iter()
            .map(|sub| walk_subtree_iter(sub, 1, max_depth, follow_cloud_reparse, cancel))
            .reduce(
                || (0, 0),
                |a, b| (a.0.saturating_add(b.0), a.1.saturating_add(b.1)),
            )
    } else if let Some(only) = top_subdirs.into_iter().next() {
        walk_subtree_iter(only, 1, max_depth, follow_cloud_reparse, cancel)
    } else {
        (0, 0)
    };

    if cancel.load(Ordering::Acquire) {
        (0, 0)
    } else {
        (
            root_bytes.saturating_add(sub_bytes),
            root_files.saturating_add(sub_files),
        )
    }
}
