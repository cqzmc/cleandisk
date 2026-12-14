use crate::evaluator::CandidateMatch;
use crate::schema::{Rule, RulePack};
use chrono::{Duration, Utc};
use cleandisk_core::ReparseGraph;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Context-verified scanner for developer build artifacts (`target/`, `node_modules/`).
/// Strictly enforces:
/// 1. Sibling marker file exists (`Cargo.toml` / `package.json`)
/// 2. Path does NOT sit inside any protected app bundle (callback `is_protected`)
/// 3. Path is NOT referenced by any live Junction/Symlink (`reparse_graph`)
/// 4. Directory newest file mtime satisfies `min_age_days`
pub fn scan_contextual_artifacts<F>(
    search_root: &Path,
    packs: &[RulePack],
    max_depth: u32,
    reparse_graph: &ReparseGraph,
    is_protected: F,
) -> Vec<CandidateMatch>
where
    F: Fn(&str) -> bool,
{
    let contextual_rules: Vec<(&str, &Rule)> = packs
        .iter()
        .flat_map(|p| p.rules.iter().map(move |r| (p.pack_id.as_str(), r)))
        .filter(|(_, r)| r.match_dir_name.is_some() && !r.require_sibling_files.is_empty())
        .collect();

    if contextual_rules.is_empty() || !search_root.is_dir() {
        return Vec::new();
    }

    let skip_dirs = [
        "$recycle.bin",
        "system volume information",
        "windows",
        "program files",
        "program files (x86)",
        ".git",
        ".rustup",
        ".cleandiskvault",
    ];

    let mut hits: Vec<(usize, PathBuf, u64, u64)> = Vec::new();
    let mut stack: Vec<(PathBuf, u32)> = vec![(search_root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if depth > max_depth {
            continue;
        }
        let dir_str = dir.to_string_lossy().to_string();
        if is_protected(&dir_str) {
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
            if !md.is_dir() || md.file_type().is_symlink() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if (md.file_attributes() & 0x0400) != 0 {
                    continue;
                }
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let name_lower = name.to_ascii_lowercase();
            if skip_dirs.contains(&name_lower.as_str()) {
                continue;
            }

            let p_str = p.to_string_lossy().to_string();
            if is_protected(&p_str) {
                continue;
            }

            let mut matched_rule_idx = None;
            for (idx, (_, rule)) in contextual_rules.iter().enumerate() {
                let target_name = rule.match_dir_name.as_deref().unwrap_or("");
                if !name.eq_ignore_ascii_case(target_name) {
                    continue;
                }
                let has_sibling = rule
                    .require_sibling_files
                    .iter()
                    .any(|sib| dir.join(sib).is_file());
                if !has_sibling {
                    continue;
                }
                if rule.forbid_live_reparse_target && reparse_graph.is_live_referenced(&p_str) {
                    continue;
                }

                let (bytes, files, newest) = measure_subtree_with_newest(&p);
                if bytes < 10 * 1024 * 1024 {
                    continue;
                }
                // Oversized build artifacts (>= 512 MiB) should always surface for explicit L3 opt-in
                // review even if compiled recently, so active 10+ GiB Rust `target/` folders are never hidden.
                if let Some(days) = rule.min_age_days {
                    if bytes < 512 * 1024 * 1024 {
                        let cutoff = SystemTime::from(Utc::now() - Duration::days(days as i64));
                        if newest >= cutoff {
                            continue;
                        }
                    }
                }
                hits.push((idx, p.clone(), bytes, files));
                matched_rule_idx = Some(idx);
                break;
            }

            // Do not descend inside a matched or too-fresh target/ or node_modules/
            let is_artifact_dir = name_lower == "node_modules"
                || (name_lower == "target" && dir.join("Cargo.toml").is_file());
            if matched_rule_idx.is_none() && !is_artifact_dir {
                stack.push((p, depth + 1));
            }
        }
    }

    let mut out = Vec::new();
    for (idx, (pack_id, rule)) in contextual_rules.iter().enumerate() {
        let mut paths = Vec::new();
        let mut sizes = Vec::new();
        let mut total_bytes = 0u64;
        let mut total_files = 0u64;
        for (h_idx, p, b, f) in &hits {
            if *h_idx == idx {
                paths.push(p.to_string_lossy().to_string());
                sizes.push(*b);
                total_bytes += *b;
                total_files += *f;
            }
        }
        if !paths.is_empty() {
            out.push(CandidateMatch {
                rule_id: rule.id.clone(),
                exclude_patterns: rule.exclude_patterns.clone(),
                pack_id: (*pack_id).to_string(),
                name_en: rule.name_en.clone(),
                name_zh: rule.name_zh.clone(),
                tier: rule.tier,
                category: rule.category,
                action: rule.action,
                rebuild_cost: rule.rebuild_cost,
                matched_paths: paths,
                matched_path_sizes: sizes,
                eligible_bytes: total_bytes,
                eligible_files: total_files,
                min_age_minutes: rule.min_age_minutes,
                min_age_days: rule.min_age_days,
                need_admin: rule.need_admin,
                guard_eligible: rule.guard_eligible,
                recommended: false,
                opt_in_only: rule.opt_in_only,
                required_closed_processes: rule.required_closed_processes.clone(),
                description_en: rule.description_en.clone(),
                description_zh: rule.description_zh.clone(),
            });
        }
    }
    out
}

fn measure_subtree_with_newest(root: &Path) -> (u64, u64, SystemTime) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut newest = SystemTime::UNIX_EPOCH;
    let mut stack = vec![root.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&cur) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if md.file_type().is_symlink() {
                continue;
            }
            if md.is_dir() {
                stack.push(p);
            } else if md.is_file() {
                bytes += md.len();
                files += 1;
                if let Ok(m) = md.modified() {
                    if m > newest {
                        newest = m;
                    }
                }
            }
        }
    }
    (bytes, files, newest)
}
