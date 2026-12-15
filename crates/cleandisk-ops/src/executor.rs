#[cfg(test)]
use chrono::Duration;
use chrono::Utc;
use cleandisk_core::reparse::{has_plain_cleanup_ancestry, is_cleanup_reparse};
use cleandisk_core::{
    default_db_path, effective_item_timestamp, probe_volume_info, ReparseGraph, RiskTier,
};
#[cfg(test)]
use cleandisk_rules::load_builtin_packs;
use cleandisk_rules::{
    cleanup_cutoff, load_all_packs, measure_cache_subtree_in_scope, CleanupExclusions, RuleAction,
};
use cleandisk_safety::{
    detect_file_locks, find_active_required_processes, merge_required_closed_processes,
    snapshot_running_process_names, sweep_electron_apps, verify_plan, AppProtector, AsarAppReport,
    AsarHealthStatus, CleanActionItem, CleanPlan, LockingProcess, MutationLockGuard,
    ProtectionVerdict,
};
use cleandisk_vault::{
    preflight_recycle_bin, quarantine_paths_with_mode, safe_remove_tree_no_follow,
    send_to_recycle_bin_checked, RecycleOutcome, VaultMode, VaultStore,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutePlanRequest {
    pub plan: CleanPlan,
    pub approval_hash: String,
    #[serde(default)]
    pub expected_preflight: Option<String>,
    pub track_mode: VaultMode,
    /// Required when `track_mode == VaultMode::CrossVolume` (e.g. "D:\\")
    pub cross_vault_drive: Option<String>,
    /// Default 72 hours cooling lock before irreversible purge is permitted.
    pub cooling_hours: Option<i64>,
    pub dry_run: bool,
    pub run_post_health_check: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionExecutionDetail {
    pub rule_id: String,
    pub path: String,
    pub status: String, // "queued" | "dry_run" | "blocked" | "locked" | "absent" | "skipped"
    pub moved_items: usize,
    pub skipped_items: usize,
    pub bytes_processed: u64,
    pub locking_processes: Vec<LockingProcess>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanExecutionResult {
    pub session_id: String,
    pub approval_hash: String,
    #[serde(default)]
    pub preflight_token: Option<String>,
    pub track_mode: VaultMode,
    pub dry_run: bool,
    pub vault_root: Option<String>,
    pub total_moved_items: usize,
    pub total_skipped_items: usize,
    #[serde(default)]
    pub total_unverified_items: usize,
    pub total_bytes_processed: u64,
    pub free_bytes_before: u64,
    pub free_bytes_after: u64,
    #[serde(default)]
    pub volume_space: Vec<VolumeSpaceChange>,
    pub details: Vec<ActionExecutionDetail>,
    #[serde(default)]
    pub skipped_reasons: Vec<String>,
    pub health_check_ran: bool,
    pub broken_electron_apps: usize,
    pub health_reports: Vec<AsarAppReport>,
    pub rollback_recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeSpaceChange {
    pub root: String,
    pub before: Option<u64>,
    pub after: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionProgress {
    pub phase: String, // "verify" | "lock_check" | "moving" | "health_check" | "done"
    pub completed_actions: usize,
    pub total_actions: usize,
    pub moved_items: usize,
    pub bytes_processed: u64,
    pub current_path: String,
    pub dry_run: bool,
}

/// Full 6-Gate Safety Execution Pipeline:
/// Gate 1: Cryptographic SHA-256 `ApprovalHash` check over `PlanCanonical`
/// Gate 2: Cross-process Win32 Named Mutex (`Local\CleanDiskMutationLock`)
/// Gate 3: L0 + Dynamic Installed App Protection Tree + Global ReparseGraph live-data check
/// Gate 4: TOCTOU re-check + Windows Restart Manager (`RmGetList`) DLL/file-handle lock detection
/// Gate 5: Track A-1 (O(1) Same-Volume Vault + 72h cooling), Track A-2 (Cross-Volume BLAKE3 Vault), or Track B (Quota-Checked Recycle Bin)
/// Gate 6: Automatic Post-Flight Electron `app.asar.unpacked` Health Check
pub fn execute_approved_plan(
    req: ExecutePlanRequest,
    reparse_graph: &ReparseGraph,
    db_path_override: Option<&Path>,
    vault_base_override: Option<&Path>,
) -> Result<PlanExecutionResult, String> {
    execute_approved_plan_with_progress::<fn(ExecutionProgress)>(
        req,
        reparse_graph,
        db_path_override,
        vault_base_override,
        None,
    )
}

pub fn execute_approved_plan_with_progress<F>(
    req: ExecutePlanRequest,
    reparse_graph: &ReparseGraph,
    db_path_override: Option<&Path>,
    vault_base_override: Option<&Path>,
    on_progress: Option<F>,
) -> Result<PlanExecutionResult, String>
where
    F: Fn(ExecutionProgress),
{
    execute_approved_plan_internal(
        req,
        reparse_graph,
        db_path_override,
        vault_base_override,
        None,
        on_progress,
    )
}

fn execute_approved_plan_internal<F>(
    req: ExecutePlanRequest,
    reparse_graph: &ReparseGraph,
    db_path_override: Option<&Path>,
    vault_base_override: Option<&Path>,
    running_procs_override: Option<&HashSet<String>>,
    on_progress: Option<F>,
) -> Result<PlanExecutionResult, String>
where
    F: Fn(ExecutionProgress),
{
    let emit =
        |phase: &str, completed: usize, total: usize, items: usize, bytes: u64, path: &str| {
            if let Some(ref cb) = on_progress {
                cb(ExecutionProgress {
                    phase: phase.to_string(),
                    completed_actions: completed,
                    total_actions: total,
                    moved_items: items,
                    bytes_processed: bytes,
                    current_path: path.to_string(),
                    dry_run: req.dry_run,
                });
            }
        };

    emit("verify", 0, req.plan.actions_preview.len(), 0, 0, "");

    // GATE 1: Verify cryptographic approval hash & parse ONLY from PlanCanonical
    let authorized_actions =
        verify_plan(&req.plan, &req.approval_hash).map_err(|e| format!("Gate 1 rejected: {e}"))?;
    let total_actions = authorized_actions.len();

    // GATE 2: Cross-process mutation mutex (skip only if dry_run)
    let _mutex_guard = if !req.dry_run {
        Some(
            MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
                .map_err(|e| format!("Gate 2 rejected: {e}"))?,
        )
    } else {
        None
    };

    // GATE 3: Build dynamic installed app protector
    let packs = load_all_packs(Some(&cleandisk_rules::loader::user_rules_dir_path()))
        .map_err(|e| e.to_string())?;
    let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&prot_cfg, true);
    let database = db_path_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_db_path);
    let retained = crate::retained::RetainedPaths::load(&database)?;

    let primary_drive = authorized_actions
        .first()
        .and_then(|a| cleandisk_core::volume::normalize_drive_root(&a.path))
        .unwrap_or_else(|| "C:\\".to_string());
    let free_before = probe_volume_info(&primary_drive)
        .map(|v| v.free_bytes)
        .unwrap_or(0);
    let mut volume_space: BTreeMap<_, _> = authorized_actions
        .iter()
        .filter_map(|action| cleandisk_core::volume::normalize_drive_root(&action.path))
        .chain(
            req.cross_vault_drive
                .as_deref()
                .filter(|_| req.track_mode == VaultMode::CrossVolume)
                .and_then(cleandisk_core::volume::normalize_drive_root),
        )
        .map(|root| (root, None))
        .collect();
    if !req.dry_run {
        for (root, free) in &mut volume_space {
            *free = probe_volume_info(root).map(|volume| volume.free_bytes);
        }
    }

    let session_id = format!(
        "cd-{}-{}",
        Utc::now().format("%Y%m%d-%H%M%S"),
        uuid::Uuid::new_v4()
    );
    let cooling_hours = req.cooling_hours.unwrap_or(72).max(0);
    let mut cross_destination = None;

    let vault_base: PathBuf = if let Some(ov) = vault_base_override {
        ov.to_path_buf()
    } else {
        match req.track_mode {
            VaultMode::SameVolume => PathBuf::from(&primary_drive).join(".CleanDiskVault"),
            VaultMode::CrossVolume => {
                let target_drv = req
                    .cross_vault_drive
                    .as_deref()
                    .and_then(cleandisk_core::volume::normalize_drive_root)
                    .ok_or_else(|| {
                        "Cross-volume emergency vault requires a valid target drive (e.g. D:\\)"
                            .to_string()
                    })?;
                let collides_with_source = authorized_actions.iter().any(|a| {
                    cleandisk_core::volume::normalize_drive_root(&a.path)
                        .is_some_and(|d| d.eq_ignore_ascii_case(&target_drv))
                });
                if collides_with_source || target_drv.eq_ignore_ascii_case(&primary_drive) {
                    return Err(
                        "Cross-volume vault drive must differ from all source drives in the plan"
                            .into(),
                    );
                }
                let destination = probe_volume_info(&target_drv).ok_or_else(|| {
                    format!("Cross-drive vault destination {target_drv} is unavailable")
                })?;
                if destination.drive_type != "Fixed"
                    || !destination.filesystem.eq_ignore_ascii_case("NTFS")
                {
                    return Err(
                        "Choose an available fixed NTFS volume for cross-drive quarantine".into(),
                    );
                }
                let target_id = cleandisk_core::volume::volume_guid(&target_drv)
                    .ok_or("Could not verify the cross-drive vault volume")?;
                for source in volume_space.keys().filter(|source| *source != &target_drv) {
                    let source_id = cleandisk_core::volume::volume_guid(source)
                        .ok_or("Could not verify the source volume")?;
                    if source_id == target_id {
                        return Err("Cross-drive vault must reside on a different volume".into());
                    }
                }
                cross_destination = Some((target_drv.clone(), target_id));
                PathBuf::from(target_drv).join(".CleanDiskVault")
            }
            VaultMode::RecycleBin => PathBuf::from(&primary_drive).join("$Recycle.Bin"),
            VaultMode::PermanentDelete => PathBuf::new(),
        }
    };

    // GATE 4 pre-snapshot: capture all currently running process executable names once (< 2 ms)
    let owned_running_procs;
    let running_procs: &HashSet<String> = if let Some(ov) = running_procs_override {
        ov
    } else {
        owned_running_procs = snapshot_running_process_names();
        &owned_running_procs
    };

    let mut details: Vec<ActionExecutionDetail> = Vec::new();
    let mut raw_targets: Vec<(String, PathBuf, u64, usize)> = Vec::new();
    let mut total_target_bytes = 0u64;
    let mut total_target_items = 0usize;

    for (act_idx, act) in authorized_actions.iter().enumerate() {
        emit(
            "lock_check",
            act_idx,
            total_actions,
            total_target_items,
            total_target_bytes,
            &act.path,
        );
        let current_rule = packs
            .iter()
            .flat_map(|pack| &pack.rules)
            .find(|rule| rule.id.eq_ignore_ascii_case(&act.rule_id));
        if !matches!(act.action, RuleAction::Quarantine | RuleAction::RecycleBin)
            || matches!(act.tier, RiskTier::L0 | RiskTier::L1)
            || (req.track_mode == VaultMode::PermanentDelete && act.tier == RiskTier::L2)
            || current_rule.is_some_and(|rule| {
                !matches!(rule.action, RuleAction::Quarantine | RuleAction::RecycleBin)
            })
        {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "skipped".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: format!(
                    "Action {:?} requires specialized handler, skipped from file-move track",
                    act.action
                ),
            });
            continue;
        }
        if (act.need_admin || current_rule.is_some_and(|rule| rule.need_admin))
            && !cleandisk_core::is_elevated()
        {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "blocked".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: "Administrator permission is required by the cleanup rule".into(),
            });
            continue;
        }

        let p = PathBuf::from(&act.path);
        if retained.overlaps(&p) || retained.rule_disabled(&act.rule_id) {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "blocked".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: "The rule is disabled or this path overlaps an item marked Always keep"
                    .into(),
            });
            continue;
        }
        if !p.exists() {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "absent".into(),
                moved_items: 0,
                skipped_items: 0,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: "Target path no longer exists".into(),
            });
            continue;
        }

        // Gate 3a: AppProtector (L0 + dynamic installed apps + runtime regexes + credentials)
        if let ProtectionVerdict::Blocked { reason } = protector.check_path(&act.path) {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "blocked".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: format!("Gate 3 Blocked: {reason}"),
            });
            continue;
        }
        if !has_plain_cleanup_ancestry(&p)
            || std::fs::canonicalize(&p).ok().is_none_or(|canonical| {
                let path = canonical.to_string_lossy();
                matches!(
                    protector.check_path(&path),
                    ProtectionVerdict::Blocked { .. }
                ) || reparse_graph.is_live_referenced(&path)
            })
        {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "blocked".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: "Target or a parent resolves through a link, protected location or unreadable path".into(),
            });
            continue;
        }

        // Gate 3b: ReparseGraph live-data protection (no deleting targets of active Junctions)
        if reparse_graph.is_live_referenced(&act.path) {
            let refs = reparse_graph.find_live_references(&act.path);
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "blocked".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: format!(
                    "Gate 3 Blocked: live Junction target referenced by {:?}",
                    refs
                ),
            });
            continue;
        }

        // Gate 4a: Running host-process guard (`required_closed_processes` + inferred path host procs).
        // If ANY required host app is currently running, atomically skip the ENTIRE CleanActionItem.
        let mut effective = act.clone();
        if let Some(rule) = current_rule {
            effective
                .required_closed_processes
                .extend(rule.required_closed_processes.iter().cloned());
            effective
                .exclude_patterns
                .extend(rule.exclude_patterns.iter().cloned());
            effective.min_age_minutes = effective.min_age_minutes.max(rule.min_age_minutes);
            effective.min_age_days = effective.min_age_days.max(rule.min_age_days);
        }
        let effective_procs =
            merge_required_closed_processes(&effective.required_closed_processes, &act.path);
        let active_procs = find_active_required_processes(&effective_procs, running_procs);
        if !active_procs.is_empty() {
            let lock_infos = active_procs
                .iter()
                .map(|name| LockingProcess {
                    pid: 0,
                    app_name: name.clone(),
                    service_short_name: String::new(),
                })
                .collect();
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "locked".into(),
                moved_items: 0,
                skipped_items: 1,
                bytes_processed: 0,
                locking_processes: lock_infos,
                detail: format!("需先关闭运行中的应用: {}", active_procs.join(", ")),
            });
            continue;
        }

        // Expand eligible leaf targets (age-filtered files if min_age is set, or safe direct children of dir)
        let (expanded, has_internal_junction) =
            collect_eligible_targets_with_meta(&effective, &protector, reparse_graph);
        if expanded.is_empty() {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "skipped".into(),
                moved_items: 0,
                skipped_items: 0,
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: "No items matched age/safety constraints at execution time".into(),
            });
            continue;
        }
        if has_internal_junction && req.track_mode == VaultMode::CrossVolume {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "skipped".into(),
                moved_items: 0,
                skipped_items: expanded.len(),
                bytes_processed: 0,
                locking_processes: Vec::new(),
                detail: "包含内部目录联接（如 Bun 缓存），跨盘隔离暂不支持；请改用「系统回收站」或「同盘隔离区」安全清理"
                    .into(),
            });
            continue;
        }

        // GATE 4b: Restart Manager (`RmGetList`) lock detection on sampled target files.
        // For un-aged cache directories, skip the whole action if a sampled file is in use.
        let is_unaged_dir =
            p.is_dir() && effective.min_age_minutes.is_none() && effective.min_age_days.is_none();
        let sample_limit = if is_unaged_dir { 256 } else { 64 };
        let sample_files = sample_files_for_lock_check(&expanded, sample_limit);
        let locks = detect_file_locks_batched(&sample_files);

        if is_unaged_dir && !locks.is_empty() {
            let names: Vec<String> = locks
                .iter()
                .map(|l| format!("{} (PID {})", l.app_name, l.pid))
                .collect();
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "locked".into(),
                moved_items: 0,
                skipped_items: expanded.len(),
                bytes_processed: 0,
                locking_processes: locks,
                detail: format!(
                    "Gate 4 原子跳过（目录内存在占用文件，禁止半删破坏索引）: {}",
                    names.join(", ")
                ),
            });
            continue;
        }

        let mut unlocked_items = Vec::new();
        let mut locked_count = 0usize;
        let mut bytes_sum = 0u64;

        if locks.is_empty() {
            for (item_path, item_bytes) in expanded {
                bytes_sum += item_bytes;
                unlocked_items.push((item_path, item_bytes));
            }
        } else {
            // Fast-probe every item first; batch AccessDenied files in 64-file Restart Manager chunks
            // instead of opening 1 Restart Manager session per AccessDenied file.
            let mut denied_batch: Vec<(PathBuf, u64)> = Vec::new();
            for (item_path, item_bytes) in expanded {
                if !item_path.is_file() {
                    locked_count += 1;
                    continue;
                }
                #[cfg(windows)]
                match probe_file_lock_fast(&item_path) {
                    FastLockProbe::Unlocked => {
                        bytes_sum += item_bytes;
                        unlocked_items.push((item_path, item_bytes));
                    }
                    FastLockProbe::SharingViolation => {
                        locked_count += 1;
                    }
                    FastLockProbe::AccessDenied => {
                        denied_batch.push((item_path, item_bytes));
                    }
                }
                #[cfg(not(windows))]
                {
                    if is_file_locked_fast(&item_path) {
                        locked_count += 1;
                    } else {
                        bytes_sum += item_bytes;
                        unlocked_items.push((item_path, item_bytes));
                    }
                }
            }
            for chunk in denied_batch.chunks(64) {
                let paths: Vec<&Path> = chunk.iter().map(|(p, _)| p.as_path()).collect();
                if detect_file_locks(&paths).is_empty() {
                    for (item_path, item_bytes) in chunk {
                        bytes_sum += *item_bytes;
                        unlocked_items.push((item_path.clone(), *item_bytes));
                    }
                } else {
                    for (item_path, item_bytes) in chunk {
                        if detect_file_locks(&[item_path.as_path()]).is_empty() {
                            bytes_sum += *item_bytes;
                            unlocked_items.push((item_path.clone(), *item_bytes));
                        } else {
                            locked_count += 1;
                        }
                    }
                }
            }
        }

        if unlocked_items.is_empty() {
            let names: Vec<String> = locks
                .iter()
                .map(|l| format!("{} (PID {})", l.app_name, l.pid))
                .collect();
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "locked".into(),
                moved_items: 0,
                skipped_items: locked_count,
                bytes_processed: 0,
                locking_processes: locks,
                detail: format!(
                    "Gate 4 Skipped (in use, never force-killed): {}",
                    names.join(", ")
                ),
            });
            continue;
        }

        if req.dry_run {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "dry_run".into(),
                moved_items: unlocked_items.len(),
                skipped_items: locked_count,
                bytes_processed: bytes_sum,
                locking_processes: locks,
                detail: format!(
                    "Dry-run OK: {} items ({} bytes) would move via {:?}",
                    unlocked_items.len(),
                    bytes_sum,
                    req.track_mode
                ),
            });
        } else {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "queued".into(),
                moved_items: unlocked_items.len(),
                skipped_items: locked_count,
                bytes_processed: bytes_sum,
                locking_processes: locks,
                detail: format!(
                    "Queued {} items via {:?}",
                    unlocked_items.len(),
                    req.track_mode
                ),
            });
        }
        let detail_idx = details.len() - 1;
        raw_targets.extend(
            unlocked_items
                .into_iter()
                .map(|(path, bytes)| (act.rule_id.clone(), path, bytes, detail_idx)),
        );
        total_target_bytes = total_target_bytes.saturating_add(bytes_sum);
        total_target_items += details[detail_idx].moved_items;
    }

    // Deduplicate overlapping targets across selected rules (exact duplicates and
    // descendants already covered by an approved ancestor folder) instead of aborting
    // the entire cleanup plan.
    let mut unique_targets: Vec<(String, PathBuf, u64, usize, String)> =
        Vec::with_capacity(raw_targets.len());
    let mut target_keys = HashSet::with_capacity(raw_targets.len());
    let mut dropped_per_detail: BTreeMap<usize, (usize, u64)> = BTreeMap::new();
    for (rule_id, path, bytes, detail_idx) in raw_targets {
        let key = crate::retained::path_key(&path.to_string_lossy());
        if target_keys.insert(key.clone()) {
            unique_targets.push((rule_id, path, bytes, detail_idx, key));
        } else {
            let entry = dropped_per_detail.entry(detail_idx).or_default();
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(bytes);
        }
    }

    let mut targets_to_move: Vec<(String, PathBuf, u64)> = Vec::with_capacity(unique_targets.len());
    let mut target_details: Vec<usize> = Vec::with_capacity(unique_targets.len());
    let mut recycle_batches: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (rule_id, path, bytes, detail_idx, key) in unique_targets {
        let mut covered_by_ancestor = false;
        let mut parent = key.as_str();
        while let Some((ancestor, _)) = parent.rsplit_once('\\') {
            if target_keys.contains(ancestor) {
                covered_by_ancestor = true;
                break;
            }
            parent = ancestor;
        }
        if covered_by_ancestor {
            let entry = dropped_per_detail.entry(detail_idx).or_default();
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(bytes);
            continue;
        }
        if req.track_mode == VaultMode::RecycleBin {
            let drive = cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy())
                .ok_or_else(|| {
                    format!("Recycle Bin source volume is unknown: {}", path.display())
                })?;
            recycle_batches
                .entry(drive)
                .or_default()
                .push(targets_to_move.len());
        }
        targets_to_move.push((rule_id, path, bytes));
        if !req.dry_run {
            target_details.push(detail_idx);
        }
    }

    for (detail_idx, (dropped_items, dropped_bytes)) in dropped_per_detail {
        let detail = &mut details[detail_idx];
        detail.moved_items = detail.moved_items.saturating_sub(dropped_items);
        detail.bytes_processed = detail.bytes_processed.saturating_sub(dropped_bytes);
        if detail.moved_items == 0 {
            detail.status = "skipped".into();
            detail.detail = "Covered by another selected rule".into();
        } else if req.dry_run {
            detail.detail = format!(
                "Dry-run OK: {} items ({} bytes) would move via {:?}",
                detail.moved_items, detail.bytes_processed, req.track_mode
            );
        } else {
            detail.detail = format!(
                "Queued {} items via {:?}",
                detail.moved_items, req.track_mode
            );
        }
    }
    total_target_bytes = targets_to_move
        .iter()
        .map(|(_, _, bytes)| *bytes)
        .fold(0u64, u64::saturating_add);

    // Check all source volumes before allowing the first Recycle Bin operation.
    for (drive, indices) in &recycle_batches {
        let bytes = indices.iter().map(|&index| targets_to_move[index].2).sum();
        preflight_recycle_bin(drive, bytes)?;
    }
    if let Some((root, id)) = &cross_destination {
        let current =
            probe_volume_info(root).ok_or("Cross-drive vault destination was disconnected")?;
        if cleandisk_core::volume::volume_guid(root).as_ref() != Some(id) {
            return Err(
                "Cross-drive vault destination identity changed. Check the plan again.".into(),
            );
        }
        let required =
            total_target_bytes.saturating_add((total_target_bytes / 20).max(64 * 1024 * 1024));
        if total_target_bytes > 0 && current.free_bytes < required {
            return Err(format!(
                "Insufficient space for quarantine on {root}: {required} bytes required"
            ));
        }
    }
    let preflight_token = if req.dry_run || req.expected_preflight.is_some() {
        // A dry run enumerates the same expanded targets as real execution.
        let now = Utc::now().timestamp();
        let timestamp = if let Some(expected) = &req.expected_preflight {
            let time = expected
                .split_once('.')
                .and_then(|(raw, _)| raw.parse::<i64>().ok())
                .filter(|time| (now.saturating_sub(600)..=now).contains(time))
                .ok_or("The preflight check expired. Check the plan again.")?;
            time
        } else {
            now
        };
        let token = fingerprint_preflight(
            &req,
            cross_destination.as_ref(),
            &targets_to_move,
            timestamp,
        )?;
        if let Some(expected) = &req.expected_preflight {
            if &token != expected {
                return Err("Cleanup inputs changed after the preflight check. Check again before proceeding.".into());
            }
        }
        Some(token)
    } else {
        None
    };

    // GATE 5: Execute movement
    let mut total_moved = 0usize;
    let mut total_unverified = 0usize;
    let mut total_skipped = details
        .iter()
        .map(|detail| detail.skipped_items)
        .sum::<usize>();
    let mut total_bytes = 0u64;
    let mut vault_root_out = None;
    let mut skipped_reasons = Vec::new();

    if !req.dry_run && !targets_to_move.is_empty() {
        emit(
            "moving",
            total_actions,
            total_actions,
            targets_to_move.len(),
            total_target_bytes,
            targets_to_move
                .first()
                .map(|(_, p, _)| p.to_string_lossy().into_owned())
                .unwrap_or_default()
                .as_str(),
        );
        match req.track_mode {
            VaultMode::SameVolume | VaultMode::CrossVolume => {
                let store = VaultStore::open(&database).map_err(|e| e.to_string())?;
                let qrep = quarantine_paths_with_mode(
                    &store,
                    &session_id,
                    &req.approval_hash,
                    req.track_mode,
                    &vault_base,
                    cooling_hours,
                    &targets_to_move,
                )
                .map_err(|e| e.to_string())?;
                total_moved = qrep.moved_items;
                total_skipped += qrep.skipped_items;
                total_bytes = qrep.moved_bytes;
                skipped_reasons = qrep.skipped_reasons;
                vault_root_out = Some(qrep.vault_root);
                match store.get_items(&session_id) {
                    Ok(items) => {
                        let moved: BTreeMap<_, _> = items
                            .into_iter()
                            .filter(|item| item.item_status == "quarantined")
                            .map(|item| {
                                (crate::retained::path_key(&item.orig_path), item.size_bytes)
                            })
                            .collect();
                        for detail in details.iter_mut().filter(|item| item.status == "queued") {
                            detail.moved_items = 0;
                            detail.bytes_processed = 0;
                            detail.status = "skipped".into();
                            detail.detail = "No verified isolation receipt".into();
                        }
                        for ((_, path, _), detail_index) in
                            targets_to_move.iter().zip(&target_details)
                        {
                            let key = crate::retained::path_key(&path.to_string_lossy());
                            let detail = &mut details[*detail_index];
                            if let Some(bytes) = moved.get(&key) {
                                detail.moved_items += 1;
                                detail.bytes_processed += bytes;
                                detail.status = "quarantined".into();
                                detail.detail = "Verified quarantine receipt".into();
                            } else {
                                detail.skipped_items += 1;
                            }
                        }
                    }
                    Err(err) => {
                        skipped_reasons.push(format!("Could not load item receipts: {err}"))
                    }
                }
            }
            VaultMode::RecycleBin => {
                for detail in details
                    .iter_mut()
                    .filter(|detail| detail.status == "queued")
                {
                    detail.moved_items = 0;
                    detail.bytes_processed = 0;
                    detail.status = "skipped".into();
                    detail.detail = "No verified Recycle Bin receipt".into();
                }
                let mut stop = false;
                for (drive, indices) in recycle_batches {
                    let paths: Vec<_> = indices
                        .iter()
                        .map(|&i| targets_to_move[i].1.clone())
                        .collect();
                    let bytes = indices.iter().map(|&i| targets_to_move[i].2).sum();
                    let outcomes = if stop {
                        vec![RecycleOutcome::Skipped; paths.len()]
                    } else {
                        send_to_recycle_bin_checked(&drive, &paths, bytes).unwrap_or_else(|err| {
                            skipped_reasons.push(err);
                            stop = true;
                            vec![RecycleOutcome::Skipped; paths.len()]
                        })
                    };
                    for (index, outcome) in indices.into_iter().zip(outcomes) {
                        let (_, path, size) = &targets_to_move[index];
                        let detail = &mut details[target_details[index]];
                        match outcome {
                            RecycleOutcome::Recycled => {
                                total_moved += 1;
                                total_bytes += size;
                                detail.moved_items += 1;
                                detail.bytes_processed += size;
                                if detail.status != "unverified" {
                                    detail.status = "recycled".into();
                                    detail.detail = "Verified Recycle Bin receipt".into();
                                }
                            }
                            RecycleOutcome::Skipped => {
                                total_skipped += 1;
                                detail.skipped_items += 1;
                            }
                            RecycleOutcome::Unverified => {
                                total_unverified += 1;
                                stop = true;
                                detail.status = "unverified".into();
                                detail.detail = "Some Recycle Bin results need verification".into();
                                skipped_reasons.push(format!(
                                    "No verified Recycle Bin receipt: {}",
                                    path.display()
                                ));
                            }
                        }
                    }
                }
            }
            VaultMode::PermanentDelete => {
                for detail in details
                    .iter_mut()
                    .filter(|detail| detail.status == "queued")
                {
                    detail.moved_items = 0;
                    detail.bytes_processed = 0;
                    detail.status = "skipped".into();
                    detail.detail = "No verified deletion receipt".into();
                }
                for ((_, path, size), &detail_index) in targets_to_move.iter().zip(&target_details)
                {
                    let detail = &mut details[detail_index];
                    let Ok(meta) = std::fs::symlink_metadata(path) else {
                        total_skipped += 1;
                        detail.skipped_items += 1;
                        skipped_reasons.push(format!("Absent: {}", path.display()));
                        continue;
                    };
                    if is_cleanup_reparse(&meta) || !has_plain_cleanup_ancestry(path) {
                        total_skipped += 1;
                        detail.skipped_items += 1;
                        skipped_reasons
                            .push(format!("Skipped ReparsePoint/Symlink: {}", path.display()));
                        continue;
                    }
                    match safe_remove_tree_no_follow(path) {
                        Ok(()) => {
                            let gone = matches!(
                                std::fs::symlink_metadata(path),
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound
                            );
                            if gone {
                                total_moved += 1;
                                total_bytes = total_bytes.saturating_add(*size);
                                detail.moved_items += 1;
                                detail.bytes_processed =
                                    detail.bytes_processed.saturating_add(*size);
                                detail.status = "deleted".into();
                                detail.detail = "Permanently deleted".into();
                            } else {
                                total_skipped += 1;
                                detail.skipped_items += 1;
                                skipped_reasons.push(format!(
                                    "Deletion could not be verified: {}",
                                    path.display()
                                ));
                            }
                        }
                        Err(err) => {
                            total_skipped += 1;
                            detail.skipped_items += 1;
                            skipped_reasons.push(format!(
                                "Failed to permanently delete {}: {err}",
                                path.display()
                            ));
                        }
                    }
                }
            }
        }
    } else if req.dry_run {
        total_moved = details.iter().map(|d| d.moved_items).sum();
        total_bytes = details.iter().map(|d| d.bytes_processed).sum();
    }

    // GATE 6: Automatic Post-Flight Electron app.asar.unpacked Health Check
    let (health_ran, health_reports, broken_count) = if req.run_post_health_check && !req.dry_run {
        emit(
            "health_check",
            total_actions,
            total_actions,
            total_moved,
            total_bytes,
            "",
        );
        let reps = sweep_electron_apps(&[]);
        let broken = reps
            .iter()
            .filter(|r| r.status == AsarHealthStatus::Broken)
            .count();
        (true, reps, broken)
    } else {
        (false, Vec::new(), 0)
    };

    emit(
        "done",
        total_actions,
        total_actions,
        total_moved,
        total_bytes,
        "",
    );

    let free_after = probe_volume_info(&primary_drive)
        .map(|v| v.free_bytes)
        .unwrap_or(free_before);
    let volume_space = volume_space
        .into_iter()
        .filter(|_| !req.dry_run)
        .map(|(root, before)| {
            let after = probe_volume_info(&root).map(|volume| volume.free_bytes);
            VolumeSpaceChange {
                root,
                before,
                after,
            }
        })
        .collect();

    Ok(PlanExecutionResult {
        session_id,
        approval_hash: req.approval_hash,
        preflight_token,
        track_mode: req.track_mode,
        dry_run: req.dry_run,
        vault_root: vault_root_out,
        total_moved_items: total_moved,
        total_skipped_items: total_skipped,
        total_unverified_items: total_unverified,
        total_bytes_processed: total_bytes,
        free_bytes_before: free_before,
        free_bytes_after: free_after,
        volume_space,
        details,
        skipped_reasons,
        health_check_ran: health_ran,
        broken_electron_apps: broken_count,
        health_reports,
        rollback_recommended: broken_count > 0,
    })
}

fn hash_system_time(h: &mut blake3::Hasher, ts: Option<SystemTime>) {
    match ts.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()) {
        Some(d) => {
            h.update(&[1]);
            h.update(&d.as_secs().to_le_bytes());
            h.update(&d.subsec_nanos().to_le_bytes());
        }
        None => {
            h.update(&[0]);
        }
    }
}

fn hash_preflight_entry(h: &mut blake3::Hasher, path: &Path, meta: &std::fs::Metadata) -> bool {
    let is_link = is_cleanup_reparse(meta);
    let path_str = path.to_string_lossy();
    h.update(&(path_str.len() as u64).to_le_bytes());
    h.update(path_str.as_bytes());
    h.update(&[u8::from(meta.is_dir()), u8::from(is_link)]);
    h.update(&meta.len().to_le_bytes());
    hash_system_time(h, meta.modified().ok());
    hash_system_time(h, meta.created().ok());
    is_link
}

fn hash_preflight_root(rule: &str, root: &Path, bytes: u64) -> Result<[u8; 32], String> {
    let mut h = blake3::Hasher::new();
    h.update(&(rule.len() as u64).to_le_bytes());
    h.update(rule.as_bytes());
    h.update(&bytes.to_le_bytes());

    let root_meta = std::fs::symlink_metadata(root)
        .map_err(|err| format!("Path changed during preflight: {}: {err}", root.display()))?;
    let root_link = hash_preflight_entry(&mut h, root, &root_meta);
    if root_meta.is_dir() && !root_link {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let mut entries = std::fs::read_dir(&dir)
                .map_err(|err| format!("Could not check directory {}: {err}", dir.display()))?
                .map(|item| {
                    let entry = item.map_err(|err| {
                        format!("Could not check directory {}: {err}", dir.display())
                    })?;
                    let path = entry.path();
                    #[cfg(windows)]
                    let meta = entry.metadata();
                    #[cfg(not(windows))]
                    let meta = std::fs::symlink_metadata(&path);
                    let meta = meta.map_err(|err| {
                        format!("Path changed during preflight: {}: {err}", path.display())
                    })?;
                    Ok((path, meta))
                })
                .collect::<Result<Vec<_>, String>>()?;
            entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            for (path, meta) in entries.into_iter().rev() {
                let is_link = hash_preflight_entry(&mut h, &path, &meta);
                if meta.is_dir() && !is_link {
                    stack.push(path);
                }
            }
        }
    }
    Ok(*h.finalize().as_bytes())
}

fn fingerprint_preflight(
    request: &ExecutePlanRequest,
    cross_destination: Option<&(String, String)>,
    targets: &[(String, PathBuf, u64)],
    timestamp: i64,
) -> Result<String, String> {
    let mut digest = blake3::Hasher::new();
    let options = serde_json::to_vec(&(
        "cleandisk-preflight-2",
        &request.approval_hash,
        request.track_mode,
        request.cooling_hours,
        cross_destination,
        timestamp,
    ))
    .map_err(|err| err.to_string())?;
    digest.update(&options);
    let mut ordered: Vec<_> = targets.iter().collect();
    ordered.sort_unstable();
    let mut volume_ids = BTreeMap::new();
    for (_, root, _) in &ordered {
        if let Some(volume) = cleandisk_core::volume::normalize_drive_root(&root.to_string_lossy())
        {
            volume_ids
                .entry(volume.clone())
                .or_insert_with(|| cleandisk_core::volume::volume_guid(&volume));
        }
    }
    let root_hashes: Vec<[u8; 32]> = ordered
        .par_iter()
        .map(|(rule, root, bytes)| hash_preflight_root(rule, root, *bytes))
        .collect::<Result<Vec<_>, _>>()?;
    for root_hash in root_hashes {
        digest.update(&root_hash);
    }
    digest.update(&serde_json::to_vec(&volume_ids).map_err(|err| err.to_string())?);
    Ok(format!("{timestamp}.{}", digest.finalize().to_hex()))
}

#[cfg(test)]
fn collect_eligible_targets(
    act: &CleanActionItem,
    protector: &AppProtector,
    reparse_graph: &ReparseGraph,
) -> Vec<(PathBuf, u64)> {
    collect_eligible_targets_with_meta(act, protector, reparse_graph).0
}

fn collect_eligible_targets_with_meta(
    act: &CleanActionItem,
    protector: &AppProtector,
    reparse_graph: &ReparseGraph,
) -> (Vec<(PathBuf, u64)>, bool) {
    let root = PathBuf::from(&act.path);
    let Ok(meta) = std::fs::symlink_metadata(&root) else {
        return (Vec::new(), false);
    };
    let Some(excludes) = CleanupExclusions::new(&act.exclude_patterns) else {
        return (Vec::new(), false);
    };
    if !has_plain_cleanup_ancestry(&root) || excludes.matches(&root) {
        return (Vec::new(), false);
    }

    let Some(cutoff) = cleanup_cutoff(act.min_age_minutes, act.min_age_days) else {
        return (Vec::new(), false);
    };

    if meta.is_file() {
        if let Some(cut) = cutoff {
            if effective_item_timestamp(&meta, None)
                .map(|ts| ts >= cut)
                .unwrap_or(true)
            {
                return (Vec::new(), false);
            }
        }
        return (vec![(root, meta.len())], false);
    }

    // If age filter is set (e.g. %TEMP% > 7d or DiagOutputDir > 30min), NEVER move the root folder itself;
    // collect individual aged files inside it using parallel top-level branches!
    if let Some(cut) = cutoff {
        let Ok(root_rd) = std::fs::read_dir(&root) else {
            return (Vec::new(), false);
        };
        let mut direct_files: Vec<(PathBuf, u64)> = Vec::new();
        let mut top_subdirs: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
        for e in root_rd.flatten() {
            let p = e.path();
            let p_str = p.to_string_lossy();
            if excludes.matches(&p)
                || matches!(
                    protector.check_path(&p_str),
                    ProtectionVerdict::Blocked { .. }
                )
                || reparse_graph.is_live_referenced_outside(&p_str, &act.path)
            {
                continue;
            }
            let Ok(md) = e.metadata() else {
                continue;
            };
            if is_cleanup_reparse(&md) {
                continue;
            }
            if md.is_dir() {
                top_subdirs.push((p, md.created().ok()));
            } else if md.is_file()
                && effective_item_timestamp(&md, None)
                    .map(|ts| ts < cut)
                    .unwrap_or(false)
            {
                direct_files.push((p, md.len()));
            }
        }

        let walk_aged_branch = |start: (PathBuf, Option<SystemTime>)| -> Vec<(PathBuf, u64)> {
            let mut branch_out = Vec::new();
            let mut stack: Vec<(PathBuf, u32, Option<SystemTime>)> = vec![(start.0, 1u32, start.1)];
            while let Some((dir, depth, parent_created)) = stack.pop() {
                if depth > 12 {
                    continue;
                }
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    let p = e.path();
                    let p_str = p.to_string_lossy();
                    if excludes.matches(&p)
                        || matches!(
                            protector.check_path(&p_str),
                            ProtectionVerdict::Blocked { .. }
                        )
                        || reparse_graph.is_live_referenced_outside(&p_str, &act.path)
                    {
                        continue;
                    }
                    let Ok(md) = e.metadata() else {
                        continue;
                    };
                    if is_cleanup_reparse(&md) {
                        continue;
                    }
                    if md.is_dir() {
                        let next_parent_created = [parent_created, md.created().ok()]
                            .into_iter()
                            .flatten()
                            .max();
                        stack.push((p, depth + 1, next_parent_created));
                    } else if md.is_file()
                        && effective_item_timestamp(&md, parent_created)
                            .map(|ts| ts < cut)
                            .unwrap_or(false)
                    {
                        branch_out.push((p, md.len()));
                    }
                }
            }
            branch_out
        };

        if top_subdirs.len() > 1 {
            let branch_results: Vec<Vec<(PathBuf, u64)>> =
                top_subdirs.into_par_iter().map(walk_aged_branch).collect();
            for list in branch_results {
                direct_files.extend(list);
            }
        } else {
            for sub in top_subdirs {
                direct_files.extend(walk_aged_branch(sub));
            }
        }
        return (direct_files, false);
    }

    // No age filter: collect direct children in parallel so the parent cache root directory stays intact!
    let Ok(rd) = std::fs::read_dir(&root) else {
        return (Vec::new(), false);
    };
    let entries: Vec<std::fs::DirEntry> = rd.flatten().collect();
    let measure_child = |e: std::fs::DirEntry| -> Option<((PathBuf, u64), bool)> {
        let p = e.path();
        let p_str = p.to_string_lossy();
        if excludes.matches(&p)
            || matches!(
                protector.check_path(&p_str),
                ProtectionVerdict::Blocked { .. }
            )
            || reparse_graph.is_live_referenced_outside(&p_str, &act.path)
        {
            return None;
        }
        let md = e.metadata().ok()?;
        if is_cleanup_reparse(&md) {
            return None;
        }
        if md.is_file() {
            return Some(((p, md.len()), false));
        }
        if md.is_dir() {
            let allowed = measure_cache_subtree_in_scope(
                &p,
                Some(&root),
                &|path| {
                    let text = path.to_string_lossy();
                    excludes.matches(path)
                        || matches!(
                            protector.check_path(&text),
                            ProtectionVerdict::Blocked { .. }
                        )
                        || reparse_graph.is_live_referenced_outside(&text, &act.path)
                },
                &AtomicBool::new(false),
            );
            if let Some((bytes, _, has_ij)) = allowed {
                return Some(((p, bytes), has_ij));
            }
        }
        None
    };

    let measured: Vec<((PathBuf, u64), bool)> = if entries.len() > 2 {
        entries.into_par_iter().filter_map(measure_child).collect()
    } else {
        entries.into_iter().filter_map(measure_child).collect()
    };
    let mut out = Vec::with_capacity(measured.len());
    let mut any_internal_junction = false;
    for (item, has_ij) in measured {
        if has_ij {
            any_internal_junction = true;
        }
        out.push(item);
    }
    (out, any_internal_junction)
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FastLockProbe {
    Unlocked,
    SharingViolation,
    AccessDenied,
}

/// Instant (~0.01ms) per-file lock probe using Win32 exclusive `CreateFileW`,
/// avoiding expensive Restart Manager sessions (~100ms+ each) for unlocked files.
#[cfg(windows)]
fn probe_file_lock_fast(path: &Path) -> FastLockProbe {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION,
        ERROR_SHARING_VIOLATION, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_NONE,
        OPEN_EXISTING,
    };

    const DELETE_AND_READ_ATTR: u32 = 0x0001_0080; // DELETE | FILE_READ_ATTRIBUTES
    let raw = path.to_string_lossy();
    let extended = if raw.starts_with(r"\\?\") || raw.starts_with(r"\\") {
        raw.into_owned()
    } else {
        format!(r"\\?\{raw}")
    };
    let wide: Vec<u16> = std::ffi::OsStr::new(&extended)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            DELETE_AND_READ_ATTR,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OPEN_REPARSE_POINT.0),
            None,
        )
    };
    match handle {
        Ok(h) if h != INVALID_HANDLE_VALUE => {
            unsafe {
                let _ = CloseHandle(h);
            }
            FastLockProbe::Unlocked
        }
        _ => {
            let err = unsafe { GetLastError() };
            if err == ERROR_SHARING_VIOLATION || err == ERROR_LOCK_VIOLATION {
                FastLockProbe::SharingViolation
            } else if err == ERROR_ACCESS_DENIED {
                FastLockProbe::AccessDenied
            } else {
                FastLockProbe::Unlocked
            }
        }
    }
}

#[cfg(windows)]
fn detect_file_locks_batched(files: &[PathBuf]) -> Vec<LockingProcess> {
    let mut suspects: Vec<&Path> = Vec::new();
    let mut saw_sharing_violation = false;
    for pb in files {
        match probe_file_lock_fast(pb) {
            FastLockProbe::Unlocked => {}
            FastLockProbe::SharingViolation => {
                saw_sharing_violation = true;
                suspects.push(pb.as_path());
            }
            FastLockProbe::AccessDenied => {
                suspects.push(pb.as_path());
            }
        }
    }
    if suspects.is_empty() {
        return Vec::new();
    }
    let mut all = Vec::new();
    let mut seen_pids = HashSet::new();
    for chunk in suspects.chunks(64) {
        for lock in detect_file_locks(chunk) {
            if seen_pids.insert((lock.pid, lock.app_name.clone())) {
                all.push(lock);
            }
        }
        if !all.is_empty() {
            break;
        }
    }
    if all.is_empty() && saw_sharing_violation {
        all.push(LockingProcess {
            pid: 0,
            app_name: "In-use file handle".into(),
            service_short_name: String::new(),
        });
    }
    all
}

#[cfg(not(windows))]
fn detect_file_locks_batched(files: &[PathBuf]) -> Vec<LockingProcess> {
    let mut all = Vec::new();
    let mut seen_pids = HashSet::new();
    for chunk in files.chunks(64) {
        let refs: Vec<&Path> = chunk.iter().map(|pb| pb.as_path()).collect();
        for lock in detect_file_locks(&refs) {
            if seen_pids.insert((lock.pid, lock.app_name.clone())) {
                all.push(lock);
            }
        }
        if !all.is_empty() {
            break;
        }
    }
    all
}

fn is_priority_lock_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "lock" | "index" | "current" | "data_0" | "data_1" | "data_2" | "data_3" | "singletonlock"
    ) || lower.starts_with("manifest-")
        || lower.ends_with(".log")
        || lower.ends_with(".lock")
        || lower.ends_with(".ldb")
}

fn sample_files_for_lock_check(items: &[(PathBuf, u64)], limit: usize) -> Vec<PathBuf> {
    let mut priority = Vec::new();
    let mut regular = Vec::new();
    let mut stack: Vec<(PathBuf, u32)> = Vec::new();

    for (p, _) in items {
        if priority.len() + regular.len() >= limit * 2 {
            break;
        }
        if p.is_file() {
            if is_priority_lock_file(p) {
                priority.push(p.clone());
            } else if regular.len() < limit {
                regular.push(p.clone());
            }
        } else if p.is_dir() {
            stack.push((p.clone(), 0));
        }
    }

    while let Some((dir, depth)) = stack.pop() {
        if priority.len() >= limit || depth > 4 {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let ep = e.path();
            let Ok(md) = std::fs::symlink_metadata(&ep) else {
                continue;
            };
            if is_cleanup_reparse(&md) {
                continue;
            }
            if md.is_file() {
                if is_priority_lock_file(&ep) {
                    priority.push(ep);
                    if priority.len() >= limit {
                        break;
                    }
                } else if regular.len() < limit {
                    regular.push(ep);
                }
            } else if md.is_dir() && depth < 4 && stack.len() < 128 {
                stack.push((ep, depth + 1));
            }
        }
    }

    priority.truncate(limit);
    let remaining = limit.saturating_sub(priority.len());
    priority.extend(regular.into_iter().take(remaining));
    priority
}

#[cfg(test)]
mod tests {
    use super::*;
    use cleandisk_core::RiskTier;

    #[test]
    fn blocks_replaying_a_plan_after_a_rule_becomes_guide_only() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-stale-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("backup.wps");
        std::fs::write(&path, b"recovery copy").unwrap();
        let act = CleanActionItem {
            rule_id: "wps-auto-backup-old".into(),
            path: path.display().to_string(),
            tier: RiskTier::L3,
            action: RuleAction::Quarantine,
            estimated_bytes: 13,
            estimated_files: 1,
            need_admin: false,
            min_age_minutes: None,
            min_age_days: None,
            exclude_patterns: Vec::new(),
            required_closed_processes: Vec::new(),
        };
        let plan = CleanPlan::build("test-stale-rule".into(), vec![act]);
        let result = execute_approved_plan(
            ExecutePlanRequest {
                approval_hash: plan.approval_hash.clone(),
                expected_preflight: None,
                plan,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: None,
                dry_run: true,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&base.join("state.db")),
            Some(&base.join("vault")),
        )
        .unwrap();
        assert_eq!(result.total_moved_items, 0);
        assert_eq!(result.details[0].status, "skipped");
        assert_eq!(std::fs::read(path).unwrap(), b"recovery copy");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn recursive_quarantine_skips_children_with_protected_or_excluded_files() {
        let root =
            std::env::temp_dir().join(format!("cleandisk-exclusions-{}", uuid::Uuid::new_v4()));
        for (dir, file) in [
            ("protected", "auth.json"),
            ("excluded", "keep.txt"),
            ("cache", "old.bin"),
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(file), b"data").unwrap();
        }
        let config =
            cleandisk_rules::loader::collect_protection_config(&load_builtin_packs().unwrap());
        let protector = AppProtector::build(&config, false);
        let action = CleanActionItem {
            rule_id: "test.cache".into(),
            path: root.to_string_lossy().into_owned(),
            tier: RiskTier::L4,
            action: cleandisk_rules::RuleAction::Quarantine,
            estimated_bytes: 0,
            estimated_files: 0,
            need_admin: false,
            min_age_minutes: None,
            min_age_days: None,
            exclude_patterns: vec!["*keep.txt".into()],
            required_closed_processes: Vec::new(),
        };
        let targets = collect_eligible_targets(&action, &protector, &ReparseGraph::default());
        assert_eq!(targets, vec![(root.join("cache"), 4)]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn full_6_gate_pipeline_executes_quarantines_and_rolls_back() {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-exec-e2e-{}", uuid::Uuid::new_v4()));
        let cache_dir = base.join("fake_cache");
        let vault_dir = base.join(".Vault");
        let db_path = base.join("state.db");

        std::fs::create_dir_all(&cache_dir).unwrap();
        let f1 = cache_dir.join("old.tmp");
        std::fs::write(&f1, b"temporary-cache-data").unwrap();

        let plan = CleanPlan::build(
            "TEST-E2E".into(),
            vec![CleanActionItem {
                rule_id: "test-cache".into(),
                path: cache_dir.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 20,
                estimated_files: 1,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            }],
        );
        let hash = plan.approval_hash.clone();

        // Dry run must NOT touch files
        let dry = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan: plan.clone(),
                approval_hash: hash.clone(),
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: true,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(dry.total_moved_items, 1);
        assert!(f1.exists());

        std::fs::write(&f1, b"changed-after-preflight").unwrap();
        let stale = execute_approved_plan(
            ExecutePlanRequest {
                plan: plan.clone(),
                approval_hash: hash.clone(),
                expected_preflight: dry.preflight_token.clone(),
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: false,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap_err();
        assert!(stale.contains("changed after the preflight"), "{stale}");
        assert_eq!(std::fs::read(&f1).unwrap(), b"changed-after-preflight");
        std::fs::write(&f1, b"temporary-cache-data").unwrap();

        // Real execution moves to Vault
        let res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan,
                approval_hash: hash,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: false,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(res.total_moved_items, 1);
        assert!(!f1.exists());

        // Rollback restores exact file!
        let store = VaultStore::open(&db_path).unwrap();
        let rb = cleandisk_vault::rollback_session(&store, &res.session_id).unwrap();
        assert_eq!(rb.restored_items, 1, "{:?}", rb.errors);
        assert_eq!(std::fs::read(&f1).unwrap(), b"temporary-cache-data");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn skips_entire_action_when_required_closed_process_is_running() {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-proc-lock-{}", uuid::Uuid::new_v4()));
        let cache_dir = base.join("Cache");
        let vault_dir = base.join(".Vault");
        let db_path = base.join("state.db");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let f1 = cache_dir.join("f_000001");
        let f2 = cache_dir.join("f_000002");
        std::fs::write(&f1, b"chunk-1").unwrap();
        std::fs::write(&f2, b"chunk-2").unwrap();

        let plan = CleanPlan::build(
            "TEST-PROC-LOCK".into(),
            vec![CleanActionItem {
                rule_id: "chrome-browser-cache".into(),
                path: cache_dir.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 14,
                estimated_files: 2,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: vec!["chrome.exe".into()],
            }],
        );
        let hash = plan.approval_hash.clone();
        let mut fake_running = HashSet::new();
        fake_running.insert("chrome.exe".to_string());

        let res = execute_approved_plan_internal::<fn(ExecutionProgress)>(
            ExecutePlanRequest {
                expected_preflight: None,
                plan,
                approval_hash: hash,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: false,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            Some(&vault_dir),
            Some(&fake_running),
            None,
        )
        .unwrap();

        assert_eq!(res.total_moved_items, 0);
        assert_eq!(res.details.len(), 1);
        assert_eq!(res.details[0].status, "locked");
        assert!(res.details[0].detail.contains("chrome.exe"));
        assert!(
            f1.exists() && f2.exists(),
            "zero files may be moved when host process runs"
        );

        // Also test live snapshot using the current test binary executable name
        let cur_exe = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let live_plan = CleanPlan::build(
            "TEST-PROC-LIVE".into(),
            vec![CleanActionItem {
                rule_id: "custom-app-cache".into(),
                path: cache_dir.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 14,
                estimated_files: 2,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: vec![cur_exe],
            }],
        );
        let live_hash = live_plan.approval_hash.clone();
        let live_res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan: live_plan,
                approval_hash: live_hash,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: false,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(live_res.total_moved_items, 0);
        assert_eq!(live_res.details[0].status, "locked");
        assert!(f1.exists() && f2.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn unaged_cache_dir_skips_atomically_when_single_file_is_locked() {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-atomic-dir-{}", uuid::Uuid::new_v4()));
        let cache_dir = base.join("Code Cache");
        let vault_dir = base.join(".Vault");
        let db_path = base.join("state.db");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let unlocked_file = cache_dir.join("f_000001");
        let locked_file = cache_dir.join("index");
        std::fs::write(&unlocked_file, b"unlocked-data").unwrap();
        std::fs::write(&locked_file, b"index-header").unwrap();

        // Hold an open write handle on `index` so Restart Manager detects our process locking it.
        let _open_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&locked_file)
            .unwrap();

        let plan = CleanPlan::build(
            "TEST-ATOMIC".into(),
            vec![CleanActionItem {
                rule_id: "test-atomic-cache".into(),
                path: cache_dir.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 25,
                estimated_files: 2,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            }],
        );
        let hash = plan.approval_hash.clone();
        let res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan,
                approval_hash: hash,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: false,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();

        assert_eq!(res.total_moved_items, 0);
        assert_eq!(res.details[0].status, "locked");
        assert!(
            unlocked_file.exists() && locked_file.exists(),
            "unlocked sibling must NOT be moved when cache directory has a locked file"
        );

        drop(_open_lock);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn freshly_unpacked_file_with_old_mtime_and_pyinstaller_mei_are_exempt() {
        let base = std::env::temp_dir().join(format!("cleandisk-dual-ts-{}", uuid::Uuid::new_v4()));
        let unpacked = base.join("unpacked_archive");
        let mei = base.join("_MEI12345");
        std::fs::create_dir_all(&unpacked).unwrap();
        std::fs::create_dir_all(&mei).unwrap();

        let old_mtime = SystemTime::from(Utc::now() - Duration::days(30));
        let fresh_unpacked = unpacked.join("legacy.dll");
        let f = std::fs::File::create(&fresh_unpacked).unwrap();
        f.set_modified(old_mtime).unwrap();
        drop(f);
        let mei_file = mei.join("python312.dll");
        let fm = std::fs::File::create(&mei_file).unwrap();
        fm.set_modified(old_mtime).unwrap();
        drop(fm);

        let config =
            cleandisk_rules::loader::collect_protection_config(&load_builtin_packs().unwrap());
        let protector = AppProtector::build(&config, false);
        let action = CleanActionItem {
            rule_id: "win-user-temp-old".into(),
            path: base.to_string_lossy().into_owned(),
            tier: RiskTier::L4,
            action: RuleAction::Quarantine,
            estimated_bytes: 0,
            estimated_files: 0,
            need_admin: false,
            min_age_minutes: None,
            min_age_days: Some(7),
            exclude_patterns: vec!["*\\_MEI*".into()],
            required_closed_processes: Vec::new(),
        };

        let targets = collect_eligible_targets(&action, &protector, &ReparseGraph::default());
        assert!(
            targets.is_empty(),
            "freshly created file with old mtime or _MEI* file must be exempted: {targets:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn cold_start_reparse_probe_detects_depth4_and_scoped_node_modules_junctions() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-reparse-probe-{}", uuid::Uuid::new_v4()));
        let live_target = base.join("live_target");
        let nm_target = base.join("nm_target");
        let deep_parent = base.join("a").join("b").join("c");
        let scoped_parent = base.join("proj").join("node_modules").join("@scope");
        std::fs::create_dir_all(&live_target).unwrap();
        std::fs::create_dir_all(&nm_target).unwrap();
        std::fs::create_dir_all(&deep_parent).unwrap();
        std::fs::create_dir_all(&scoped_parent).unwrap();

        let deep_link = deep_parent.join("link_depth4");
        let scoped_link = scoped_parent.join("pkg");
        crate::create_ntfs_junction(&deep_link, &live_target).unwrap();
        crate::create_ntfs_junction(&scoped_link, &nm_target).unwrap();

        let edges = cleandisk_core::probe_reparse_edges_under(&base, 5);
        let graph = ReparseGraph::from_edges(edges);
        assert!(graph.is_live_referenced(&live_target.to_string_lossy()));
        assert!(graph.is_live_referenced(&nm_target.to_string_lossy()));

        let _ = cleandisk_vault::safe_remove_tree_no_follow(&base);
    }

    #[cfg(windows)]
    #[test]
    fn self_contained_bun_cache_junctions_measure_and_quarantine_safely_while_blocking_cross_volume(
    ) {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-bun-junc-{}", uuid::Uuid::new_v4()));
        let cache_root = base.join("bun_cache");
        let pkg_real = cache_root.join("bun-types@1.3.6");
        let pkg_wrapper = cache_root.join("bun-types");
        let pkg_link = pkg_wrapper.join("1.3.6");
        let vault_dir = base.join(".Vault");
        let db_path = base.join("state.db");

        std::fs::create_dir_all(&pkg_real).unwrap();
        std::fs::create_dir_all(&pkg_wrapper).unwrap();
        std::fs::write(pkg_real.join("index.d.ts"), b"declare const bun: true;").unwrap();
        crate::create_ntfs_junction(&pkg_link, &pkg_real).unwrap();

        let edges = cleandisk_core::probe_reparse_edges_under(&base, 5);
        let graph = ReparseGraph::from_edges(edges);
        assert!(!graph.is_live_referenced(&cache_root.to_string_lossy()));

        let plan = CleanPlan::build(
            "TEST-BUN".into(),
            vec![CleanActionItem {
                rule_id: "dev-bun-install-cache".into(),
                path: cache_root.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 24,
                estimated_files: 1,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            }],
        );
        let hash = plan.approval_hash.clone();

        // Cross-volume must refuse cleanly instead of half-moving.
        let cross_res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan: plan.clone(),
                approval_hash: hash.clone(),
                track_mode: VaultMode::CrossVolume,
                cross_vault_drive: Some("Z:\\".into()),
                cooling_hours: Some(72),
                dry_run: true,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(cross_res.total_moved_items, 0);
        assert_eq!(cross_res.details[0].status, "skipped");

        // Same-volume quarantines both wrapper and payload atomically and rolls back cleanly.
        let res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan,
                approval_hash: hash,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: false,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(res.total_moved_items, 2);
        assert!(!pkg_real.exists() && !pkg_wrapper.exists());

        let store = VaultStore::open(&db_path).unwrap();
        let rb = cleandisk_vault::rollback_session(&store, &res.session_id).unwrap();
        assert_eq!(rb.restored_items, 2, "{:?}", rb.errors);
        assert!(pkg_real.join("index.d.ts").is_file());

        let _ = cleandisk_vault::safe_remove_tree_no_follow(&base);
    }

    #[test]
    fn permanent_delete_requires_matching_preflight_and_removes_plain_targets_safely() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-perm-del-{}", uuid::Uuid::new_v4()));
        let cache = base.join("cache");
        let sub = cache.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let f1 = cache.join("a.tmp");
        let f2 = sub.join("b.tmp");
        std::fs::write(&f1, vec![1u8; 2048]).unwrap();
        std::fs::write(&f2, vec![2u8; 4096]).unwrap();
        let mut perms = std::fs::metadata(&f2).unwrap().permissions();
        perms.set_readonly(true);
        let _ = std::fs::set_permissions(&f2, perms);

        let db_path = base.join("state.db");
        let vault_dir = base.join("vault");
        let graph = ReparseGraph::from_edges(Vec::new());
        let plan = CleanPlan::build(
            "TEST-PERM-DEL".into(),
            vec![CleanActionItem {
                rule_id: "test.perm_delete".into(),
                path: cache.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 6144,
                estimated_files: 2,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            }],
        );
        let hash = plan.approval_hash.clone();

        // Preflight generated for SameVolume MUST be rejected if caller switches to PermanentDelete.
        let wrong_pre = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan: plan.clone(),
                approval_hash: hash.clone(),
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run: true,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert!(execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: wrong_pre.preflight_token,
                plan: plan.clone(),
                approval_hash: hash.clone(),
                track_mode: VaultMode::PermanentDelete,
                cross_vault_drive: None,
                cooling_hours: Some(0),
                dry_run: false,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .is_err());
        assert!(f1.exists() && f2.exists());

        // Matching PermanentDelete preflight succeeds and permanently deletes both plain & readonly items.
        let pre = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan: plan.clone(),
                approval_hash: hash.clone(),
                track_mode: VaultMode::PermanentDelete,
                cross_vault_drive: None,
                cooling_hours: Some(0),
                dry_run: true,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        let res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: pre.preflight_token,
                plan,
                approval_hash: hash,
                track_mode: VaultMode::PermanentDelete,
                cross_vault_drive: None,
                cooling_hours: Some(0),
                dry_run: false,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(res.track_mode, VaultMode::PermanentDelete);
        assert!(res.vault_root.is_none());
        assert_eq!(res.total_moved_items, 2);
        assert_eq!(res.total_skipped_items, 0);
        assert_eq!(res.details[0].status, "deleted");
        assert!(!f1.exists() && !sub.exists());

        let _ = cleandisk_vault::safe_remove_tree_no_follow(&base);
    }

    #[test]
    fn deduplicates_overlapping_rules_and_ancestor_targets_cleanly() {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-dedup-overlap-{}", uuid::Uuid::new_v4()));
        let temp_root = base.join("Temp");
        let diag_dir = temp_root.join("Diagnostics").join("POWERPNT");
        std::fs::create_dir_all(&diag_dir).unwrap();
        let diag_log = diag_dir.join("Primary.log");
        let other_tmp = temp_root.join("stale.tmp");
        std::fs::write(&diag_log, vec![1u8; 1024]).unwrap();
        std::fs::write(&other_tmp, vec![2u8; 512]).unwrap();

        let db_path = base.join("state.db");
        let vault_dir = base.join("vault");
        let graph = ReparseGraph::default();

        // Both rules select the same Diagnostics subtree (one as parent, one as child file/folder).
        let plan = CleanPlan::build(
            "TEST-DEDUP".into(),
            vec![
                CleanActionItem {
                    rule_id: "test.temp.parent".into(),
                    path: temp_root.to_string_lossy().to_string(),
                    tier: RiskTier::L3,
                    action: RuleAction::Quarantine,
                    estimated_bytes: 1536,
                    estimated_files: 2,
                    need_admin: false,
                    min_age_minutes: None,
                    min_age_days: None,
                    exclude_patterns: Vec::new(),
                    required_closed_processes: Vec::new(),
                },
                CleanActionItem {
                    rule_id: "test.temp.diag".into(),
                    path: diag_dir.to_string_lossy().to_string(),
                    tier: RiskTier::L4,
                    action: RuleAction::Quarantine,
                    estimated_bytes: 1024,
                    estimated_files: 1,
                    need_admin: false,
                    min_age_minutes: None,
                    min_age_days: None,
                    exclude_patterns: Vec::new(),
                    required_closed_processes: Vec::new(),
                },
                CleanActionItem {
                    rule_id: "test.temp.exact_dup".into(),
                    path: diag_log.to_string_lossy().to_string(),
                    tier: RiskTier::L4,
                    action: RuleAction::Quarantine,
                    estimated_bytes: 1024,
                    estimated_files: 1,
                    need_admin: false,
                    min_age_minutes: None,
                    min_age_days: None,
                    exclude_patterns: Vec::new(),
                    required_closed_processes: Vec::new(),
                },
            ],
        );
        let hash = plan.approval_hash.clone();

        // Dry run deduplicates without error and does not double-count.
        let dry = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan: plan.clone(),
                approval_hash: hash.clone(),
                track_mode: VaultMode::PermanentDelete,
                cross_vault_drive: None,
                cooling_hours: Some(0),
                dry_run: true,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(dry.total_moved_items, 2);
        assert_eq!(dry.total_bytes_processed, 1536);

        // Real execution directly without preflight token deletes cleanly once.
        let res = execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: None,
                plan,
                approval_hash: hash,
                track_mode: VaultMode::PermanentDelete,
                cross_vault_drive: None,
                cooling_hours: Some(0),
                dry_run: false,
                run_post_health_check: false,
            },
            &graph,
            Some(&db_path),
            Some(&vault_dir),
        )
        .unwrap();
        assert_eq!(res.total_moved_items, 2);
        assert_eq!(res.total_bytes_processed, 1536);
        assert_eq!(res.total_skipped_items, 0);
        assert!(!diag_log.exists() && !other_tmp.exists());

        let _ = cleandisk_vault::safe_remove_tree_no_follow(&base);
    }
}
