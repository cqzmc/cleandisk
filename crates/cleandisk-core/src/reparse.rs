use crate::model::{ReparseEdge, ReparseKind};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Cleanup must not traverse links, mounted volumes or cloud placeholders.
pub fn is_cleanup_reparse(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reparse point, offline, recall on open/data access, or explicitly pinned.
        metadata.file_attributes() & 0x004c_1400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub fn has_plain_cleanup_ancestry(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        && path
            .ancestors()
            .all(|part| std::fs::symlink_metadata(part).is_ok_and(|md| !is_cleanup_reparse(&md)))
}

pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

/// Detects all Microsoft Cloud Files Filter reparse tags (OneDrive, iCloud, etc.):
/// `IO_REPARSE_TAG_CLOUD` through `IO_REPARSE_TAG_CLOUD_F` (`0x9000_001A` .. `0x9000_F01A`).
pub fn is_cloud_reparse_tag(tag: u32) -> bool {
    (tag & 0xFFFF_0FFF) == 0x9000_001A
}

pub fn classify_reparse_tag(tag: u32) -> ReparseKind {
    if tag == IO_REPARSE_TAG_MOUNT_POINT {
        ReparseKind::Junction
    } else if tag == IO_REPARSE_TAG_SYMLINK {
        ReparseKind::Symlink
    } else if is_cloud_reparse_tag(tag) {
        ReparseKind::Cloud
    } else {
        ReparseKind::Other
    }
}

/// Global reverse index mapping target paths -> source Junction/Symlink paths.
/// Used by safety gates to prevent deleting any directory referenced by an active link.
#[derive(Debug, Default, Clone)]
pub struct ReparseGraph {
    pub edges: Vec<ReparseEdge>,
    /// Normalized lowercase target path -> list of `(normalized_source, original_source)` links pointing to it.
    /// Stored in a `BTreeMap` for O(depth log E + descendant matches) prefix & ancestor lookups.
    target_to_sources: BTreeMap<String, Vec<(String, String)>>,
}

fn path_contains_or_eq(parent_norm: &str, child_norm: &str) -> bool {
    !parent_norm.is_empty()
        && (child_norm == parent_norm
            || child_norm
                .strip_prefix(parent_norm)
                .is_some_and(|rest| rest.starts_with('\\')))
}

impl ReparseGraph {
    pub fn from_edges(edges: Vec<ReparseEdge>) -> Self {
        let mut graph = Self::default();
        let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
        for edge in edges {
            let src_norm = normalize_key(&edge.source_path);
            let tgt_norm = normalize_key(&edge.target_path);
            let is_compat = is_windows_compat_junction(&src_norm, &tgt_norm);
            let is_non_owning = is_non_owning_tool_junction(&src_norm, &tgt_norm);
            if !seen_pairs.insert((src_norm.clone(), tgt_norm.clone())) {
                continue;
            }
            if edge.target_exists
                && matches!(edge.kind, ReparseKind::Junction | ReparseKind::Symlink)
                && !is_compat
                && !is_non_owning
            {
                let norm = tgt_norm;
                if !norm.is_empty() {
                    graph
                        .target_to_sources
                        .entry(norm)
                        .or_default()
                        .push((src_norm, edge.source_path.clone()));
                }
            }
            graph.edges.push(edge);
        }
        graph
    }

    /// Returns all active link sources sitting OUTSIDE `scope_root` whose target overlaps
    /// `candidate_path` (same path, ancestor, or descendant). Self-contained junctions where
    /// both source and target live inside `scope_root` (e.g. Bun's internal cache junctions)
    /// are excluded because cleaning `scope_root` as a unit leaves no dangling external links.
    pub fn find_live_references_outside(
        &self,
        candidate_path: &str,
        scope_root: &str,
    ) -> Vec<String> {
        if self.target_to_sources.is_empty() {
            return Vec::new();
        }
        let norm = normalize_key(candidate_path);
        if norm.is_empty() {
            return Vec::new();
        }
        let scope_norm = normalize_key(scope_root);
        let mut refs = Vec::new();

        // 1. Exact target and ancestor targets (`target` contains `norm`): O(depth * log E)
        let mut cur: &str = &norm;
        loop {
            if let Some(sources) = self.target_to_sources.get(cur) {
                for (src_norm, src_raw) in sources {
                    if !path_contains_or_eq(&scope_norm, src_norm) {
                        refs.push(src_raw.clone());
                    }
                }
            }
            let Some(slash) = cur.rfind('\\') else {
                break;
            };
            if slash <= 2 {
                if cur.len() > 3 {
                    cur = &cur[..3];
                    continue;
                }
                break;
            }
            cur = &cur[..slash];
        }

        // 2. Descendant targets (`norm` contains `target`): O(log E + matching descendants)
        let desc_prefix = if norm.ends_with('\\') {
            norm.clone()
        } else {
            format!("{norm}\\")
        };
        for (target, sources) in self.target_to_sources.range(desc_prefix.clone()..) {
            if !target.starts_with(&desc_prefix) {
                break;
            }
            for (src_norm, src_raw) in sources {
                if !path_contains_or_eq(&scope_norm, src_norm) {
                    refs.push(src_raw.clone());
                }
            }
        }
        refs
    }

    /// Returns true if `candidate_path` IS a live link target, IS an ancestor of a live link target,
    /// OR sits inside a live link target referenced from OUTSIDE `candidate_path`.
    pub fn find_live_references(&self, candidate_path: &str) -> Vec<String> {
        self.find_live_references_outside(candidate_path, candidate_path)
    }

    /// Fast short-circuiting membership check (zero Vec / String clones).
    pub fn is_live_referenced_outside(&self, candidate_path: &str, scope_root: &str) -> bool {
        if self.target_to_sources.is_empty() {
            return false;
        }
        let norm = normalize_key(candidate_path);
        if norm.is_empty() {
            return false;
        }
        let scope_norm = normalize_key(scope_root);
        self.is_live_referenced_outside_norm(&norm, &scope_norm)
    }

    fn is_live_referenced_outside_norm(&self, norm: &str, scope_norm: &str) -> bool {
        // 1. Exact & ancestor targets: O(depth * log E)
        let mut cur: &str = norm;
        loop {
            if let Some(sources) = self.target_to_sources.get(cur) {
                if sources
                    .iter()
                    .any(|(src_norm, _)| !path_contains_or_eq(scope_norm, src_norm))
                {
                    return true;
                }
            }
            let Some(slash) = cur.rfind('\\') else {
                break;
            };
            if slash <= 2 {
                if cur.len() > 3 {
                    cur = &cur[..3];
                    continue;
                }
                break;
            }
            cur = &cur[..slash];
        }

        // 2. Descendant targets: O(log E + first match)
        let desc_prefix = if norm.ends_with('\\') {
            norm.to_string()
        } else {
            format!("{norm}\\")
        };
        for (target, sources) in self.target_to_sources.range(desc_prefix.clone()..) {
            if !target.starts_with(&desc_prefix) {
                break;
            }
            if sources
                .iter()
                .any(|(src_norm, _)| !path_contains_or_eq(scope_norm, src_norm))
            {
                return true;
            }
        }
        false
    }

    pub fn is_live_referenced(&self, candidate_path: &str) -> bool {
        if self.target_to_sources.is_empty() {
            return false;
        }
        let norm = normalize_key(candidate_path);
        if norm.is_empty() {
            return false;
        }
        self.is_live_referenced_outside_norm(&norm, &norm)
    }
}

/// Returns true ONLY when `path` is an NTFS Junction (`IO_REPARSE_TAG_MOUNT_POINT`) whose
/// resolved target lives strictly inside `scope_root` (never outside, never a symlink or cloud placeholder).
pub fn is_internal_self_junction(path: &Path, scope_root: &Path) -> bool {
    let Some((kind, target)) = read_reparse_target(path) else {
        return false;
    };
    if kind != ReparseKind::Junction || target.is_empty() {
        return false;
    }
    let scope_norm = normalize_key(&scope_root.to_string_lossy());
    let target_norm = normalize_key(&target);
    path_contains_or_eq(&scope_norm, &target_norm)
}

fn normalize_key(path: &str) -> String {
    let mut s = path.trim().replace('/', "\\").to_ascii_lowercase();
    while s.ends_with('\\') && s.len() > 3 {
        s.pop();
    }
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_string();
    }
    s
}

/// Returns true for non-owning tool bookkeeping / ephemeral sandbox CWD junctions and
/// self-referential descendant loops whose presence must NOT poison an entire workspace tree:
/// - pnpm content-addressable store back-links (`*\pnpm\store\*\projects\*`, `*\pnpm-store\*\projects\*`)
/// - Ephemeral AI sandbox CWD bind junctions (`*\.sandbox\cwd\*`, `*\codexsandboxoffline\*`)
/// - Self-looping junctions whose link itself lives inside its own target (`D:\proj\alias -> D:\proj`)
pub fn is_non_owning_tool_junction(src_norm: &str, tgt_norm: &str) -> bool {
    if src_norm.is_empty() || tgt_norm.is_empty() {
        return false;
    }
    // Self-loop: the junction sits inside its own target directory.
    if path_contains_or_eq(tgt_norm, src_norm) {
        return true;
    }
    // pnpm v10/v11 store -> project bookkeeping links
    if (src_norm.contains("\\pnpm\\store\\") || src_norm.contains("\\pnpm-store\\"))
        && src_norm.contains("\\projects\\")
    {
        return true;
    }
    // Ephemeral AI sandbox CWD bind mounts
    if src_norm.contains("\\.sandbox\\cwd\\") || src_norm.contains("\\codexsandboxoffline\\") {
        return true;
    }
    false
}

/// Returns true for Windows built-in legacy compatibility junctions created by OS Setup
/// (e.g. `Users\<name>\Local Settings -> AppData\Local`, `Application Data -> AppData\Roaming`,
/// `My Documents -> Documents`, `ProgramData\Application Data -> ProgramData`,
/// `Documents and Settings -> Users`).
///
/// Treating these OS shims as live user links would falsely mark every file under
/// `AppData`, `ProgramData`, `Documents`, `Pictures`, `Videos`, and `Music` as
/// `is_live_referenced`, blocking Smart Cleanup, Orphan Cleanup, and Duplicate Deduplication.
pub fn is_windows_compat_junction(src_norm: &str, tgt_norm: &str) -> bool {
    fn strip_drive(p: &str) -> Option<(&str, &str)> {
        let b = p.as_bytes();
        if b.len() >= 4 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            Some((&p[..2], &p[3..]))
        } else {
            None
        }
    }

    let (Some((src_drv, src_rel)), Some((tgt_drv, tgt_rel))) =
        (strip_drive(src_norm), strip_drive(tgt_norm))
    else {
        return false;
    };

    if src_drv == tgt_drv
        && matches!(
            (src_rel, tgt_rel),
            ("documents and settings", "users")
                | ("users\\all users", "programdata")
                | ("users\\default user", "users\\default")
                | ("programdata\\application data", "programdata")
                | ("programdata\\desktop", "users\\public\\desktop")
                | ("programdata\\documents", "users\\public\\documents")
                | (
                    "programdata\\start menu",
                    "programdata\\microsoft\\windows\\start menu"
                )
                | (
                    "programdata\\templates",
                    "programdata\\microsoft\\windows\\templates"
                )
                | ("users\\public\\documents\\my music", "users\\public\\music")
                | (
                    "users\\public\\documents\\my pictures",
                    "users\\public\\pictures"
                )
                | (
                    "users\\public\\documents\\my videos",
                    "users\\public\\videos"
                )
        )
    {
        return true;
    }

    // Per-user compatibility junctions under `Users\<user>\...`
    let Some(src_after_users) = src_rel.strip_prefix("users\\") else {
        return false;
    };
    let Some((src_user, rest_s)) = src_after_users.split_once('\\') else {
        return false;
    };
    if src_user.is_empty() {
        return false;
    }

    if src_drv == tgt_drv {
        if let Some((tgt_user, rest_t)) = tgt_rel
            .strip_prefix("users\\")
            .and_then(|s| s.split_once('\\'))
        {
            if tgt_user == src_user
                && matches!(
                    (rest_s, rest_t),
                    ("application data", "appdata\\roaming")
                        | ("local settings", "appdata\\local")
                        | ("my documents", "documents")
                        | ("cookies", "appdata\\local\\microsoft\\windows\\inetcookies")
                        | ("cookies", "appdata\\roaming\\microsoft\\windows\\cookies")
                        | (
                            "nethood",
                            "appdata\\roaming\\microsoft\\windows\\network shortcuts"
                        )
                        | (
                            "printhood",
                            "appdata\\roaming\\microsoft\\windows\\printer shortcuts"
                        )
                        | ("recent", "appdata\\roaming\\microsoft\\windows\\recent")
                        | ("sendto", "appdata\\roaming\\microsoft\\windows\\sendto")
                        | (
                            "start menu",
                            "appdata\\roaming\\microsoft\\windows\\start menu"
                        )
                        | (
                            "templates",
                            "appdata\\roaming\\microsoft\\windows\\templates"
                        )
                        | ("documents\\my music", "music")
                        | ("documents\\my pictures", "pictures")
                        | ("documents\\my videos", "videos")
                        | ("appdata\\local\\application data", "appdata\\local")
                        | (
                            "appdata\\local\\history",
                            "appdata\\local\\microsoft\\windows\\history"
                        )
                        | (
                            "appdata\\local\\temporary internet files",
                            "appdata\\local\\microsoft\\windows\\inetcache"
                        )
                        | (
                            "appdata\\local\\microsoft\\windows\\temporary internet files",
                            "appdata\\local\\microsoft\\windows\\inetcache"
                        )
                )
            {
                return true;
            }
        }
    }

    // Redirected known-folder shims (e.g. `C:\Users\u\My Documents -> D:\Documents`)
    matches!(
        rest_s,
        "my documents" | "documents\\my music" | "documents\\my pictures" | "documents\\my videos"
    ) && matches!(
        tgt_rel.rsplit('\\').next(),
        Some("documents" | "music" | "pictures" | "videos")
    )
}

/// Reads the exact target path of a Windows Junction or Symlink via `FSCTL_GET_REPARSE_POINT`
/// without opening the target or triggering cloud hydration.
#[cfg(windows)]
pub fn read_reparse_target(path: &Path) -> Option<(ReparseKind, String)> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
    use windows::Win32::System::IO::DeviceIoControl;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0, // Query metadata only — works even on restricted items
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;

    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut buf = [0u8; 16 * 1024];
    let mut returned = 0u32;
    let res = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.ok()?;

    if (returned as usize) < 16 {
        return None;
    }

    let tag = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    let kind = classify_reparse_tag(tag);

    let (sub_off, sub_len, path_buf_start) = match tag {
        IO_REPARSE_TAG_MOUNT_POINT => {
            let sub_off = u16::from_le_bytes(buf[8..10].try_into().ok()?) as usize;
            let sub_len = u16::from_le_bytes(buf[10..12].try_into().ok()?) as usize;
            (sub_off, sub_len, 16usize)
        }
        IO_REPARSE_TAG_SYMLINK => {
            if (returned as usize) < 20 {
                return None;
            }
            let sub_off = u16::from_le_bytes(buf[8..10].try_into().ok()?) as usize;
            let sub_len = u16::from_le_bytes(buf[10..12].try_into().ok()?) as usize;
            (sub_off, sub_len, 20usize)
        }
        _ => return Some((kind, String::new())),
    };

    let start = path_buf_start + sub_off;
    let end = start + sub_len;
    if end > returned as usize || sub_len % 2 != 0 {
        return None;
    }

    let u16s: Vec<u16> = buf[start..end]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let raw = String::from_utf16_lossy(&u16s);
    let cleaned = raw
        .strip_prefix(r"\??\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .unwrap_or(&raw)
        .to_string();

    Some((kind, cleaned))
}

#[cfg(not(windows))]
pub fn read_reparse_target(_path: &Path) -> Option<(ReparseKind, String)> {
    None
}

/// Fast targeted scan of `%USERPROFILE%` (depth <= 5) and `%PROGRAMDATA%` (depth <= 3)
/// using Win32 `FindFirstFileExW` to discover live NTFS Junctions / Symlinks on cold start,
/// eliminating protection blind spots when cleaning a non-system drive before scanning `C:`.
pub fn probe_user_and_programdata_reparse_edges() -> Vec<ReparseEdge> {
    probe_user_and_programdata_reparse_edges_cancellable(&AtomicBool::new(false))
}

pub fn probe_user_and_programdata_reparse_edges_cancellable(
    cancel: &AtomicBool,
) -> Vec<ReparseEdge> {
    let mut roots = Vec::new();
    let mut seen_roots = HashSet::new();

    let candidates: [(Option<std::ffi::OsString>, u32); 2] = [
        (std::env::var_os("USERPROFILE"), 5),
        (std::env::var_os("PROGRAMDATA"), 3),
    ];

    for (raw, max_depth) in candidates {
        let Some(val) = raw else {
            continue;
        };
        let p = PathBuf::from(val);
        if !p.is_dir() {
            continue;
        }
        let key = normalize_key(&p.to_string_lossy());
        if seen_roots.insert(key) {
            roots.push((p, max_depth));
        }
    }

    roots
        .into_par_iter()
        .flat_map(|(p, max_depth)| probe_reparse_edges_under_cancellable(&p, max_depth, cancel))
        .collect()
}

/// Fast directory-only `FindFirstFileExW` reparse point probe under `root` up to `max_depth`.
/// For `node_modules` directories, only checks direct children and `@scope/*` children without
/// descending into package internals.
#[cfg(windows)]
pub fn probe_reparse_edges_under(root: &Path, max_depth: u32) -> Vec<ReparseEdge> {
    probe_reparse_edges_under_cancellable(root, max_depth, &AtomicBool::new(false))
}

#[cfg(windows)]
pub fn probe_reparse_edges_under_cancellable(
    root: &Path,
    max_depth: u32,
    cancel: &AtomicBool,
) -> Vec<ReparseEdge> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
        WIN32_FIND_DATAW,
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Normal(u32),
        NodeModulesRoot,
        NodeModulesScope,
    }

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }

    const SKIP_DIRS: &[&str] = &[
        ".git",
        ".hg",
        ".svn",
        "$recycle.bin",
        "system volume information",
    ];
    const MAX_VISITED_DIRS: usize = 30_000;

    fn drive_letter_upper(path: &str) -> Option<u8> {
        let b = path.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            Some(b[0].to_ascii_uppercase())
        } else {
            None
        }
    }

    fn record_edge(child: &Path, out: &mut Vec<ReparseEdge>) {
        if let Some((kind, target)) = read_reparse_target(child) {
            if matches!(kind, ReparseKind::Junction | ReparseKind::Symlink) && !target.is_empty() {
                let src_str = child.to_string_lossy().to_string();
                let cross_volume = match (drive_letter_upper(&src_str), drive_letter_upper(&target))
                {
                    (Some(a), Some(b)) => a != b,
                    _ => false,
                };
                // Never call `exists()` on UNC/SMB paths to avoid 15-30s uncancellable kernel stalls.
                let target_exists =
                    !crate::volume::is_network_path(&target) && Path::new(&target).exists();
                out.push(ReparseEdge {
                    source_path: src_str,
                    target_path: target,
                    kind,
                    target_exists,
                    cross_volume,
                });
            }
        }
    }

    fn probe_dir(
        dir: &Path,
        mode: Mode,
        max_depth: u32,
        visited: &AtomicUsize,
        cancel: &AtomicBool,
    ) -> Vec<ReparseEdge> {
        if cancel.load(Ordering::Relaxed)
            || visited.fetch_add(1, Ordering::Relaxed) >= MAX_VISITED_DIRS
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut children: Vec<(PathBuf, Mode)> = Vec::new();

        let mut pattern = dir.as_os_str().to_os_string();
        let dir_s = dir.to_string_lossy();
        if !dir_s.ends_with('\\') && !dir_s.ends_with('/') {
            pattern.push("\\");
        }
        pattern.push("*");
        let wide: Vec<u16> = pattern.encode_wide().chain(std::iter::once(0)).collect();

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
            _ => return out,
        };
        {
            let _guard = FindGuard(handle);
            loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let attrs = data.dwFileAttributes;
                if (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    let name_len = data
                        .cFileName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(data.cFileName.len());
                    let name_slice = &data.cFileName[..name_len];
                    let is_dot =
                        name_slice == [b'.' as u16] || name_slice == [b'.' as u16, b'.' as u16];

                    if !is_dot {
                        let name = String::from_utf16_lossy(name_slice);
                        let name_lower = name.to_ascii_lowercase();
                        let child = dir.join(&name);
                        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

                        if is_reparse {
                            let tag = data.dwReserved0;
                            if tag == IO_REPARSE_TAG_MOUNT_POINT || tag == IO_REPARSE_TAG_SYMLINK {
                                record_edge(&child, &mut out);
                            }
                        } else {
                            match mode {
                                Mode::Normal(depth) => {
                                    let next_depth = depth + 1;
                                    if next_depth <= max_depth
                                        && !SKIP_DIRS.contains(&name_lower.as_str())
                                    {
                                        if name_lower == "node_modules" {
                                            children.push((child, Mode::NodeModulesRoot));
                                        } else {
                                            children.push((child, Mode::Normal(next_depth)));
                                        }
                                    }
                                }
                                Mode::NodeModulesRoot => {
                                    if name.starts_with('@') {
                                        children.push((child, Mode::NodeModulesScope));
                                    }
                                }
                                Mode::NodeModulesScope => {}
                            }
                        }
                    }
                }

                if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                    break;
                }
            }
        }

        if children.is_empty() || cancel.load(Ordering::Relaxed) {
            return out;
        }
        let can_parallel = matches!(mode, Mode::Normal(d) if d <= 2) && children.len() > 1;
        if can_parallel {
            let sub_edges: Vec<ReparseEdge> = children
                .into_par_iter()
                .flat_map(|(c, m)| probe_dir(&c, m, max_depth, visited, cancel))
                .collect();
            out.extend(sub_edges);
        } else {
            for (c, m) in children {
                if cancel.load(Ordering::Relaxed)
                    || visited.load(Ordering::Relaxed) >= MAX_VISITED_DIRS
                {
                    break;
                }
                out.extend(probe_dir(&c, m, max_depth, visited, cancel));
            }
        }
        out
    }

    let visited = AtomicUsize::new(0);
    probe_dir(root, Mode::Normal(0), max_depth, &visited, cancel)
}

#[cfg(not(windows))]
pub fn probe_reparse_edges_under(_root: &Path, _max_depth: u32) -> Vec<ReparseEdge> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn probe_reparse_edges_under_cancellable(
    _root: &Path,
    _max_depth: u32,
    _cancel: &AtomicBool,
) -> Vec<ReparseEdge> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_microsoft_cloud_tags() {
        assert!(is_cloud_reparse_tag(0x9000_001A));
        assert!(is_cloud_reparse_tag(0x9000_101A));
        assert!(is_cloud_reparse_tag(0x9000_F01A));
        assert!(!is_cloud_reparse_tag(IO_REPARSE_TAG_MOUNT_POINT));
        assert!(!is_cloud_reparse_tag(IO_REPARSE_TAG_SYMLINK));
    }

    #[test]
    fn reparse_graph_protects_target_and_ancestors() {
        // Reproduces the 2026-11-15 DeepSeek Harness dangling junction scenario!
        let graph = ReparseGraph::from_edges(vec![ReparseEdge {
            source_path: r"C:\Users\dev\.dsh\profiles\node_modules\@deepseek-ai\pkg".into(),
            target_path: r"D:\repo\apps\cli\node_modules\@deepseek-ai\pkg".into(),
            kind: ReparseKind::Junction,
            target_exists: true,
            cross_volume: true,
        }]);

        assert!(graph.is_live_referenced(r"D:\repo\apps\cli\node_modules"));
        assert!(graph.is_live_referenced(r"D:\repo\apps\cli\node_modules\@deepseek-ai\pkg"));
        assert!(graph.is_live_referenced(r"D:\repo\apps"));
        assert!(!graph.is_live_referenced(r"D:\other-repo\node_modules"));
    }

    #[test]
    fn ignores_windows_compat_junctions_while_protecting_real_user_junctions() {
        let mk = |src: &str, tgt: &str, cross: bool| ReparseEdge {
            source_path: src.into(),
            target_path: tgt.into(),
            kind: ReparseKind::Junction,
            target_exists: true,
            cross_volume: cross,
        };
        let graph = ReparseGraph::from_edges(vec![
            mk(r"C:\Documents and Settings", r"C:\Users", false),
            mk(r"C:\Users\All Users", r"C:\ProgramData", false),
            mk(
                r"C:\Users\alice\Local Settings",
                r"C:\Users\alice\AppData\Local",
                false,
            ),
            mk(
                r"C:\Users\alice\Application Data",
                r"C:\Users\alice\AppData\Roaming",
                false,
            ),
            mk(
                r"C:\Users\alice\AppData\Local\Application Data",
                r"C:\Users\alice\AppData\Local",
                false,
            ),
            mk(
                r"C:\Users\alice\My Documents",
                r"C:\Users\alice\Documents",
                false,
            ),
            mk(
                r"C:\Users\alice\Documents\My Pictures",
                r"C:\Users\alice\Pictures",
                false,
            ),
            mk(r"C:\ProgramData\Application Data", r"C:\ProgramData", false),
            // Real user/app junctions that MUST remain protected:
            mk(
                r"C:\Users\alice\.cursor",
                r"D:\Program Files\Cursor\CursorProfile",
                true,
            ),
            mk(
                r"C:\ProgramData\Oracle\Java\javapath",
                r"C:\ProgramData\Oracle\Java\javapath_target_1234",
                false,
            ),
        ]);

        // Standard caches, user documents, and ProgramData must NOT be falsely poisoned
        assert!(!graph.is_live_referenced(r"C:\Users\alice\AppData\Local\Temp"));
        assert!(!graph.is_live_referenced(r"C:\Users\alice\AppData\Roaming\Code\Cache"));
        assert!(!graph.is_live_referenced(r"C:\Users\alice\Documents\WeChat Files\wxid_1\File"));
        assert!(!graph.is_live_referenced(r"C:\Users\alice\Pictures\dup.jpg"));
        assert!(!graph.is_live_referenced(r"C:\ProgramData\Microsoft\Windows\WER\ReportArchive"));

        // Real junctions and their targets/ancestors MUST remain protected
        assert!(graph.is_live_referenced(r"D:\Program Files\Cursor\CursorProfile"));
        assert!(graph.is_live_referenced(r"D:\Program Files\Cursor\CursorProfile\cache"));
        assert!(graph.is_live_referenced(r"D:\Program Files\Cursor"));
        assert!(graph.is_live_referenced(r"C:\ProgramData\Oracle\Java\javapath_target_1234"));
    }

    #[test]
    fn self_contained_internal_junctions_do_not_block_cleaning_whole_cache_root() {
        let graph = ReparseGraph::from_edges(vec![ReparseEdge {
            source_path: r"C:\Users\dev\.bun\install\cache\bun-types\1.3.6@@@1".into(),
            target_path: r"C:\Users\dev\.bun\install\cache\bun-types@1.3.6@@@1".into(),
            kind: ReparseKind::Junction,
            target_exists: true,
            cross_volume: false,
        }]);

        // Cleaning the whole cache root leaves zero dangling external links.
        assert!(!graph.is_live_referenced(r"C:\Users\dev\.bun\install\cache"));
        assert!(!graph.is_live_referenced_outside(
            r"C:\Users\dev\.bun\install\cache\bun-types@1.3.6@@@1",
            r"C:\Users\dev\.bun\install\cache"
        ));
        // Deleting ONLY the target sibling without the wrapper still sees the sibling reference.
        assert!(graph.is_live_referenced(r"C:\Users\dev\.bun\install\cache\bun-types@1.3.6@@@1"));
    }

    #[test]
    fn ignores_non_owning_tool_junctions_dead_edges_and_self_loops() {
        let mk = |src: &str, tgt: &str, exists: bool| ReparseEdge {
            source_path: src.into(),
            target_path: tgt.into(),
            kind: ReparseKind::Junction,
            target_exists: exists,
            cross_volume: false,
        };
        let graph = ReparseGraph::from_edges(vec![
            // pnpm store back-reference to workspace root
            mk(
                r"D:\Users\dev\pnpm\store\v11\projects\74fe6049e414fc18",
                r"D:\Users\dev\MyRustApp",
                true,
            ),
            // Codex sandbox CWD bind mount to workspace root
            mk(
                r"C:\Users\CodexSandboxOffline\.codex\.sandbox\cwd\1a9e40bea787be20",
                r"D:\Users\dev\AnotherApp",
                true,
            ),
            // Self-referential loop inside firmware workspace
            mk(r"D:\fw\alias", r"D:\fw", true),
            // Dead junction whose target no longer exists
            mk(r"C:\Users\dev\.deadlink", r"D:\Users\dev\GoneRepo", false),
            // Real user profile relocation that MUST stay protected
            mk(
                r"C:\Users\dev\.cursor",
                r"D:\Program Files\Cursor\CursorProfile",
                true,
            ),
        ]);

        assert!(!graph.is_live_referenced(r"D:\Users\dev\MyRustApp\target\debug\incremental"));
        assert!(!graph.is_live_referenced(r"D:\Users\dev\AnotherApp\src-tauri\target"));
        assert!(!graph.is_live_referenced(r"D:\fw\build"));
        assert!(!graph.is_live_referenced(r"D:\Users\dev\GoneRepo\node_modules"));
        assert!(graph.is_live_referenced(r"D:\Program Files\Cursor\CursorProfile"));
        assert!(graph.is_live_referenced(r"D:\Program Files\Cursor\CursorProfile\cache"));
    }
}
