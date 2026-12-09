use crate::model::{ReparseEdge, ReparseKind};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Cleanup must not traverse links, mounted volumes or cloud placeholders.
pub fn is_cleanup_reparse(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reparse point, offline, recall on open, recall on data access.
        metadata.file_attributes() & 0x0044_1400 != 0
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
    /// Normalized lowercase target path -> list of source link paths pointing to it.
    target_to_sources: HashMap<String, Vec<String>>,
    /// Set of normalized lowercase target paths + all their ancestor directories.
    protected_ancestors: HashSet<String>,
}

impl ReparseGraph {
    pub fn from_edges(edges: Vec<ReparseEdge>) -> Self {
        let mut graph = Self::default();
        let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
        for edge in edges {
            let src_norm = normalize_key(&edge.source_path);
            let tgt_norm = normalize_key(&edge.target_path);
            if !seen_pairs.insert((src_norm, tgt_norm.clone())) {
                continue;
            }
            if matches!(edge.kind, ReparseKind::Junction | ReparseKind::Symlink) {
                let norm = tgt_norm;
                if !norm.is_empty() {
                    graph
                        .target_to_sources
                        .entry(norm.clone())
                        .or_default()
                        .push(edge.source_path.clone());

                    // Mark the target itself and every ancestor as live-referenced,
                    // so deleting a parent directory won't leave the link dangling.
                    let mut cur = Path::new(&norm);
                    loop {
                        let key = normalize_key(&cur.to_string_lossy());
                        if key.len() <= 3 {
                            break;
                        }
                        graph.protected_ancestors.insert(key);
                        match cur.parent() {
                            Some(p) if p != cur => cur = p,
                            _ => break,
                        }
                    }
                }
            }
            graph.edges.push(edge);
        }
        graph
    }

    /// Returns true if `candidate_path` IS a live link target, IS an ancestor of a live link target,
    /// OR sits inside a live link target.
    pub fn find_live_references(&self, candidate_path: &str) -> Vec<String> {
        let norm = normalize_key(candidate_path);
        let mut refs = Vec::new();
        for (target, sources) in &self.target_to_sources {
            if target == &norm
                || target.starts_with(&format!("{norm}\\"))
                || norm.starts_with(&format!("{target}\\"))
            {
                refs.extend(sources.iter().cloned());
            }
        }
        refs
    }

    pub fn is_live_referenced(&self, candidate_path: &str) -> bool {
        let norm = normalize_key(candidate_path);
        if self.protected_ancestors.contains(&norm) {
            return true;
        }
        !self.find_live_references(candidate_path).is_empty()
    }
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

    let mut buf = vec![0u8; 16 * 1024];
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
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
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
    let mut edges = Vec::new();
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
            edges.extend(probe_reparse_edges_under(&p, max_depth));
        }
    }
    edges
}

/// Fast directory-only `FindFirstFileExW` reparse point probe under `root` up to `max_depth`.
/// For `node_modules` directories, only checks direct children and `@scope/*` children without
/// descending into package internals.
#[cfg(windows)]
pub fn probe_reparse_edges_under(root: &Path, max_depth: u32) -> Vec<ReparseEdge> {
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
                let target_exists = Path::new(&target).exists();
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

    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, Mode)> = vec![(root.to_path_buf(), Mode::Normal(0))];
    let mut visited_dirs = 0usize;

    while let Some((dir, mode)) = stack.pop() {
        visited_dirs += 1;
        if visited_dirs > MAX_VISITED_DIRS {
            break;
        }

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
            _ => continue,
        };
        let _guard = FindGuard(handle);

        loop {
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
                        // Never descend into reparse points or cloud placeholders.
                    } else {
                        match mode {
                            Mode::Normal(depth) => {
                                let next_depth = depth + 1;
                                if next_depth <= max_depth
                                    && !SKIP_DIRS.contains(&name_lower.as_str())
                                {
                                    if name_lower == "node_modules" {
                                        stack.push((child, Mode::NodeModulesRoot));
                                    } else {
                                        stack.push((child, Mode::Normal(next_depth)));
                                    }
                                }
                            }
                            Mode::NodeModulesRoot => {
                                // Only step into `@scope` directories to catch scoped workspace links.
                                if name.starts_with('@') {
                                    stack.push((child, Mode::NodeModulesScope));
                                }
                            }
                            Mode::NodeModulesScope => {
                                // Stop here: do not descend into package internals.
                            }
                        }
                    }
                }
            }

            if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                break;
            }
        }
    }

    out
}

#[cfg(not(windows))]
pub fn probe_reparse_edges_under(_root: &Path, _max_depth: u32) -> Vec<ReparseEdge> {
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
}
