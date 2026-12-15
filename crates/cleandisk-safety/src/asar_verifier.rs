use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingKind {
    RealMissing,
    ForeignArch,
    BuildArtifact,
    NestedNodeModules,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsarHealthStatus {
    Ok,
    WarnUpstreamUnpacked,
    Broken,
    NoUnpackedFiles,
    ReadError,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsarAppReport {
    pub app_root: String,
    pub asar_path: String,
    pub expected_unpacked: usize,
    pub present_unpacked: usize,
    pub missing_total: usize,
    pub real_missing: usize,
    pub missing_bytes: u64,
    pub status: AsarHealthStatus,
    pub sample_real_missing: Vec<String>,
    pub error: Option<String>,
}

/// Gate 6 (Post-Flight Health Check): Parses Electron `app.asar` binary header JSON
/// and verifies every file marked `unpacked: true` exists inside `app.asar.unpacked`,
/// classifying upstream/foreign-arch false positives from real damage.
pub fn verify_single_asar(asar_path: &Path) -> AsarAppReport {
    let app_root = asar_path
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(asar_path)
        .to_string_lossy()
        .to_string();

    let unpacked_dir = PathBuf::from(format!("{}.unpacked", asar_path.to_string_lossy()));

    let unpacked_list = match parse_asar_unpacked_entries(asar_path) {
        Ok(list) => list,
        Err(err) => {
            return AsarAppReport {
                app_root,
                asar_path: asar_path.to_string_lossy().to_string(),
                expected_unpacked: 0,
                present_unpacked: 0,
                missing_total: 0,
                real_missing: 0,
                missing_bytes: 0,
                status: AsarHealthStatus::ReadError,
                sample_real_missing: Vec::new(),
                error: Some(err),
            };
        }
    };

    if unpacked_list.is_empty() {
        return AsarAppReport {
            app_root,
            asar_path: asar_path.to_string_lossy().to_string(),
            expected_unpacked: 0,
            present_unpacked: 0,
            missing_total: 0,
            real_missing: 0,
            missing_bytes: 0,
            status: AsarHealthStatus::NoUnpackedFiles,
            sample_real_missing: Vec::new(),
            error: None,
        };
    }

    static FOREIGN_RE: OnceLock<Regex> = OnceLock::new();
    static NESTED_NM_RE: OnceLock<Regex> = OnceLock::new();
    static BUILD_DIR_RE: OnceLock<Regex> = OnceLock::new();
    let foreign_re = FOREIGN_RE.get_or_init(|| {
        Regex::new(r"(?i)(darwin|macos|mac-|linux|arm64|aarch64|win32-arm64|universal)").unwrap()
    });
    let nested_nm_re = NESTED_NM_RE
        .get_or_init(|| Regex::new(r"(?i)node_modules\\[^\\]+\\node_modules\\").unwrap());
    let build_dir_re = BUILD_DIR_RE.get_or_init(|| Regex::new(r"(?i)\\build\\").unwrap());

    let mut missing_total = 0usize;
    let mut real_missing = 0usize;
    let mut missing_bytes = 0u64;
    let mut sample_real_missing = Vec::new();

    for (rel_path, size) in &unpacked_list {
        let full = unpacked_dir.join(rel_path);
        if !full.exists() {
            missing_total += 1;
            missing_bytes += *size;
            if classify_missing(rel_path, foreign_re, nested_nm_re, build_dir_re)
                == MissingKind::RealMissing
            {
                real_missing += 1;
                if sample_real_missing.len() < 10 {
                    sample_real_missing.push(rel_path.clone());
                }
            }
        }
    }

    let present_unpacked = unpacked_list.len().saturating_sub(missing_total);
    let status = if missing_total == 0 {
        AsarHealthStatus::Ok
    } else if real_missing == 0 {
        AsarHealthStatus::WarnUpstreamUnpacked
    } else {
        AsarHealthStatus::Broken
    };

    AsarAppReport {
        app_root,
        asar_path: asar_path.to_string_lossy().to_string(),
        expected_unpacked: unpacked_list.len(),
        present_unpacked,
        missing_total,
        real_missing,
        missing_bytes,
        status,
        sample_real_missing,
        error: None,
    }
}

/// Discovers and verifies Electron apps across standard Windows installation roots.
pub fn sweep_electron_apps(extra_roots: &[PathBuf]) -> Vec<AsarAppReport> {
    let mut roots: Vec<PathBuf> = extra_roots.to_vec();
    for env_var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(v) = std::env::var(env_var) {
            roots.push(PathBuf::from(v));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs"));
    }

    let mut asars: Vec<PathBuf> = roots
        .into_par_iter()
        .filter(|r| r.is_dir())
        .flat_map(|r| {
            let mut local = Vec::new();
            find_asars_bounded(&r, 0, 4, &mut local);
            local
        })
        .collect();
    asars.sort();
    asars.dedup();

    let mut reports: Vec<AsarAppReport> = asars.par_iter().map(|p| verify_single_asar(p)).collect();
    reports.sort_by_key(|r| match r.status {
        AsarHealthStatus::Broken => 0,
        AsarHealthStatus::ReadError => 1,
        AsarHealthStatus::WarnUpstreamUnpacked => 2,
        AsarHealthStatus::Ok => 3,
        AsarHealthStatus::NoUnpackedFiles => 4,
    });
    reports
}

fn find_asars_bounded(dir: &Path, depth: u32, max_depth: u32, out: &mut Vec<PathBuf>) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    const SKIP_DIRS: &[&str] = &[
        "windowsapps",
        "windows defender",
        "windows security",
        "windows kits",
        "windows nt",
        "windows media player",
        "windows mail",
        "internet explorer",
        "common files",
        "node_modules",
        ".git",
    ];
    let mut subdirs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        #[cfg(windows)]
        let Ok(md) = entry.metadata() else {
            continue;
        };
        #[cfg(not(windows))]
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_file() {
            if entry.file_name().eq_ignore_ascii_case("app.asar") {
                out.push(p);
            }
        } else if md.is_dir() && depth < max_depth {
            let name_low = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !SKIP_DIRS.contains(&name_low.as_str()) {
                subdirs.push(p);
            }
        }
    }
    if depth == 0 && subdirs.len() > 1 {
        let nested: Vec<PathBuf> = subdirs
            .into_par_iter()
            .flat_map(|sub| {
                let mut local = Vec::new();
                find_asars_bounded(&sub, depth + 1, max_depth, &mut local);
                local
            })
            .collect();
        out.extend(nested);
    } else {
        for sub in subdirs {
            find_asars_bounded(&sub, depth + 1, max_depth, out);
        }
    }
}

fn parse_asar_unpacked_entries(asar_path: &Path) -> Result<Vec<(String, u64)>, String> {
    let mut f = File::open(asar_path).map_err(|e| e.to_string())?;
    let mut header = [0u8; 16];
    f.read_exact(&mut header).map_err(|e| e.to_string())?;
    let json_len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    if json_len == 0 || json_len > 64 * 1024 * 1024 {
        return Err(format!("Invalid asar header json size: {json_len}"));
    }

    let mut json_bytes = vec![0u8; json_len];
    f.read_exact(&mut json_bytes).map_err(|e| e.to_string())?;
    let val: serde_json::Value = serde_json::from_slice(&json_bytes).map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    walk_asar_json(&val, "", false, &mut out);
    Ok(out)
}

fn walk_asar_json(
    node: &serde_json::Value,
    prefix: &str,
    inherited_unpacked: bool,
    out: &mut Vec<(String, u64)>,
) {
    let Some(files_map) = node.get("files").and_then(|v| v.as_object()) else {
        return;
    };
    for (name, child) in files_map {
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}\\{name}")
        };
        let unpacked =
            inherited_unpacked || child.get("unpacked").and_then(|v| v.as_bool()) == Some(true);
        if child.get("files").is_some() {
            walk_asar_json(child, &rel, unpacked, out);
        } else if unpacked {
            let size = child.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            out.push((rel, size));
        }
    }
}

fn classify_missing(
    rel_path: &str,
    foreign_re: &Regex,
    nested_nm_re: &Regex,
    build_dir_re: &Regex,
) -> MissingKind {
    if nested_nm_re.is_match(rel_path) {
        return MissingKind::NestedNodeModules;
    }
    if foreign_re.is_match(rel_path) {
        return MissingKind::ForeignArch;
    }
    let lower = rel_path.to_ascii_lowercase();
    for ext in [
        ".lib",
        ".vcxproj",
        ".vcxproj.filters",
        ".pdb",
        ".obj",
        ".h",
        ".hpp",
        ".cc",
        ".cpp",
        ".nupkg",
    ] {
        if lower.ends_with(ext) {
            return MissingKind::BuildArtifact;
        }
    }
    if build_dir_re.is_match(rel_path) {
        return MissingKind::BuildArtifact;
    }
    MissingKind::RealMissing
}
