use crate::env_resolver::expand_windows_env;
use crate::schema::{RebuildCost, Rule, RuleAction, RulePack};
#[cfg(test)]
use chrono::{Duration, Utc};
use cleandisk_core::reparse::{
    has_plain_cleanup_ancestry, is_cleanup_reparse, is_internal_self_junction,
};
use cleandisk_core::{
    default_db_path, effective_item_timestamp, measure_dir_fast_parallel, ReparseGraph, RiskTier,
    RuleCategory,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateMatch {
    pub rule_id: String,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    pub pack_id: String,
    pub name_en: String,
    pub name_zh: String,
    pub tier: RiskTier,
    pub category: RuleCategory,
    pub action: RuleAction,
    pub rebuild_cost: RebuildCost,
    pub matched_paths: Vec<String>,
    #[serde(default)]
    pub matched_path_sizes: Vec<u64>,
    pub eligible_bytes: u64,
    pub eligible_files: u64,
    pub min_age_minutes: Option<u64>,
    pub min_age_days: Option<u64>,
    pub need_admin: bool,
    pub guard_eligible: bool,
    pub opt_in_only: bool,
    #[serde(default)]
    pub recommended: bool,
    pub required_closed_processes: Vec<String>,
    pub description_en: String,
    pub description_zh: String,
}

/// Fast read-only check of known, safe caches (L4 + zero-loss recommended L3 caches).
pub fn retain_quick_rules(packs: &mut [RulePack]) {
    for pack in packs {
        pack.rules.retain(|rule| {
            recommend_rule(&pack.pack_id, rule)
                || (rule.category == RuleCategory::BrowserCache
                    && trusted_low_cost_cache(&pack.pack_id, rule))
        });
    }
}

/// Recommends built-in, non-admin, non-opt-in, lossless regenerable caches and aged junk so
/// everyday users don't have to manually triage safe browser/IDE/package/updater/crash caches.
/// Never recommends external packs, L0/L1/L2, Admin-required, opt-in, or lossy/irreversible rules.
fn recommend_rule(pack_id: &str, rule: &Rule) -> bool {
    if !crate::loader::is_builtin_pack(pack_id)
        || rule.action != RuleAction::Quarantine
        || rule.opt_in_only
        || rule.need_admin
    {
        return false;
    }
    match rule.tier {
        RiskTier::L4 => matches!(
            rule.rebuild_cost,
            RebuildCost::None | RebuildCost::Instant | RebuildCost::Redownload
        ),
        RiskTier::L3 => matches!(
            rule.rebuild_cost,
            RebuildCost::None | RebuildCost::Instant | RebuildCost::Redownload
        ),
        _ => false,
    }
}

fn trusted_low_cost_cache(pack_id: &str, rule: &Rule) -> bool {
    crate::loader::is_builtin_pack(pack_id)
        && rule.tier == RiskTier::L4
        && rule.action == RuleAction::Quarantine
        && !rule.opt_in_only
        && !rule.need_admin
        && matches!(rule.rebuild_cost, RebuildCost::None | RebuildCost::Instant)
}

#[cfg(test)]
#[test]
fn quick_scan_includes_browser_caches_and_excludes_opt_in_models() {
    let mut packs = crate::load_builtin_packs().unwrap();
    retain_quick_rules(&mut packs);
    let desktop = packs
        .iter()
        .find(|pack| pack.pack_id == "desktop-apps")
        .unwrap();
    for browser in ["chrome", "edge", "firefox", "brave", "vivaldi", "opera"] {
        let id = format!("{browser}-browser-cache");
        let rule = desktop.rules.iter().find(|rule| rule.id == id).unwrap();
        assert!(recommend_rule(&desktop.pack_id, rule));
    }
    assert!(!desktop
        .rules
        .iter()
        .any(|rule| rule.id == "chrome-ondevice-ai-model"));
}

#[cfg(test)]
#[test]
fn default_recommendations_require_builtin_non_admin_lossless_rules() {
    let packs = crate::load_builtin_packs().unwrap();
    let mut recommended = 0;
    for pack in packs {
        for rule in pack.rules {
            assert!(!recommend_rule("external-rules", &rule));
            if recommend_rule(&pack.pack_id, &rule) {
                assert!(!rule.opt_in_only);
                assert!(!rule.need_admin);
                assert_eq!(rule.action, RuleAction::Quarantine);
                assert!(!matches!(
                    rule.rebuild_cost,
                    RebuildCost::Lossy | RebuildCost::Irreversible
                ));
                assert!(matches!(rule.tier, RiskTier::L3 | RiskTier::L4));
                recommended += 1;
            }
        }
    }
    assert!(recommended >= 20);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationSummary {
    pub total_reclaimable_l4_bytes: u64,
    pub total_reclaimable_l3_bytes: u64,
    pub total_special_l2_bytes: u64,
    pub total_os_api_l1_bytes: u64,
    pub candidates: Vec<CandidateMatch>,
}

impl EvaluationSummary {
    pub fn refresh_totals(&mut self) {
        self.total_reclaimable_l4_bytes = 0;
        self.total_reclaimable_l3_bytes = 0;
        self.total_special_l2_bytes = 0;
        self.total_os_api_l1_bytes = 0;
        for candidate in &self.candidates {
            let file_cleanup = matches!(
                candidate.action,
                RuleAction::Quarantine | RuleAction::RecycleBin
            );
            match candidate.tier {
                RiskTier::L4 if file_cleanup => {
                    self.total_reclaimable_l4_bytes += candidate.eligible_bytes
                }
                RiskTier::L3 if file_cleanup => {
                    self.total_reclaimable_l3_bytes += candidate.eligible_bytes
                }
                RiskTier::L2 => self.total_special_l2_bytes += candidate.eligible_bytes,
                RiskTier::L1 => self.total_os_api_l1_bytes += candidate.eligible_bytes,
                _ => {}
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationProgress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    pub checked_rules: usize,
    pub total_rules: usize,
    pub matched_rules: usize,
    pub found_bytes: u64,
    pub current_rule_zh: String,
    pub current_rule_en: String,
}

/// Evaluates all path-anchored rules in read-only mode (never mutates the filesystem).
/// Safe to invoke continuously from CLI or Tauri UI.
pub fn evaluate_rules_readonly(
    packs: &[RulePack],
    volume_filter: Option<&str>,
) -> EvaluationSummary {
    evaluate_rules_readonly_with_progress::<fn(EvaluationProgress)>(packs, volume_filter, None)
}

/// Evaluates all path-anchored rules in read-only mode while emitting incremental progress updates.
pub fn evaluate_rules_readonly_with_progress<F>(
    packs: &[RulePack],
    volume_filter: Option<&str>,
    on_progress: Option<F>,
) -> EvaluationSummary
where
    F: Fn(EvaluationProgress) + Send + Sync,
{
    let cancel = AtomicBool::new(false);
    evaluate_rules_readonly_filtered(packs, volume_filter, &cancel, |_| false, on_progress)
}

pub fn evaluate_rules_readonly_filtered<F, P>(
    packs: &[RulePack],
    volume_filter: Option<&str>,
    cancel: &AtomicBool,
    is_protected: P,
    on_progress: Option<F>,
) -> EvaluationSummary
where
    F: Fn(EvaluationProgress) + Send + Sync,
    P: Fn(&str) -> bool + Sync,
{
    let empty_graph = ReparseGraph::default();
    evaluate_rules_readonly_with_graph(
        packs,
        volume_filter,
        cancel,
        &empty_graph,
        is_protected,
        on_progress,
    )
}

pub fn evaluate_rules_readonly_with_graph<F, P>(
    packs: &[RulePack],
    volume_filter: Option<&str>,
    cancel: &AtomicBool,
    reparse_graph: &ReparseGraph,
    is_protected: P,
    on_progress: Option<F>,
) -> EvaluationSummary
where
    F: Fn(EvaluationProgress) + Send + Sync,
    P: Fn(&str) -> bool + Sync,
{
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    let mut flat_rules: Vec<(&str, &Rule)> = packs
        .iter()
        .flat_map(|p| p.rules.iter().map(move |r| (p.pack_id.as_str(), r)))
        .filter(|(_, r)| !r.paths.is_empty() && r.tier != RiskTier::L0)
        .collect();
    // Schedule heavy OS-store / cloud rules first so rayon never tail-stalls on them.
    flat_rules.sort_by_key(|(_, r)| match r.action {
        RuleAction::OsApiDism => 0u8,
        RuleAction::OsApiCleanmgr | RuleAction::DehydrateCloud => 1,
        RuleAction::InAppGuideOnly | RuleAction::RelocateRecommend => 2,
        _ => 3,
    });

    let total_rules = flat_rules.len();
    let checked = AtomicUsize::new(0);
    let matched = AtomicUsize::new(0);
    let found = AtomicU64::new(0);

    let vol_prefix = volume_filter
        .map(normalize_vol_prefix)
        .filter(|s| !s.is_empty());
    let sys_drive = system_drive_prefix();

    if let Some(ref cb) = on_progress {
        cb(EvaluationProgress {
            volume: vol_prefix.clone(),
            checked_rules: 0,
            total_rules,
            matched_rules: 0,
            found_bytes: 0,
            current_rule_zh: String::new(),
            current_rule_en: String::new(),
        });
    }

    let mut candidates: Vec<CandidateMatch> = flat_rules
        .into_par_iter()
        .filter_map(|(pack_id, rule)| {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let res = evaluate_single_rule(
                pack_id,
                rule,
                vol_prefix.as_deref(),
                &sys_drive,
                cancel,
                reparse_graph,
                &is_protected,
            );
            let done = checked.fetch_add(1, Ordering::Relaxed) + 1;
            let (m_cnt, f_bytes) = if let Some(ref cand) = res {
                (
                    matched.fetch_add(1, Ordering::Relaxed) + 1,
                    found.fetch_add(cand.eligible_bytes, Ordering::Relaxed) + cand.eligible_bytes,
                )
            } else {
                (
                    matched.load(Ordering::Relaxed),
                    found.load(Ordering::Relaxed),
                )
            };
            if let Some(ref cb) = on_progress {
                cb(EvaluationProgress {
                    volume: vol_prefix.clone(),
                    checked_rules: done,
                    total_rules,
                    matched_rules: m_cnt,
                    found_bytes: f_bytes,
                    current_rule_zh: rule.name_zh.clone(),
                    current_rule_en: rule.name_en.clone(),
                });
            }
            res
        })
        .collect();

    candidates.sort_by(|a, b| {
        b.eligible_bytes
            .cmp(&a.eligible_bytes)
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });

    let mut summary = EvaluationSummary {
        total_reclaimable_l4_bytes: 0,
        total_reclaimable_l3_bytes: 0,
        total_special_l2_bytes: 0,
        total_os_api_l1_bytes: 0,
        candidates,
    };
    summary.refresh_totals();
    summary
}

pub(crate) fn normalize_vol_prefix(v: &str) -> String {
    let trimmed = v.trim().trim_end_matches(['\\', '/']).to_ascii_uppercase();
    if trimmed.len() == 1 && trimmed.as_bytes()[0].is_ascii_alphabetic() {
        format!("{trimmed}:")
    } else if trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        trimmed[..2].to_string()
    } else {
        trimmed
    }
}

pub(crate) fn system_drive_prefix() -> String {
    std::env::var("SYSTEMDRIVE")
        .ok()
        .map(|s| normalize_vol_prefix(&s))
        .filter(|s| s.len() == 2)
        .unwrap_or_else(|| "C:".to_string())
}

pub(crate) fn path_starts_with_volume(path: &str, vp: &str) -> bool {
    let up = path.to_ascii_uppercase();
    if !up.starts_with(vp) {
        return false;
    }
    matches!(up.as_bytes().get(vp.len()), None | Some(b'\\' | b'/'))
}

fn is_mirrorable_category(category: RuleCategory) -> bool {
    matches!(
        category,
        RuleCategory::DevToolchain
            | RuleCategory::AiAgent
            | RuleCategory::BrowserCache
            | RuleCategory::DesktopApp
            | RuleCategory::SystemTemp
    )
}

pub(crate) fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    }
}

/// If `expanded` (or its static prefix before a wildcard) resolves across an NTFS
/// junction/symlink onto `vp`, return the canonical target pattern on `vp`.
fn resolve_reparse_onto_volume(expanded: &str, vp: &str) -> Option<String> {
    if let Some(wild_idx) = expanded.find(['*', '?']) {
        let prefix_part = &expanded[..wild_idx];
        let sep_idx = prefix_part.rfind(['\\', '/'])?;
        let base = &expanded[..sep_idx];
        let suffix = &expanded[sep_idx..];
        let canon = std::fs::canonicalize(base).ok()?;
        let canon_str = strip_verbatim_prefix(&canon);
        if path_starts_with_volume(&canon_str, vp) {
            return Some(format!(
                "{}{}",
                canon_str.trim_end_matches(['\\', '/']),
                suffix
            ));
        }
        None
    } else {
        let canon = std::fs::canonicalize(expanded).ok()?;
        let canon_str = strip_verbatim_prefix(&canon);
        if path_starts_with_volume(&canon_str, vp) {
            Some(canon_str)
        } else {
            None
        }
    }
}

/// Mirrors safe user/program-data/temp rule paths onto a non-system drive (e.g. C:\Users\me\.cargo -> D:\Users\me\.cargo).
fn mirror_path_to_volume(expanded: &str, vp: &str) -> Option<String> {
    let bytes = expanded.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || (bytes[2] != b'\\' && bytes[2] != b'/')
    {
        return None;
    }
    if path_starts_with_volume(expanded, vp) {
        return None;
    }
    let rest = &expanded[3..];
    let rest_lower = rest.replace('/', "\\").to_ascii_lowercase();
    let allowed = rest_lower.starts_with("users\\")
        || rest_lower.starts_with("programdata\\")
        || rest_lower == "temp"
        || rest_lower.starts_with("temp\\");
    if !allowed {
        return None;
    }
    Some(format!("{vp}\\{rest}"))
}

fn push_unique_path(resolved: &mut Vec<PathBuf>, seen: &mut HashSet<String>, path: PathBuf) {
    let key = strip_verbatim_prefix(&path)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if seen.insert(key) {
        resolved.push(path);
    }
}

fn expand_pattern_into(
    pattern: &str,
    excludes: &CleanupExclusions,
    cancel: &AtomicBool,
    resolved: &mut Vec<PathBuf>,
    seen: &mut HashSet<String>,
) {
    if cancel.load(Ordering::Acquire) {
        return;
    }
    if pattern.contains('*') || pattern.contains('?') {
        if let Ok(entries) = glob::glob(pattern) {
            for entry in entries.flatten() {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                if !excludes.matches(&entry) {
                    push_unique_path(resolved, seen, entry);
                }
            }
        }
    } else {
        let p = PathBuf::from(pattern);
        if p.exists() && !excludes.matches(&p) {
            push_unique_path(resolved, seen, p);
        }
    }
}

fn evaluate_single_rule(
    pack_id: &str,
    rule: &Rule,
    vol_prefix: Option<&str>,
    sys_drive: &str,
    cancel: &AtomicBool,
    reparse_graph: &ReparseGraph,
    is_protected: &(dyn Fn(&str) -> bool + Sync),
) -> Option<CandidateMatch> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let excludes = CleanupExclusions::new(&rule.exclude_patterns)?;
    let mut resolved_paths: Vec<PathBuf> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let is_non_system_vol = vol_prefix
        .map(|vp| !vp.eq_ignore_ascii_case(sys_drive))
        .unwrap_or(false);
    let can_mirror = is_non_system_vol
        && is_mirrorable_category(rule.category)
        && rule.action != RuleAction::RelocateRecommend;

    for raw in &rule.paths {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let Some(expanded) = expand_windows_env(raw) else {
            continue;
        };
        if let Some(vp) = vol_prefix {
            if path_starts_with_volume(&expanded, vp) {
                expand_pattern_into(
                    &expanded,
                    &excludes,
                    cancel,
                    &mut resolved_paths,
                    &mut seen_paths,
                );
            } else if can_mirror {
                if let Some(canon) = resolve_reparse_onto_volume(&expanded, vp) {
                    expand_pattern_into(
                        &canon,
                        &excludes,
                        cancel,
                        &mut resolved_paths,
                        &mut seen_paths,
                    );
                }
                if let Some(mirrored) = mirror_path_to_volume(&expanded, vp) {
                    expand_pattern_into(
                        &mirrored,
                        &excludes,
                        cancel,
                        &mut resolved_paths,
                        &mut seen_paths,
                    );
                }
            }
        } else {
            expand_pattern_into(
                &expanded,
                &excludes,
                cancel,
                &mut resolved_paths,
                &mut seen_paths,
            );
        }
    }

    if cancel.load(Ordering::Acquire) || resolved_paths.is_empty() {
        return None;
    }

    let cutoff = cleanup_cutoff(rule.min_age_minutes, rule.min_age_days)?;

    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut matched_strs = Vec::new();
    let mut matched_sizes = Vec::new();

    for p in resolved_paths {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let (b, f) = measure_cleanup_path(
            &p,
            cutoff,
            &excludes,
            rule.action,
            cancel,
            reparse_graph,
            is_protected,
        );
        if b > 0 || f > 0 {
            total_bytes += b;
            total_files += f;
            matched_strs.push(p.to_string_lossy().to_string());
            matched_sizes.push(b);
        }
    }

    if matched_strs.is_empty() {
        return None;
    }

    Some(CandidateMatch {
        rule_id: rule.id.clone(),
        exclude_patterns: rule.exclude_patterns.clone(),
        pack_id: pack_id.to_string(),
        name_en: rule.name_en.clone(),
        name_zh: rule.name_zh.clone(),
        tier: rule.tier,
        category: rule.category,
        action: rule.action,
        rebuild_cost: rule.rebuild_cost,
        matched_paths: matched_strs,
        matched_path_sizes: matched_sizes,
        eligible_bytes: total_bytes,
        eligible_files: total_files,
        min_age_minutes: rule.min_age_minutes,
        min_age_days: rule.min_age_days,
        need_admin: rule.need_admin,
        guard_eligible: rule.guard_eligible,
        opt_in_only: rule.opt_in_only,
        recommended: recommend_rule(pack_id, rule),
        required_closed_processes: rule.required_closed_processes.clone(),
        description_en: rule.description_en.clone(),
        description_zh: rule.description_zh.clone(),
    })
}

pub fn cleanup_cutoff(minutes: Option<u64>, days: Option<u64>) -> Option<Option<SystemTime>> {
    match (minutes, days) {
        (None, None) => Some(None),
        _ => {
            let mins = minutes
                .unwrap_or(0)
                .max(days.unwrap_or(0).saturating_mul(1440));
            let seconds = mins.checked_mul(60)?;
            SystemTime::now()
                .checked_sub(std::time::Duration::from_secs(seconds))
                .map(Some)
        }
    }
}

pub struct CleanupExclusions {
    patterns: Vec<glob::Pattern>,
}

impl CleanupExclusions {
    pub fn new(patterns: &[String]) -> Option<Self> {
        let patterns = patterns
            .iter()
            .map(|pattern| {
                let normalized = pattern.replace('\\', "/").to_ascii_lowercase();
                let glob = if normalized.contains(['*', '?', '[']) {
                    normalized
                } else {
                    format!("*{normalized}*")
                };
                glob::Pattern::new(&glob)
            })
            .collect::<Result<_, _>>()
            .ok()?;
        Some(Self { patterns })
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn matches(&self, path: &Path) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        let normalized = path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        self.patterns
            .iter()
            .any(|pattern| pattern.matches(&normalized))
    }
}

/// Safe non-hydrating recursive size measurement skipping Junctions/Symlinks.
#[cfg(test)]
fn measure_path_readonly(
    root: &Path,
    cutoff: Option<SystemTime>,
    excludes: &[String],
    action: RuleAction,
) -> (u64, u64) {
    let never = AtomicBool::new(false);
    measure_path_readonly_cancelable(root, cutoff, excludes, action, &never, &|_| false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedDirStat {
    fingerprint: String,
    bytes: u64,
    files: u64,
}

fn dir_stat_cache_file() -> Option<PathBuf> {
    default_db_path()
        .parent()
        .map(|p| p.join("dir-stat-cache.json"))
}

fn dir_stat_cache() -> &'static Mutex<HashMap<String, CachedDirStat>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedDirStat>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let loaded = dir_stat_cache_file()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<HashMap<String, CachedDirStat>>(&raw).ok())
            .unwrap_or_default();
        Mutex::new(loaded)
    })
}

fn persist_dir_stat_cache(map: &HashMap<String, CachedDirStat>) {
    let Some(path) = dir_stat_cache_file() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(map) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn dir_stat_key(path: &Path) -> String {
    strip_verbatim_prefix(path)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn is_winsxs_dir(path: &Path) -> bool {
    let key = dir_stat_key(path);
    key.ends_with(r"\windows\winsxs")
}

fn path_stamp(path: &Path) -> String {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return "0".to_string();
    };
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let len = if md.is_file() { md.len() } else { 0 };
    format!("{mtime}:{len}")
}

/// Fast O(1) CBS/WinSxS freshness fingerprint (< 0.5 ms).
/// Windows TrustedInstaller updates WinSxS / Manifests / servicing\Sessions\Sessions.xml on
/// every Windows Update, feature installation, or DISM /StartComponentCleanup run.
fn winsxs_fingerprint(root: &Path) -> String {
    let win_dir = root.parent().unwrap_or(root);
    let probes = [
        root.to_path_buf(),
        root.join("Manifests"),
        root.join("Backup"),
        root.join("Temp"),
        win_dir
            .join("servicing")
            .join("Sessions")
            .join("Sessions.xml"),
        win_dir.join("servicing").join("Version"),
    ];
    probes
        .iter()
        .map(|p| path_stamp(p))
        .collect::<Vec<_>>()
        .join("|")
}

/// Invalidates cached directory statistics (e.g. immediately after running DISM cleanup).
pub fn invalidate_dir_stat_cache(path: &Path) {
    let key = dir_stat_key(path);
    if let Ok(mut guard) = dir_stat_cache().lock() {
        if guard.remove(&key).is_some() {
            persist_dir_stat_cache(&guard);
        }
    }
}

/// Safe non-hydrating recursive size measurement skipping Junctions/Symlinks with cancel support.
pub(crate) fn measure_path_readonly_cancelable(
    root: &Path,
    cutoff: Option<SystemTime>,
    excludes: &[String],
    action: RuleAction,
    cancel: &AtomicBool,
    is_protected: &(dyn Fn(&str) -> bool + Sync),
) -> (u64, u64) {
    let Some(excludes) = CleanupExclusions::new(excludes) else {
        return (0, 0);
    };
    let empty_graph = ReparseGraph::default();
    measure_cleanup_path(
        root,
        cutoff,
        &excludes,
        action,
        cancel,
        &empty_graph,
        is_protected,
    )
}

fn measure_cleanup_path(
    root: &Path,
    cutoff: Option<SystemTime>,
    excludes: &CleanupExclusions,
    action: RuleAction,
    cancel: &AtomicBool,
    reparse_graph: &ReparseGraph,
    is_protected: &(dyn Fn(&str) -> bool + Sync),
) -> (u64, u64) {
    let mutating = matches!(action, RuleAction::Quarantine | RuleAction::RecycleBin);
    let root_str = root.to_string_lossy();
    if cancel.load(Ordering::Acquire)
        || excludes.matches(root)
        || (mutating
            && (is_protected(&root_str)
                || reparse_graph.is_live_referenced(&root_str)
                || !has_plain_cleanup_ancestry(root)))
    {
        return (0, 0);
    }
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return (0, 0);
    };
    if meta.file_type().is_symlink() || (mutating && is_cleanup_reparse(&meta)) {
        return (0, 0);
    }
    if meta.is_file() {
        if let Some(cut) = cutoff {
            if effective_item_timestamp(&meta, None)
                .map(|ts| ts >= cut)
                .unwrap_or(true)
            {
                return (0, 0);
            }
        }
        return (meta.len(), 1);
    }

    if mutating && cutoff.is_none() {
        let Ok(entries) = std::fs::read_dir(root) else {
            return (0, 0);
        };
        let children: Vec<_> = entries
            .flatten()
            .take_while(|_| !cancel.load(Ordering::Acquire))
            .collect();
        let blocked = |path: &Path| {
            let text = path.to_string_lossy();
            excludes.matches(path)
                || is_protected(&text)
                || reparse_graph.is_live_referenced_outside(&text, &root_str)
        };
        let measure = |entry: std::fs::DirEntry| {
            if cancel.load(Ordering::Acquire) {
                return (0, 0);
            }
            let path = entry.path();
            // Windows DirEntry already holds the file metadata. Directories
            // still need the full subtree and internal junction checks.
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() && !is_cleanup_reparse(&meta) {
                    return if blocked(&path) {
                        (0, 0)
                    } else {
                        (meta.len(), 1)
                    };
                }
            }
            measure_cache_subtree_in_scope(&path, Some(root), &blocked, cancel)
                .map(|(b, f, _)| (b, f))
                .unwrap_or((0, 0))
        };
        return children.into_par_iter().map(measure).reduce(
            || (0u64, 0u64),
            |a, b| (a.0.saturating_add(b.0), a.1.saturating_add(b.1)),
        );
    }

    if !mutating && cutoff.is_none() && excludes.is_empty() {
        let is_cloud_action = action == RuleAction::DehydrateCloud;
        if is_winsxs_dir(root) {
            let key = dir_stat_key(root);
            let fp = winsxs_fingerprint(root);
            if let Ok(guard) = dir_stat_cache().lock() {
                if let Some(cached) = guard.get(&key) {
                    if cached.fingerprint == fp && (cached.bytes > 0 || cached.files > 0) {
                        return (cached.bytes, cached.files);
                    }
                }
            }
            let measured = measure_dir_fast_parallel(root, 14, false, cancel);
            if !cancel.load(Ordering::Acquire) && (measured.0 > 0 || measured.1 > 0) {
                if let Ok(mut guard) = dir_stat_cache().lock() {
                    guard.insert(
                        key,
                        CachedDirStat {
                            fingerprint: fp,
                            bytes: measured.0,
                            files: measured.1,
                        },
                    );
                    persist_dir_stat_cache(&guard);
                }
            }
            return measured;
        }
        return measure_dir_fast_parallel(root, 14, is_cloud_action, cancel);
    }

    let is_cloud_action = action == RuleAction::DehydrateCloud;
    let max_depth: u32 = if mutating && cutoff.is_some() { 12 } else { 14 };

    let walk_branch = |start_dir: PathBuf,
                       start_depth: u32,
                       start_parent_created: Option<SystemTime>|
     -> (u64, u64) {
        let mut bytes = 0u64;
        let mut files = 0u64;
        let mut visited = 0u64;
        let mut stack: Vec<(PathBuf, u32, Option<SystemTime>)> =
            vec![(start_dir, start_depth, start_parent_created)];

        while let Some((dir, depth, parent_created)) = stack.pop() {
            if cancel.load(Ordering::Acquire) {
                return (0, 0);
            }
            if depth > max_depth {
                continue;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                visited += 1;
                if (visited & 15) == 0 && cancel.load(Ordering::Acquire) {
                    return (0, 0);
                }
                let p = entry.path();
                let p_str = p.to_string_lossy();
                if excludes.matches(&p)
                    || (mutating
                        && (is_protected(&p_str)
                            || reparse_graph.is_live_referenced_outside(&p_str, &root_str)))
                {
                    continue;
                }
                // On Windows, DirEntry::metadata() reuses WIN32_FIND_DATAW directly (0 extra syscalls)
                // without following symlinks/junctions.
                let Ok(md) = entry.metadata() else {
                    continue;
                };
                if mutating && is_cleanup_reparse(&md) {
                    continue;
                }
                if md.file_type().is_symlink() && !is_cloud_action {
                    continue;
                }
                if md.is_dir() {
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        let attrs = md.file_attributes();
                        if (attrs & 0x0400) != 0 && !is_cloud_action {
                            continue;
                        }
                    }
                    let next_parent_created = [parent_created, md.created().ok()]
                        .into_iter()
                        .flatten()
                        .max();
                    stack.push((p, depth + 1, next_parent_created));
                } else if md.is_file() {
                    if let Some(cut) = cutoff {
                        if effective_item_timestamp(&md, parent_created)
                            .map(|ts| ts >= cut)
                            .unwrap_or(true)
                        {
                            continue;
                        }
                    }
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        let attrs = md.file_attributes();
                        let is_cloud_placeholder = (attrs & 0x0040_1000) != 0;
                        if is_cloud_placeholder {
                            continue;
                        }
                    }
                    bytes = bytes.saturating_add(md.len());
                    files = files.saturating_add(1);
                }
            }
        }
        (bytes, files)
    };

    // Split top-level subdirectories across rayon threads for large age-gated trees (e.g. %TEMP%, OneDrive).
    let Ok(root_rd) = std::fs::read_dir(root) else {
        return (0, 0);
    };
    let mut direct_bytes = 0u64;
    let mut direct_files = 0u64;
    let mut top_subdirs: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
    for entry in root_rd.flatten() {
        if cancel.load(Ordering::Acquire) {
            return (0, 0);
        }
        let p = entry.path();
        let p_str = p.to_string_lossy();
        if excludes.matches(&p)
            || (mutating
                && (is_protected(&p_str)
                    || reparse_graph.is_live_referenced_outside(&p_str, &root_str)))
        {
            continue;
        }
        let Ok(md) = entry.metadata() else {
            continue;
        };
        if mutating && is_cleanup_reparse(&md) {
            continue;
        }
        if md.file_type().is_symlink() && !is_cloud_action {
            continue;
        }
        if md.is_dir() {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if (md.file_attributes() & 0x0400) != 0 && !is_cloud_action {
                    continue;
                }
            }
            top_subdirs.push((p, md.created().ok()));
        } else if md.is_file() {
            if let Some(cut) = cutoff {
                if effective_item_timestamp(&md, None)
                    .map(|ts| ts >= cut)
                    .unwrap_or(true)
                {
                    continue;
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if (md.file_attributes() & 0x0040_1000) != 0 {
                    continue;
                }
            }
            direct_bytes = direct_bytes.saturating_add(md.len());
            direct_files = direct_files.saturating_add(1);
        }
    }

    let (sub_bytes, sub_files) = if top_subdirs.len() > 1 {
        top_subdirs
            .into_par_iter()
            .map(|(dir, created)| walk_branch(dir, 1, created))
            .reduce(
                || (0u64, 0u64),
                |a, b| (a.0.saturating_add(b.0), a.1.saturating_add(b.1)),
            )
    } else if let Some((dir, created)) = top_subdirs.into_iter().next() {
        walk_branch(dir, 1, created)
    } else {
        (0, 0)
    };

    if cancel.load(Ordering::Acquire) {
        (0, 0)
    } else {
        (
            direct_bytes.saturating_add(sub_bytes),
            direct_files.saturating_add(sub_files),
        )
    }
}

/// An unaged cache child is staged as a unit. Any unsafe or unreadable descendant rejects that child.
pub fn measure_plain_subtree(
    root: &Path,
    is_blocked: &dyn Fn(&Path) -> bool,
    cancel: &AtomicBool,
) -> Option<(u64, u64)> {
    measure_cache_subtree_in_scope(root, None, is_blocked, cancel).map(|(b, f, _)| (b, f))
}

/// Measures a cache child directory/file within an optional parent cleanup `scope_root`.
/// When `scope_root` is `Some`, strictly self-contained internal NTFS junctions (whose target
/// resolves strictly inside `scope_root`, such as Bun's global install cache) are counted as
/// 0 bytes without traversing them and flagged via the returned `has_internal_junction` bool;
/// any external junction, symlink, cloud placeholder, or blocked/unreadable file still rejects
/// the entire child.
pub fn measure_cache_subtree_in_scope(
    root: &Path,
    scope_root: Option<&Path>,
    is_blocked: &dyn Fn(&Path) -> bool,
    cancel: &AtomicBool,
) -> Option<(u64, u64, bool)> {
    enum Inspected {
        Meta(std::fs::Metadata),
        InternalJunction,
    }

    let inspect_meta = |path: &Path, meta: std::fs::Metadata| -> Option<Inspected> {
        if cancel.load(Ordering::Acquire) || is_blocked(path) {
            return None;
        }
        if is_cleanup_reparse(&meta) {
            if scope_root.is_some_and(|sr| is_internal_self_junction(path, sr)) {
                return Some(Inspected::InternalJunction);
            }
            return None;
        }
        Some(Inspected::Meta(meta))
    };

    let root_meta_raw = std::fs::symlink_metadata(root).ok()?;
    let root_meta = match inspect_meta(root, root_meta_raw)? {
        Inspected::InternalJunction => return Some((0, 0, true)),
        Inspected::Meta(m) => m,
    };
    if root_meta.is_file() {
        return Some((root_meta.len(), 1, false));
    }
    if !root_meta.is_dir() {
        return None;
    }

    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut has_internal_junction = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            match inspect_meta(&path, meta)? {
                Inspected::InternalJunction => {
                    has_internal_junction = true;
                }
                Inspected::Meta(meta) => {
                    if meta.is_dir() {
                        stack.push(path);
                    } else if meta.is_file() {
                        bytes = bytes.saturating_add(meta.len());
                        files = files.saturating_add(1);
                    } else {
                        return None;
                    }
                }
            }
        }
    }
    Some((bytes, files, has_internal_junction))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn exclusions_follow_windows_globs_and_never_treat_a_suffix_as_a_substring() {
        let excludes =
            CleanupExclusions::new(&["*.pst".into(), r"*\_MEI*".into(), "*Session?".into()])
                .unwrap();
        assert!(excludes.matches(Path::new(r"D:\Users\Temp\mail.PST")));
        assert!(excludes.matches(Path::new(r"D:\Users\Temp\_MEI332\worker.exe")));
        assert!(excludes.matches(Path::new(r"D:\Users\Temp\SessionA")));
        assert!(!excludes.matches(Path::new(r"D:\Users\Temp\mail.pst.tmp")));
        assert!(CleanupExclusions::new(&["[".into()]).is_none());
    }

    #[test]
    fn read_only_preview_rejects_a_whole_mixed_cache_child() {
        let root =
            std::env::temp_dir().join(format!("cleandisk-mixed-cache-{}", std::process::id()));
        let nested = root.join("segment");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("index"), b"mixed").unwrap();
        std::fs::write(nested.join("Local State"), b"protected").unwrap();
        std::fs::write(root.join("cache.bin"), b"cache").unwrap();
        let (bytes, files) = measure_path_readonly_cancelable(
            &root,
            None,
            &[],
            RuleAction::Quarantine,
            &AtomicBool::new(false),
            &|path| path.ends_with("Local State"),
        );
        assert_eq!((bytes, files), (5, 1));
        assert!(nested.join("Local State").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn normalizes_volume_prefixes_consistently() {
        assert_eq!(normalize_vol_prefix("d"), "D:");
        assert_eq!(normalize_vol_prefix("d:"), "D:");
        assert_eq!(normalize_vol_prefix("d:\\"), "D:");
        assert_eq!(normalize_vol_prefix("  C:/ "), "C:");
    }

    #[test]
    fn mirrors_only_safe_non_os_subtrees() {
        assert_eq!(
            mirror_path_to_volume(r"C:\Users\alice\.cargo\registry\cache", "D:").as_deref(),
            Some(r"D:\Users\alice\.cargo\registry\cache")
        );
        assert_eq!(
            mirror_path_to_volume(r"C:\ProgramData\Package Cache", "D:").as_deref(),
            Some(r"D:\ProgramData\Package Cache")
        );
        assert_eq!(
            mirror_path_to_volume(r"C:\Temp", "D:").as_deref(),
            Some(r"D:\Temp")
        );
        assert_eq!(mirror_path_to_volume(r"C:\Windows\Temp", "D:"), None);
        assert_eq!(
            mirror_path_to_volume(r"C:\Program Files\App\cache", "D:"),
            None
        );
        assert_eq!(mirror_path_to_volume(r"D:\Users\alice\.cargo", "D:"), None);
    }

    #[test]
    fn restricts_mirrorable_categories_to_safe_ones() {
        assert!(is_mirrorable_category(RuleCategory::DevToolchain));
        assert!(is_mirrorable_category(RuleCategory::AiAgent));
        assert!(is_mirrorable_category(RuleCategory::BrowserCache));
        assert!(is_mirrorable_category(RuleCategory::DesktopApp));
        assert!(is_mirrorable_category(RuleCategory::SystemTemp));
        assert!(!is_mirrorable_category(RuleCategory::SystemCore));
        assert!(!is_mirrorable_category(RuleCategory::WindowsUpdate));
        assert!(!is_mirrorable_category(RuleCategory::Ms365Accounts));
        assert!(!is_mirrorable_category(RuleCategory::CloudSync));
    }

    #[test]
    fn progress_events_include_normalized_volume_tag() {
        let events = Mutex::new(Vec::<Option<String>>::new());
        let _ = evaluate_rules_readonly_with_progress(
            &[],
            Some("d:\\"),
            Some(|p: EvaluationProgress| {
                events.lock().unwrap().push(p.volume);
            }),
        );
        assert_eq!(*events.lock().unwrap(), vec![Some("D:".to_string())]);
    }

    #[test]
    fn measurement_exempts_freshly_created_file_with_old_mtime() {
        let dir = std::env::temp_dir().join(format!("cleandisk-eval-ts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fpath = dir.join("unpacked.bin");
        let f = std::fs::File::create(&fpath).unwrap();
        std::io::Write::write_all(&mut &f, b"payload-12345").unwrap();
        f.set_modified(SystemTime::from(Utc::now() - Duration::days(30)))
            .unwrap();
        drop(f);

        let cutoff = Some(SystemTime::from(Utc::now() - Duration::days(7)));
        let (bytes, files) = measure_path_readonly(&dir, cutoff, &[], RuleAction::Quarantine);
        assert_eq!((bytes, files), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_temp_rule_excludes_dedicated_temp_subrules() {
        let packs = crate::load_builtin_packs().unwrap();
        let rule = packs
            .iter()
            .flat_map(|p| &p.rules)
            .find(|r| r.id == "win-user-temp-old")
            .expect("win-user-temp-old rule");
        let excludes = CleanupExclusions::new(&rule.exclude_patterns).unwrap();
        for excluded in [
            r"C:\Users\dev\AppData\Local\Temp\Diagnostics",
            r"C:\Users\dev\AppData\Local\Temp\Diagnostics\POWERPNT\Primary.log",
            r"C:\Users\dev\AppData\Local\Temp\WinGet\pkg.exe",
            r"C:\Users\dev\AppData\Local\Temp\vscode-stable-x64\setup.exe",
            r"C:\Users\dev\AppData\Local\Temp\NuGetScratch\abc.tmp",
            r"C:\Users\dev\AppData\Local\Temp\SymbolCache\foo.pdb",
            r"C:\Users\dev\AppData\Local\Temp\DiagOutputDir\trace.etl",
            r"C:\Users\dev\AppData\Local\Temp\cursor-sandbox-cache\a.bin",
        ] {
            assert!(
                excludes.matches(Path::new(excluded)),
                "win-user-temp-old must exclude dedicated subrule path: {excluded}"
            );
        }
        assert!(!excludes.matches(Path::new(r"C:\Users\dev\AppData\Local\Temp\random.tmp")));
        assert!(!excludes.matches(Path::new(
            r"C:\Users\dev\AppData\Local\Temp\DiagnosticsOther\note.tmp"
        )));
    }
}
