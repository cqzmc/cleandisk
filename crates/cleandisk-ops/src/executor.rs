#[cfg(test)]
use chrono::Duration;
use chrono::Utc;
use cleandisk_core::reparse::{has_plain_cleanup_ancestry, is_cleanup_reparse};
use cleandisk_core::volume::{sample_space, source_space_delta, SpaceSample};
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
use cleandisk_vault::quarantine::CheckedFile;
use cleandisk_vault::{
    preflight_recycle_bin, quarantine_paths_with_mode_cancelable, send_to_recycle_bin_checked,
    RecycleOutcome, RemoveTreeOutcome, VaultMode, VaultStore,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime};
// Built only during the final check of a single target. Never enumerate
// again for deletion: a newly created child has no entry in this list.
#[derive(Default)]
struct VerifiedRemoval {
    single: Option<CheckedFile>,
    files: Vec<(PathBuf, (u32, u64), blake3::Hash)>,
    directories: Vec<(PathBuf, (u32, u64))>,
}

impl VerifiedRemoval {
    fn execute(self, cancel: &AtomicBool) -> RemoveTreeOutcome {
        let mut result = RemoveTreeOutcome::default();
        let mut remove = |file: Result<CheckedFile, String>| {
            if cancel.load(Ordering::Acquire) {
                result.cancelled = true;
                return;
            }
            match file.and_then(|f| f.remove_measured()) {
                Ok((bytes, allocation)) => {
                    result.deleted_files += 1;
                    result.processed_bytes = result.processed_bytes.saturating_add(bytes);
                    result.deleted_bytes = result.deleted_bytes.saturating_add(allocation);
                }
                Err(error) => {
                    result.skipped_files += 1;
                    result.first_error.get_or_insert(error);
                }
            }
        };
        if let Some(file) = self.single {
            remove(Ok(file));
        } else {
            for (path, id, digest) in self.files {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                remove(CheckedFile::recheck(&path, id, Some(digest), cancel));
            }
        }
        result.cancelled |= cancel.load(Ordering::Acquire);
        if result.skipped_files == 0 && !result.cancelled {
            for (dir, id) in self.directories.into_iter().rev() {
                if cancel.load(Ordering::Acquire) {
                    result.cancelled = true;
                    break;
                }
                // Non-recursive disposition fails if any new files appeared.
                if let Err(error) =
                    CheckedFile::recheck(&dir, id, None, cancel).and_then(CheckedFile::remove)
                {
                    result.skipped_files += 1;
                    result.first_error.get_or_insert(error);
                    break;
                }
            }
        }
        result.root_removed = result.skipped_files == 0 && !result.cancelled;
        result
    }
}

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
    pub status: String, // "queued" | "dry_run" | "blocked" | "locked" | "absent" | "skipped" | "cancelled"
    pub moved_items: usize,
    pub skipped_items: usize,
    pub bytes_processed: u64,
    #[serde(default)]
    pub planned_bytes: u64,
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
    #[serde(default)]
    pub cancelled: bool,
    pub vault_root: Option<String>,
    pub total_moved_items: usize,
    pub total_skipped_items: usize,
    /// Known failures included in total_skipped_items for backwards compatibility.
    #[serde(default)]
    pub total_failed_items: usize,
    /// Skips caused by a changed or unverifiable target during one-click cleanup.
    #[serde(default)]
    pub total_changed_items: usize,
    #[serde(default)]
    pub total_unverified_items: usize,
    pub total_bytes_processed: u64,
    #[serde(default)]
    pub space_estimate: Vec<SpaceEstimate>,
    pub free_bytes_before: u64,
    pub free_bytes_after: u64,
    #[serde(default)]
    pub actual_freed_bytes: Option<i64>,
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
    #[serde(default)]
    pub completed_targets: usize,
    #[serde(default)]
    pub total_targets: usize,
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
    let never = AtomicBool::new(false);
    execute_approved_plan_internal(
        req,
        reparse_graph,
        db_path_override,
        vault_base_override,
        ExecutionChecks::default(),
        &never,
        on_progress,
    )
}

pub fn execute_approved_plan_with_cancel_and_progress<F>(
    req: ExecutePlanRequest,
    reparse_graph: &ReparseGraph,
    db_path_override: Option<&Path>,
    vault_base_override: Option<&Path>,
    cancel: &AtomicBool,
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
        ExecutionChecks::default(),
        cancel,
        on_progress,
    )
}

#[derive(Default)]
struct ExecutionChecks<'a> {
    running_procs: Option<&'a HashSet<String>>,
    permanent: Option<&'a mut PermanentBatch>,
}

// Lives only for a single confirmed UI action. Neither the renderer nor a
// later retry can supply or replace these identities.
#[derive(Default)]
struct PermanentBatch {
    targets: std::collections::HashMap<PathBuf, CheckedTarget>,
    volumes: BTreeMap<String, String>,
}

struct CheckedTarget {
    owner: usize,
    digest: Option<[u8; 32]>,
    independent: bool,
}

/// Keep the last content check and the operation together, including when
/// independent small files are handled by separate workers.
fn delete_target(
    target: &(String, PathBuf, u64),
    owner: usize,
    batch: &PermanentBatch,
    links: &mut LinkChanges,
    cancel: &AtomicBool,
) -> Result<cleandisk_vault::RemoveTreeOutcome, &'static str> {
    let (rule, path, size) = target;
    if cancel.load(Ordering::Acquire) {
        return Ok(cleandisk_vault::RemoveTreeOutcome {
            cancelled: true,
            ..Default::default()
        });
    }
    if !has_plain_cleanup_ancestry(path) {
        return Err("Absent, unreadable or linked");
    }
    let expected = batch
        .targets
        .get(path)
        .filter(|item| item.owner == owner)
        .and_then(|item| item.digest)
        .ok_or("New or unavailable")?;
    links.pending.clear();
    links.removal = Some(VerifiedRemoval::default());
    let verified = hash_target(rule, path, *size, cancel, None, Some(links));
    let removal = links.removal.take().ok_or("Missing verification")?;
    if cancel.load(Ordering::Acquire) {
        return Ok(cleandisk_vault::RemoveTreeOutcome {
            cancelled: true,
            ..Default::default()
        });
    }
    if verified.ok() != Some(expected) {
        return Err("Changed or unavailable");
    }
    let outcome = removal.execute(cancel);
    if outcome.root_removed && outcome.skipped_files == 0 {
        links.commit();
    }
    Ok(outcome)
}

/// The desktop confirmation authorizes one pass over the checked selection.
/// CLI, duplicate removal and scheduled tasks still require their exact tokens.
pub fn execute_confirmed_permanent<F: Fn(ExecutionProgress)>(
    req: ExecutePlanRequest,
    graph: &ReparseGraph,
    database: Option<&Path>,
    vault: Option<&Path>,
    cancel: &AtomicBool,
    progress: Option<F>,
) -> Result<PlanExecutionResult, String> {
    if req.track_mode != VaultMode::PermanentDelete
        || req.dry_run
        || req.expected_preflight.is_some()
        || req.cross_vault_drive.is_some()
    {
        return Err("Invalid permanent cleanup request".into());
    }
    let mut batch = PermanentBatch::default();
    let mut review = req.clone();
    review.dry_run = true;
    review.run_post_health_check = false;
    let mut preview = execute_approved_plan_internal(
        review,
        graph,
        database,
        vault,
        ExecutionChecks {
            permanent: Some(&mut batch),
            ..Default::default()
        },
        cancel,
        progress.as_ref(),
    )?;
    if preview.cancelled || cancel.load(Ordering::Acquire) {
        preview.dry_run = false;
        preview.cancelled = true;
        preview.total_moved_items = 0;
        preview.total_bytes_processed = 0;
        for detail in &mut preview.details {
            detail.moved_items = 0;
            detail.bytes_processed = 0;
            detail.status = "cancelled".into();
            detail.detail = "Cancelled before deletion".into();
        }
        return Ok(preview);
    }
    execute_approved_plan_internal(
        req,
        graph,
        database,
        vault,
        ExecutionChecks {
            permanent: Some(&mut batch),
            ..Default::default()
        },
        cancel,
        progress,
    )
}

fn execute_approved_plan_internal<F>(
    req: ExecutePlanRequest,
    reparse_graph: &ReparseGraph,
    db_path_override: Option<&Path>,
    vault_base_override: Option<&Path>,
    mut checks: ExecutionChecks<'_>,
    cancel: &AtomicBool,
    on_progress: Option<F>,
) -> Result<PlanExecutionResult, String>
where
    F: Fn(ExecutionProgress),
{
    let emit = |phase: &str,
                completed: usize,
                total: usize,
                completed_targets: usize,
                total_targets: usize,
                items: usize,
                bytes: u64,
                path: &str| {
        if let Some(ref cb) = on_progress {
            cb(ExecutionProgress {
                phase: phase.to_string(),
                completed_actions: completed,
                total_actions: total,
                completed_targets,
                total_targets,
                moved_items: items,
                bytes_processed: bytes,
                current_path: path.to_string(),
                dry_run: req.dry_run,
            });
        }
    };

    emit("verify", 0, req.plan.actions_preview.len(), 0, 0, 0, 0, "");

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
    let source_drives: HashSet<String> = authorized_actions
        .iter()
        .filter_map(|action| cleandisk_core::volume::normalize_drive_root(&action.path))
        .collect();
    let mut volume_space: BTreeMap<String, Option<SpaceSample>> = source_drives
        .iter()
        .cloned()
        .chain(
            req.cross_vault_drive
                .as_deref()
                .filter(|_| req.track_mode == VaultMode::CrossVolume)
                .and_then(cleandisk_core::volume::normalize_drive_root),
        )
        .map(|root| (root, None))
        .collect();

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
    let running_procs: &HashSet<String> = if let Some(ov) = checks.running_procs {
        ov
    } else {
        owned_running_procs = snapshot_running_process_names();
        &owned_running_procs
    };

    let mut details: Vec<ActionExecutionDetail> = Vec::new();
    let mut raw_targets: Vec<(String, PathBuf, u64, usize)> = Vec::new();
    let mut cancelled = false;

    for (act_idx, act) in authorized_actions.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }
        emit("lock_check", act_idx, total_actions, 0, 0, 0, 0, &act.path);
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
                locking_processes: lock_infos,
                detail: format!("需先关闭运行中的应用: {}", active_procs.join(", ")),
            });
            continue;
        }

        // Expand eligible leaf targets (age-filtered files if min_age is set, or safe direct children of dir)
        let (expanded, has_internal_junction) =
            collect_eligible_targets_with_meta(&effective, &protector, reparse_graph, cancel);
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }
        if expanded.is_empty() {
            details.push(ActionExecutionDetail {
                rule_id: act.rule_id.clone(),
                path: act.path.clone(),
                status: "skipped".into(),
                moved_items: 0,
                skipped_items: 0,
                bytes_processed: 0,
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
        let sample_files = sample_files_for_lock_check(&expanded, sample_limit, cancel);
        let locks = detect_file_locks_batched(&sample_files);
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }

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
                planned_bytes: act.estimated_bytes,
                locking_processes: locks,
                detail: format!(
                    "Gate 4 原子跳过（目录内存在占用文件，禁止半删破坏索引）: {}",
                    names.join(", ")
                ),
            });
            continue;
        }

        let mut unlocked_items;
        let mut locked_count = 0usize;
        let mut bytes_sum = 0u64;

        if locks.is_empty() {
            bytes_sum = expanded.iter().map(|(_, bytes)| bytes).sum();
            unlocked_items = expanded;
        } else {
            unlocked_items = Vec::with_capacity(expanded.len());
            // Fast-probe every item first; batch AccessDenied files in 64-file Restart Manager chunks
            // instead of opening 1 Restart Manager session per AccessDenied file.
            let mut denied_batch: Vec<(PathBuf, u64)> = Vec::new();
            for (item_path, item_bytes) in expanded {
                if cancel.load(Ordering::Acquire) {
                    cancelled = true;
                    break;
                }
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
            if cancelled {
                break;
            }
            for chunk in denied_batch.chunks(64) {
                if cancel.load(Ordering::Acquire) {
                    cancelled = true;
                    break;
                }
                let paths: Vec<&Path> = chunk.iter().map(|(p, _)| p.as_path()).collect();
                if detect_file_locks(&paths).is_empty() {
                    for (item_path, item_bytes) in chunk {
                        bytes_sum += *item_bytes;
                        unlocked_items.push((item_path.clone(), *item_bytes));
                    }
                } else {
                    for (item_path, item_bytes) in chunk {
                        if cancel.load(Ordering::Acquire) {
                            cancelled = true;
                            break;
                        }
                        if detect_file_locks(&[item_path.as_path()]).is_empty() {
                            bytes_sum += *item_bytes;
                            unlocked_items.push((item_path.clone(), *item_bytes));
                        } else {
                            locked_count += 1;
                        }
                    }
                }
                if cancelled {
                    break;
                }
            }
            if cancelled {
                break;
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
                planned_bytes: act.estimated_bytes,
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
        target_details.push(detail_idx);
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
    // Check all source volumes before allowing the first Recycle Bin operation.
    if !cancelled {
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
            let total_target_bytes = targets_to_move
                .iter()
                .map(|(_, _, bytes)| *bytes)
                .fold(0u64, u64::saturating_add);
            let required =
                total_target_bytes.saturating_add((total_target_bytes / 20).max(64 * 1024 * 1024));
            if total_target_bytes > 0 && current.free_bytes < required {
                return Err(format!(
                    "Insufficient space for quarantine on {root}: {required} bytes required"
                ));
            }
        }
    }
    let measurements = std::sync::Mutex::new(AllocationLedger::default());
    let mut strict_batch = PermanentBatch::default();
    let mut total_changed = 0;
    let preflight_token = if cancelled {
        None
    } else if let Some(batch) = checks.permanent.as_deref_mut() {
        if req.dry_run {
            for drive in &source_drives {
                let id = cleandisk_core::volume::volume_guid(drive)
                    .ok_or("Could not verify the source volume")?;
                batch.volumes.insert(drive.clone(), id);
            }
            batch.targets = targets_to_move
                .par_iter()
                .zip(&target_details)
                .map(|((rule, path, bytes), &owner)| {
                    let mut links = LinkChanges::default();
                    let digest =
                        hash_target(rule, path, *bytes, cancel, None, Some(&mut links)).ok();
                    let independent =
                        digest.is_some() && links.single_file && *bytes <= 1024 * 1024;
                    (
                        path.clone(),
                        CheckedTarget {
                            owner,
                            digest,
                            independent,
                        },
                    )
                })
                .collect();
            cancelled = cancel.load(Ordering::Acquire);
        } else {
            // A changed volume invalidates the complete selection. File-level
            // differences below are local to their original deletion unit.
            if batch.volumes.len() != source_drives.len()
                || source_drives.iter().any(|drive| {
                    batch.volumes.get(drive).is_none_or(|id| {
                        cleandisk_core::volume::volume_guid(drive).as_ref() != Some(id)
                    })
                })
            {
                return Err("Could not verify the source volume".into());
            }
            let mut missing = vec![0usize; details.len()];
            for target in batch.targets.values() {
                missing[target.owner] += 1;
            }
            for ((_, path, _), &index) in targets_to_move.iter().zip(&target_details) {
                if batch
                    .targets
                    .get(path)
                    .is_some_and(|target| target.owner == index)
                {
                    missing[index] = missing[index].saturating_sub(1);
                }
            }
            for (detail, absent) in details.iter_mut().zip(missing) {
                let unavailable = usize::from(detail.status == "absent");
                let count = detail.skipped_items.max(absent).max(unavailable);
                total_changed += count - detail.skipped_items;
                detail.skipped_items = count;
            }
        }
        None
    } else {
        measured_preflight(
            req.dry_run,
            req.expected_preflight.as_deref(),
            (
                &req.approval_hash,
                req.track_mode,
                req.cooling_hours,
                &cross_destination,
            ),
            &targets_to_move,
            cancel,
            req.dry_run.then_some(&measurements),
            Some(PreflightContext {
                owners: &target_details,
                details: &details,
                permanent: (!req.dry_run && req.track_mode == VaultMode::PermanentDelete)
                    .then_some(&mut strict_batch),
            }),
        )?
    };

    // GATE 5: Execute movement
    let mut total_moved = 0usize;
    let mut total_unverified = 0usize;
    let mut total_failed = 0usize;
    let mut total_skipped = details
        .iter()
        .map(|detail| detail.skipped_items)
        .sum::<usize>();
    let mut total_bytes = 0u64;
    let mut vault_root_out = None;
    let mut skipped_reasons = Vec::new();
    let total_targets = targets_to_move.len();

    if cancelled {
        for detail in details
            .iter_mut()
            .filter(|detail| detail.status == "queued")
        {
            detail.moved_items = 0;
            detail.bytes_processed = 0;
            detail.status = "cancelled".into();
            detail.detail = "Cancelled by user".into();
        }
    }

    if !req.dry_run && !cancelled && !targets_to_move.is_empty() {
        for (root, free) in &mut volume_space {
            *free = sample_space(root);
        }
    }

    if !cancelled && !req.dry_run && !targets_to_move.is_empty() {
        emit(
            "moving",
            total_actions,
            total_actions,
            0,
            total_targets,
            0,
            0,
            targets_to_move
                .first()
                .map(|(_, p, _)| p.to_string_lossy().into_owned())
                .unwrap_or_default()
                .as_str(),
        );
        match req.track_mode {
            VaultMode::SameVolume | VaultMode::CrossVolume => {
                let store = VaultStore::open(&database).map_err(|e| e.to_string())?;
                let mut last_emit = Instant::now();
                let qrep = quarantine_paths_with_mode_cancelable(
                    &store,
                    &session_id,
                    &req.approval_hash,
                    req.track_mode,
                    &vault_base,
                    cooling_hours,
                    &targets_to_move,
                    cancel,
                    Some(
                        |done_targets: usize, moved: usize, bytes: u64, cur_path: &str| {
                            if done_targets == 0
                                || done_targets >= total_targets
                                || last_emit.elapsed().as_millis() >= 80
                            {
                                last_emit = Instant::now();
                                emit(
                                    "moving",
                                    total_actions,
                                    total_actions,
                                    done_targets,
                                    total_targets,
                                    moved,
                                    bytes,
                                    cur_path,
                                );
                            }
                        },
                    ),
                )
                .map_err(|e| e.to_string())?;
                total_moved = qrep.moved_items;
                total_skipped += qrep.skipped_items.saturating_sub(qrep.unverified_items);
                total_failed += qrep.failed_items;
                total_unverified += qrep.unverified_items;
                total_bytes = qrep.moved_bytes;
                skipped_reasons = qrep.skipped_reasons;
                vault_root_out = Some(qrep.vault_root);
                if qrep.cancelled {
                    cancelled = true;
                }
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
                            if cancelled {
                                detail.status = "cancelled".into();
                                detail.detail = "Cancelled by user".into();
                            } else {
                                detail.status = "skipped".into();
                                detail.detail = "No verified isolation receipt".into();
                            }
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
                            } else if !cancelled {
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
                let mut completed_targets = 0usize;
                for (drive, indices) in recycle_batches {
                    for chunk in indices.chunks(64) {
                        if cancel.load(Ordering::Acquire) {
                            cancelled = true;
                            break;
                        }
                        let paths: Vec<_> = chunk
                            .iter()
                            .map(|&i| targets_to_move[i].1.clone())
                            .collect();
                        let bytes = chunk.iter().map(|&i| targets_to_move[i].2).sum();
                        let outcomes = if stop {
                            vec![RecycleOutcome::Skipped; paths.len()]
                        } else {
                            send_to_recycle_bin_checked(&drive, &paths, bytes).unwrap_or_else(
                                |err| {
                                    total_failed += paths.len();
                                    skipped_reasons.push(err);
                                    stop = true;
                                    vec![RecycleOutcome::Skipped; paths.len()]
                                },
                            )
                        };
                        let mut last_path = String::new();
                        for (&index, outcome) in chunk.iter().zip(outcomes) {
                            let (_, path, size) = &targets_to_move[index];
                            last_path = path.to_string_lossy().into_owned();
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
                                    detail.detail =
                                        "Some Recycle Bin results need verification".into();
                                    skipped_reasons.push(format!(
                                        "No verified Recycle Bin receipt: {}",
                                        path.display()
                                    ));
                                }
                            }
                        }
                        completed_targets += chunk.len();
                        emit(
                            "moving",
                            total_actions,
                            total_actions,
                            completed_targets,
                            total_targets,
                            total_moved,
                            total_bytes,
                            &last_path,
                        );
                    }
                    if cancelled {
                        break;
                    }
                }
                if cancelled {
                    for detail in details.iter_mut().filter(|d| {
                        d.status == "skipped" && d.moved_items == 0 && d.skipped_items == 0
                    }) {
                        detail.status = "cancelled".into();
                        detail.detail = "Cancelled by user".into();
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
                let mut link_changes = LinkChanges::default();
                let mut last_emit = Instant::now();
                let batch = checks.permanent.as_deref().unwrap_or(&strict_batch);
                let mut start = 0;
                while start < total_targets {
                    if cancel.load(Ordering::Acquire) {
                        cancelled = true;
                        break;
                    }
                    if start == 0 || last_emit.elapsed().as_millis() >= 80 {
                        last_emit = Instant::now();
                        emit(
                            "moving",
                            total_actions,
                            total_actions,
                            start,
                            total_targets,
                            total_moved,
                            total_bytes,
                            &targets_to_move[start].1.to_string_lossy(),
                        );
                    }
                    // Shared links, directories and large files remain serial.
                    // Drain every in-flight receipt before reporting cancellation.
                    let count = (start..(start + 4).min(total_targets))
                        .take_while(|&i| {
                            batch
                                .targets
                                .get(&targets_to_move[i].1)
                                .is_some_and(|item| item.independent)
                        })
                        .count()
                        .max(1);
                    let run = |i: usize, links: &mut LinkChanges| {
                        delete_target(&targets_to_move[i], target_details[i], batch, links, cancel)
                    };
                    let outcomes = if count == 1 {
                        vec![run(start, &mut link_changes)]
                    } else {
                        (start..start + count)
                            .into_par_iter()
                            .map(|i| run(i, &mut LinkChanges::default()))
                            .collect()
                    };
                    for (offset, receipt) in outcomes.into_iter().enumerate() {
                        let index = start + offset;
                        let path = &targets_to_move[index].1;
                        let detail = &mut details[target_details[index]];
                        let outcome = match receipt {
                            Ok(outcome) => outcome,
                            Err(reason) => {
                                total_changed += 1;
                                total_skipped += 1;
                                detail.skipped_items += 1;
                                detail.detail = reason.into();
                                skipped_reasons.push(format!("{reason}: {}", path.display()));
                                continue;
                            }
                        };
                        if outcome.root_removed {
                            total_moved += 1;
                            total_bytes = total_bytes.saturating_add(outcome.processed_bytes);
                            detail.moved_items += 1;
                            detail.bytes_processed = detail
                                .bytes_processed
                                .saturating_add(outcome.processed_bytes);
                            detail.status = "deleted".into();
                            detail.detail = "Permanently deleted".into();
                        } else if outcome.deleted_files > 0 {
                            total_moved += 1;
                            total_bytes = total_bytes.saturating_add(outcome.processed_bytes);
                            detail.moved_items += 1;
                            detail.bytes_processed = detail
                                .bytes_processed
                                .saturating_add(outcome.processed_bytes);
                            if outcome.cancelled {
                                cancelled = true;
                                detail.status = "cancelled".into();
                                detail.detail = "Cancelled by user (partially deleted)".into();
                                continue;
                            }
                            let skipped_now = outcome.skipped_files.max(1);
                            total_skipped += skipped_now;
                            detail.skipped_items += skipped_now;
                            detail.status = "deleted".into();
                            detail.detail = "Partially deleted (some files in use)".into();
                            if let Some(err) = outcome.first_error {
                                total_failed += 1;
                                skipped_reasons
                                    .push(format!("Partially deleted {}: {err}", path.display()));
                            }
                        } else if outcome.cancelled {
                            cancelled = true;
                            continue;
                        } else {
                            total_failed += 1;
                            total_skipped += 1;
                            detail.skipped_items += 1;
                            let reason = outcome
                                .first_error
                                .unwrap_or_else(|| "Deletion could not be verified".into());
                            skipped_reasons.push(format!(
                                "Failed to permanently delete {}: {reason}",
                                path.display()
                            ));
                        }
                    }
                    start += count;
                    if cancelled {
                        break;
                    }
                }
                if cancelled {
                    for detail in details.iter_mut().filter(|d| {
                        d.status == "skipped" && d.moved_items == 0 && d.skipped_items == 0
                    }) {
                        detail.status = "cancelled".into();
                        detail.detail = "Cancelled by user".into();
                    }
                }
            }
        }
    } else if req.dry_run {
        total_moved = details.iter().map(|d| d.moved_items).sum();
        total_bytes = details.iter().map(|d| d.bytes_processed).sum();
    }

    // Sample each volume once per boundary. Do not attribute writes on a
    // skipped drive, double-count drive aliases or sum incomplete observations.
    let changed_drives: HashSet<_> = details
        .iter()
        .filter(|d| d.moved_items != 0)
        .filter_map(|d| cleandisk_core::volume::normalize_drive_root(&d.path))
        .collect();
    let observations: Vec<_> = volume_space
        .into_iter()
        .filter(|_| !req.dry_run)
        .map(|(root, before)| {
            let after = before
                .as_ref()
                .and_then(|a| sample_space(&root).filter(|b| a.id == b.id));
            (root, before, after)
        })
        .collect();
    let actual_freed_bytes = source_space_delta(
        observations
            .iter()
            .filter(|(root, _, _)| changed_drives.contains(root))
            .map(|(_, a, b)| (a.as_ref(), b.as_ref())),
    );
    let volume_space: Vec<_> = observations
        .into_iter()
        .map(|(root, before, after)| VolumeSpaceChange {
            root,
            before: before.map(|v| v.available),
            after: after.map(|v| v.available),
        })
        .collect();
    let primary = volume_space.iter().find(|v| v.root == primary_drive);
    let free_before = primary.and_then(|v| v.before).unwrap_or(0);
    let free_after = primary.and_then(|v| v.after).unwrap_or(free_before);

    // GATE 6: Automatic Post-Flight Electron app.asar.unpacked Health Check
    let (health_ran, health_reports, broken_count) =
        if req.run_post_health_check && !req.dry_run && (!cancelled || total_moved > 0) {
            emit(
                "health_check",
                total_actions,
                total_actions,
                total_targets,
                total_targets,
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
        total_targets,
        total_targets,
        total_moved,
        total_bytes,
        "",
    );

    Ok(PlanExecutionResult {
        session_id,
        approval_hash: req.approval_hash,
        preflight_token,
        track_mode: req.track_mode,
        dry_run: req.dry_run,
        cancelled,
        vault_root: vault_root_out,
        total_moved_items: total_moved,
        total_skipped_items: total_skipped,
        total_failed_items: total_failed,
        total_changed_items: total_changed,
        total_unverified_items: total_unverified,
        total_bytes_processed: total_bytes,
        space_estimate: measurements.into_inner().unwrap().finish(req.track_mode),
        free_bytes_before: free_before,
        free_bytes_after: free_after,
        actual_freed_bytes,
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

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SpaceEstimate {
    pub root: String,
    pub immediate_bytes: u64,
    pub shared_bytes: u64,
    pub unknown_files: usize,
}

// A selected hard link only releases storage when all names for the file are removed.
#[derive(Default)]
struct AllocationLedger {
    files: BTreeMap<(u32, u64), (String, u64, u32, u32)>,
    unknown: BTreeMap<String, usize>,
}

impl AllocationLedger {
    fn record(&mut self, root: String, key: (u32, u64), info: Option<(u64, u32)>) {
        if let Some((bytes, links)) = info {
            let entry = self.files.entry(key).or_insert((root, bytes, links, 0));
            entry.3 += 1;
        } else {
            *self.unknown.entry(root).or_default() += 1;
        }
    }

    fn finish(self, mode: VaultMode) -> Vec<SpaceEstimate> {
        let mut rows = BTreeMap::<String, SpaceEstimate>::new();
        for (root, bytes, links, selected) in self.files.into_values() {
            let row = rows.entry(root).or_default();
            if links != selected {
                row.shared_bytes += bytes;
            } else if matches!(mode, VaultMode::PermanentDelete | VaultMode::CrossVolume) {
                row.immediate_bytes += bytes;
            }
        }
        for (root, count) in self.unknown {
            rows.entry(root).or_default().unknown_files += count;
        }
        rows.into_iter()
            .map(|(root, row)| SpaceEstimate { root, ..row })
            .collect()
    }
}

// Deleting a checked name changes the link count seen at the next name.
// Only compensate for our own confirmed deletions of the same file identity.
#[derive(Default)]
struct LinkChanges {
    removal: Option<VerifiedRemoval>,
    single_file: bool,
    directory: bool,
    removed: std::collections::HashMap<(u32, u64), u32>,
    pending: Vec<(u32, u64)>,
}

impl LinkChanges {
    fn commit(&mut self) {
        for key in self.pending.drain(..) {
            *self.removed.entry(key).or_default() += 1;
        }
    }
}

fn hash_preflight_entry(
    h: &mut blake3::Hasher,
    path: &Path,
    meta: &std::fs::Metadata,
    cancel: &AtomicBool,
    ledger: Option<&std::sync::Mutex<AllocationLedger>>,
    mut link_changes: Option<&mut LinkChanges>,
) -> Result<bool, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Preflight cancelled".into());
    }
    let is_link = is_cleanup_reparse(meta);
    let path_str = path.to_string_lossy();
    h.update(&(path_str.len() as u64).to_le_bytes());
    h.update(path_str.as_bytes());
    h.update(&[u8::from(meta.is_dir()), u8::from(is_link)]);
    h.update(&meta.len().to_le_bytes());
    hash_system_time(h, meta.modified().ok());
    hash_system_time(h, meta.created().ok());
    if is_link && link_changes.is_some() {
        return Err("Linked or cloud entry in permanent cleanup".into());
    }
    if is_link {
        // A permitted internal junction is an entry, never a tree to follow.
        let target = std::fs::read_link(path).map_err(|e| e.to_string())?;
        h.update(target.as_os_str().as_encoded_bytes());
        return Ok(true);
    }

    // Bind the checked object, even when a replacement preserves size and timestamps.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let offline = FILE_ATTRIBUTE_OFFLINE.0
            | FILE_ATTRIBUTE_PINNED.0
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
            | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;
        if meta.file_attributes() & offline != 0 {
            return Err(format!("Cloud or pinned item skipped: {}", path.display()));
        }
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let hold = link_changes
        .as_ref()
        .is_some_and(|l| l.removal.is_some() && !l.directory);
    let held = if hold {
        Some(CheckedFile::open(path)?)
    } else {
        None
    };
    let plain;
    let mut file = if let Some(checked) = &held {
        checked.file()
    } else {
        plain = options
            .open(path)
            .map_err(|e| format!("Cannot verify {}: {e}", path.display()))?;
        &plain
    };
    let opened = file
        .metadata()
        .map_err(|e| format!("Cannot verify {}: {e}", path.display()))?;
    if is_cleanup_reparse(&opened) || opened.is_dir() != meta.is_dir() || opened.len() != meta.len()
    {
        return Err(format!("Path changed during preflight: {}", path.display()));
    }
    let identity = CheckedFile::identity(file)?;
    #[cfg(windows)]
    {
        let (volume, id) = identity;
        h.update(&volume.to_le_bytes());
        h.update(&id.to_le_bytes());
        if opened.is_file() {
            use std::os::windows::fs::MetadataExt;
            let info = cleandisk_core::volume::file_allocation(file, opened.file_attributes());
            if let Some((size, mut links)) = info {
                if let Some(changes) = link_changes.as_deref_mut() {
                    changes.single_file = links == 1 && !changes.directory;
                    let key = (volume, id);
                    links = links
                        .checked_add(changes.removed.get(&key).copied().unwrap_or_default())
                        .ok_or("Invalid hard link count")?;
                    if links > 1 {
                        changes.pending.push(key);
                    }
                }
                h.update(&size.to_le_bytes());
                h.update(&links.to_le_bytes());
            }
            if let Some(ledger) = ledger {
                let drive =
                    cleandisk_core::volume::normalize_drive_root(&path_str).unwrap_or_default();
                ledger.lock().unwrap().record(drive, (volume, id), info);
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        h.update(&opened.dev().to_le_bytes());
        h.update(&opened.ino().to_le_bytes());
    }
    if opened.is_file() {
        use std::io::Read;
        let mut buffer = [0u8; 32 * 1024];
        let mut contents = blake3::Hasher::new();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("Preflight cancelled".into());
            }
            let n = file
                .read(&mut buffer)
                .map_err(|e| format!("Cannot verify {}: {e}", path.display()))?;
            if n == 0 {
                break;
            }
            contents.update(&buffer[..n]);
        }
        let digest = contents.finalize();
        h.update(digest.as_bytes());
        if let Some(removal) = link_changes.and_then(|l| l.removal.as_mut()) {
            if held.is_some() {
                removal.single = held;
            } else {
                removal.files.push((path.to_owned(), identity, digest));
            }
        }
    } else if let Some(removal) = link_changes.and_then(|l| l.removal.as_mut()) {
        removal.directories.push((path.to_owned(), identity));
    }
    Ok(false)
}

fn hash_preflight_root(
    rule: &str,
    root: &Path,
    bytes: u64,
    cancel: &AtomicBool,
    ledger: Option<&std::sync::Mutex<AllocationLedger>>,
) -> Result<[u8; 32], String> {
    hash_target(rule, root, bytes, cancel, ledger, None)
}

fn hash_target(
    rule: &str,
    root: &Path,
    bytes: u64,
    cancel: &AtomicBool,
    ledger: Option<&std::sync::Mutex<AllocationLedger>>,
    mut changes: Option<&mut LinkChanges>,
) -> Result<[u8; 32], String> {
    let mut h = blake3::Hasher::new();
    h.update(&(rule.len() as u64).to_le_bytes());
    h.update(rule.as_bytes());
    h.update(&bytes.to_le_bytes());

    let root_meta = std::fs::symlink_metadata(root)
        .map_err(|err| format!("Path changed during preflight: {}: {err}", root.display()))?;
    if let Some(ref mut state) = changes {
        state.directory = root_meta.is_dir();
    }
    let root_link = hash_preflight_entry(
        &mut h,
        root,
        &root_meta,
        cancel,
        ledger,
        changes.as_deref_mut(),
    )?;
    if root_meta.is_dir() && !root_link {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let mut entries = std::fs::read_dir(&dir)
                .map_err(|err| format!("Could not check directory {}: {err}", dir.display()))?
                .map(|item| {
                    if cancel.load(Ordering::Acquire) {
                        return Err("Preflight cancelled".to_owned());
                    }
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
                let is_link = hash_preflight_entry(
                    &mut h,
                    &path,
                    &meta,
                    cancel,
                    ledger,
                    changes.as_deref_mut(),
                )?;
                if meta.is_dir() && !is_link {
                    stack.push(path);
                }
            }
        }
    }
    Ok(*h.finalize().as_bytes())
}

pub(crate) fn leftover_destination(
    mode: VaultMode,
    drive: Option<&str>,
    files: &[(String, PathBuf, u64)],
) -> Result<Option<String>, String> {
    if mode != VaultMode::CrossVolume || files.is_empty() {
        return Ok(None);
    }
    let root = drive
        .and_then(cleandisk_core::volume::normalize_drive_root)
        .ok_or("请选择隔离盘")?;
    let info = probe_volume_info(&root)
        .filter(|v| v.drive_type == "Fixed" && v.filesystem.eq_ignore_ascii_case("NTFS"))
        .ok_or("隔离盘不可用，请选择其他固定 NTFS 磁盘")?;
    let id = cleandisk_core::volume::volume_guid(&root).ok_or("无法核实隔离盘")?;
    let mut bytes = 0u64;
    for (_, path, size) in files {
        let source = cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy())
            .and_then(|root| cleandisk_core::volume::volume_guid(&root))
            .ok_or("无法核实来源盘")?;
        if source == id {
            return Err("隔离盘不能与来源相同，请重新选择。".into());
        }
        bytes = bytes.saturating_add(*size);
    }
    if info.free_bytes < bytes.saturating_add((bytes / 20).max(64 * 1024 * 1024)) {
        return Err("隔离盘空间不足，请重新选择。".into());
    }
    Ok(Some(id))
}

/// Bind the exact expanded files and destination to a short-lived preview.
pub(crate) fn check_preflight(
    dry_run: bool,
    expected: Option<&str>,
    scope: impl Serialize,
    targets: &[(String, PathBuf, u64)],
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    measured_preflight(dry_run, expected, scope, targets, cancel, None, None)
}

// Diagnostic hints only. The full token must still match before any mutation.
// Keep the CLI token short and avoid retaining paths or file contents.
struct PreviewHints {
    token: String,
    actions: Vec<[u8; 32]>,
}
static RECENT_PREVIEWS: std::sync::Mutex<std::collections::VecDeque<PreviewHints>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

fn path_check_error(message: &str, problems: BTreeMap<&str, &str>) -> String {
    format!(
        "{message}\nCLEANDISK_PATHS:{}",
        serde_json::to_string(&problems).unwrap_or_default()
    )
}

struct PreflightContext<'a> {
    owners: &'a [usize],
    details: &'a [ActionExecutionDetail],
    permanent: Option<&'a mut PermanentBatch>,
}

fn measured_preflight(
    dry_run: bool,
    expected: Option<&str>,
    scope: impl Serialize,
    targets: &[(String, PathBuf, u64)],
    cancel: &AtomicBool,
    ledger: Option<&std::sync::Mutex<AllocationLedger>>,
    mut context: Option<PreflightContext<'_>>,
) -> Result<Option<String>, String> {
    let now = Utc::now().timestamp();
    let timestamp =
        match (dry_run, expected) {
            (true, None) => now,
            (true, Some(_)) => return Err("Do not pass a previous token to --dry-run.".into()),
            (false, None) => return Err(
                "A preflight token is required. Run --dry-run first, then pass --preflight-token."
                    .into(),
            ),
            (false, Some(token)) => token
                .split_once('.')
                .and_then(|(raw, _)| raw.parse::<i64>().ok())
                .filter(|time| (now.saturating_sub(600)..=now).contains(time))
                .ok_or("The preflight check expired. Check the plan again.")?,
        };
    let mut ordered: Vec<_> = targets.iter().zip(0..).collect();
    ordered.sort_unstable();
    let mut volume_ids = BTreeMap::new();
    for ((_, root, _), _) in &ordered {
        if let Some(volume) = cleandisk_core::volume::normalize_drive_root(&root.to_string_lossy())
        {
            if let std::collections::btree_map::Entry::Vacant(entry) = volume_ids.entry(volume) {
                let volume = entry.key();
                let id = cleandisk_core::volume::volume_guid(volume);
                #[cfg(windows)]
                if id.is_none() {
                    return Err(format!("Could not verify the source volume {volume}"));
                }
                entry.insert(id);
            }
        }
    }
    let root_hashes: Vec<_> = ordered
        .par_iter()
        .map(|((rule, root, bytes), _)| hash_preflight_root(rule, root, *bytes, cancel, ledger))
        .collect();
    if cancel.load(Ordering::Acquire) {
        return Err("Preflight cancelled".into());
    }
    let mut marks = vec![[0u8; 32]; context.as_ref().map_or(0, |c| c.details.len())];
    let mut problems = BTreeMap::new();
    for (((_, path, _), index), checked) in ordered.iter().zip(&root_hashes) {
        match (context.as_mut(), checked) {
            (Some(c), Err(reason)) => {
                problems
                    .entry(c.details[c.owners[*index]].path.as_str())
                    .or_insert(reason.as_str());
            }
            (None, Err(reason)) => return Err(reason.clone()),
            (Some(c), Ok(hash)) => {
                let owner = c.owners[*index];
                if let Some(batch) = c.permanent.as_deref_mut() {
                    batch.targets.insert(
                        path.clone(),
                        CheckedTarget {
                            owner,
                            digest: Some(*hash),
                            independent: false,
                        },
                    );
                }
                let mark = &mut marks[owner];
                *mark = *blake3::Hasher::new()
                    .update(mark)
                    .update(hash)
                    .finalize()
                    .as_bytes();
            }
            _ => {}
        }
    }
    if !problems.is_empty() {
        return Err(path_check_error(
            "Cannot verify selected paths during preflight.",
            problems,
        ));
    }
    // Time spent reading large selections is not part of the user's review window.
    let timestamp = if dry_run {
        Utc::now().timestamp()
    } else {
        timestamp
    };
    let mut digest = blake3::Hasher::new();
    let options = serde_json::to_vec(&("cleandisk-preflight-3", scope, timestamp))
        .map_err(|err| err.to_string())?;
    digest.update(&options);
    for root_hash in root_hashes {
        digest.update(&root_hash?);
    }
    digest.update(&serde_json::to_vec(&volume_ids).map_err(|err| err.to_string())?);
    let token = format!("{timestamp}.{}", digest.finalize().to_hex());
    if let Some(previous) = expected.filter(|previous| *previous != token) {
        let message =
            "Cleanup inputs changed after the preflight check. Check again before proceeding.";
        if let Some(PreflightContext { details, .. }) = context {
            if let Ok(cache) = RECENT_PREVIEWS.lock() {
                if let Some(saved) = cache
                    .iter()
                    .find(|p| p.token == previous && p.actions.len() == marks.len())
                {
                    let mut changed = BTreeMap::new();
                    for ((before, after), detail) in saved.actions.iter().zip(&marks).zip(details) {
                        if before != after {
                            changed.insert(
                                detail.path.as_str(),
                                if detail.status == "locked" {
                                    "locked"
                                } else {
                                    "changed"
                                },
                            );
                        }
                    }
                    if !changed.is_empty() {
                        return Err(path_check_error(message, changed));
                    }
                }
            }
        }
        return Err(message.into());
    }
    if dry_run && !marks.is_empty() {
        if let Ok(mut cache) = RECENT_PREVIEWS.lock() {
            cache.truncate(3);
            cache.push_front(PreviewHints {
                token: token.clone(),
                actions: marks,
            });
        }
    }
    Ok(dry_run.then_some(token))
}

#[cfg(test)]
fn collect_eligible_targets(
    act: &CleanActionItem,
    protector: &AppProtector,
    reparse_graph: &ReparseGraph,
) -> Vec<(PathBuf, u64)> {
    collect_eligible_targets_with_meta(act, protector, reparse_graph, &AtomicBool::new(false)).0
}

fn collect_eligible_targets_with_meta(
    act: &CleanActionItem,
    protector: &AppProtector,
    reparse_graph: &ReparseGraph,
    cancel: &AtomicBool,
) -> (Vec<(PathBuf, u64)>, bool) {
    if cancel.load(Ordering::Acquire) {
        return (Vec::new(), false);
    }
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
            if cancel.load(Ordering::Acquire) {
                return (Vec::new(), false);
            }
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
                if cancel.load(Ordering::Acquire) {
                    return Vec::new();
                }
                if depth > 12 {
                    continue;
                }
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    if cancel.load(Ordering::Acquire) {
                        return Vec::new();
                    }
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
    let entries: Vec<std::fs::DirEntry> = rd
        .flatten()
        .take_while(|_| !cancel.load(Ordering::Acquire))
        .collect();
    let measure_child = |e: std::fs::DirEntry| -> Option<((PathBuf, u64), bool)> {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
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
                cancel,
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

fn sample_files_for_lock_check(
    items: &[(PathBuf, u64)],
    limit: usize,
    cancel: &AtomicBool,
) -> Vec<PathBuf> {
    let mut priority = Vec::new();
    let mut regular = Vec::new();
    let mut stack: Vec<(PathBuf, u32)> = Vec::new();

    for (p, _) in items {
        if priority.len() >= limit || cancel.load(Ordering::Acquire) {
            break;
        }
        let Ok(md) = std::fs::symlink_metadata(p) else {
            continue;
        };
        if is_cleanup_reparse(&md) {
            continue;
        }
        if md.is_file() {
            if is_priority_lock_file(p) {
                priority.push(p.clone());
            } else if regular.len() < limit {
                regular.push(p.clone());
            }
        } else if md.is_dir() {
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
            if cancel.load(Ordering::Acquire) {
                return Vec::new();
            }
            let ep = e.path();
            let Ok(md) = e.metadata() else {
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

    fn run_after_preview(
        mut request: ExecutePlanRequest,
        graph: &ReparseGraph,
        database: Option<&Path>,
        vault: Option<&Path>,
    ) -> Result<PlanExecutionResult, String> {
        request.dry_run = true;
        let checked = execute_approved_plan(request.clone(), graph, database, vault)?;
        request.dry_run = false;
        request.expected_preflight = checked.preflight_token;
        execute_approved_plan(request, graph, database, vault)
    }

    #[test]
    fn preflight_rejects_changed_volume_and_added_or_retained_targets() {
        let cancel = AtomicBool::new(false);
        let path = std::env::temp_dir().join(format!("cd-scope-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let targets = [("test".into(), path.clone(), 0)];
        let preview = check_preflight(true, None, "volume A", &targets, &cancel).unwrap();
        let token = preview.as_deref();
        assert!(check_preflight(false, token, "volume A", &targets, &cancel).is_ok());
        assert!(check_preflight(false, token, "volume B", &targets, &cancel).is_err());
        assert!(check_preflight(false, token, "volume A", &[], &cancel).is_err());
        std::fs::write(path.join("new.xlsx"), b"new").unwrap();
        assert!(check_preflight(false, token, "volume A", &targets, &cancel).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn preflight_checks_contents_even_if_length_and_modified_time_match() {
        let path = std::env::temp_dir().join(format!("cd-check-{}", uuid::Uuid::new_v4()));
        let cancel = AtomicBool::new(false);
        std::fs::write(&path, b"contract A").unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let before = hash_preflight_root("test", &path, 10, &cancel, None).unwrap();
        std::fs::write(&path, b"contract B").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let after = hash_preflight_root("test", &path, 10, &cancel, None).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_ne!(before, after);
    }
    #[test]
    #[cfg(windows)]
    fn preflight_counts_real_link_allocation_once() {
        let base = std::env::temp_dir().join(format!("cd-ledger-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&base).unwrap();
        let source = base.join("quote.xlsx");
        let other = base.join("copy.xlsx");
        std::fs::write(&source, [7; 16384]).unwrap();
        std::fs::hard_link(&source, &other).unwrap();
        let cancel = AtomicBool::new(false);
        let estimate = |path: &Path| {
            let ledger = std::sync::Mutex::new(AllocationLedger::default());
            hash_preflight_root("test", path, 16384, &cancel, Some(&ledger)).unwrap();
            ledger
                .into_inner()
                .unwrap()
                .finish(VaultMode::CrossVolume)
                .remove(0)
        };
        let single = estimate(&other);
        let both = estimate(&base);
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(other).unwrap();
        std::fs::remove_dir(base).unwrap();
        assert_eq!(single.immediate_bytes, 0);
        assert!(single.shared_bytes > 0);
        assert_eq!(both.immediate_bytes, single.shared_bytes);
        assert_eq!(both.shared_bytes, 0);
    }

    #[test]
    fn estimates_only_last_links_on_source_volume() {
        let ledger = |count| {
            let mut x = AllocationLedger::default();
            for _ in 0..count {
                x.record("C:".into(), (7, 11), Some((15 << 30, 2)));
            }
            x.record("C:".into(), (7, 12), None);
            x
        };
        for mode in [VaultMode::RecycleBin, VaultMode::SameVolume] {
            assert_eq!(ledger(2).finish(mode)[0].immediate_bytes, 0);
        }
        let row = ledger(1).finish(VaultMode::PermanentDelete).remove(0);
        assert_eq!(
            (row.shared_bytes, row.immediate_bytes, row.unknown_files),
            (15 << 30, 0, 1)
        );
        assert_eq!(
            ledger(2).finish(VaultMode::CrossVolume)[0].immediate_bytes,
            15 << 30
        );
    }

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
        let res = run_after_preview(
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
        assert_eq!(res.total_moved_items, 1, "{:?}", res.details);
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

        let mut request = ExecutePlanRequest {
            expected_preflight: None,
            plan,
            approval_hash: hash,
            track_mode: VaultMode::SameVolume,
            cross_vault_drive: None,
            cooling_hours: Some(72),
            dry_run: true,
            run_post_health_check: false,
        };
        let run = |request, running: &HashSet<String>| {
            execute_approved_plan_internal::<fn(ExecutionProgress)>(
                request,
                &ReparseGraph::default(),
                Some(&db_path),
                Some(&vault_dir),
                ExecutionChecks {
                    running_procs: Some(running),
                    ..Default::default()
                },
                &AtomicBool::new(false),
                None,
            )
        };
        let preview = run(request.clone(), &HashSet::new()).unwrap();
        assert!(preview.total_moved_items > 0);
        let res = run(request.clone(), &fake_running).unwrap();
        request.dry_run = false;
        request.expected_preflight = preview.preflight_token;
        let error = run(request, &fake_running).unwrap_err();
        assert!(error.contains("changed after the preflight"), "{error}");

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
        let live_res = run_after_preview(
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
        let res = run_after_preview(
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
        let res = run_after_preview(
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

    #[cfg(windows)]
    #[test]
    fn permanent_directory_preserves_late_additions_and_replacements() {
        for change in ["new", "rewrite", "replace", "locked", "cancel", "unchanged"] {
            let root = std::env::temp_dir().join(format!("cd-final-{}", uuid::Uuid::new_v4()));
            let sub = root.join("child");
            std::fs::create_dir_all(&sub).unwrap();
            let original = sub.join("old.bin");
            let new = sub.join("new.docx");
            std::fs::write(&original, b"old").unwrap();
            let cancel = AtomicBool::new(false);
            let mut links = LinkChanges {
                removal: Some(VerifiedRemoval::default()),
                ..Default::default()
            };
            hash_target("test", &root, 3, &cancel, None, Some(&mut links)).unwrap();
            let mut lock = None;
            match change {
                "new" => std::fs::write(&new, b"user").unwrap(),
                "rewrite" => std::fs::write(&original, b"new").unwrap(),
                "replace" => {
                    std::fs::rename(&original, &new).unwrap();
                    std::fs::write(&original, b"old").unwrap();
                }
                "locked" => {
                    use std::os::windows::fs::OpenOptionsExt;
                    lock = Some(
                        std::fs::File::options()
                            .read(true)
                            .share_mode(0)
                            .open(&original)
                            .unwrap(),
                    );
                }
                "cancel" => cancel.store(true, Ordering::Release),
                _ => {}
            }
            let outcome = links.removal.take().unwrap().execute(&cancel);
            drop(lock);
            assert_eq!(
                outcome.root_removed,
                change == "unchanged",
                "{change}: {outcome:?}"
            );
            assert_eq!(outcome.cancelled, change == "cancel");
            let removed = matches!(change, "new" | "unchanged");
            assert_eq!(outcome.processed_bytes, if removed { 3 } else { 0 });
            assert_eq!(original.exists(), !removed);
            if change == "new" {
                assert_eq!(std::fs::read(&new).unwrap(), b"user");
            }
            if root.exists() {
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[cfg(windows)]
    fn run_cache_cleanup(root: &Path, count: u64) -> PlanExecutionResult {
        let cache = root.join("cache");
        let plan = CleanPlan::build(
            "confirm".into(),
            vec![CleanActionItem {
                rule_id: "test.perm_delete".into(),
                path: cache.display().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: count * 8192,
                estimated_files: count,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: vec![],
                required_closed_processes: vec![],
            }],
        );
        let request = ExecutePlanRequest {
            approval_hash: plan.approval_hash.clone(),
            plan,
            track_mode: VaultMode::PermanentDelete,
            cross_vault_drive: None,
            cooling_hours: Some(72),
            dry_run: false,
            expected_preflight: None,
            run_post_health_check: false,
        };
        let cancel = AtomicBool::new(false);
        execute_confirmed_permanent(
            request,
            &ReparseGraph::default(),
            Some(&root.join("test.db")),
            None,
            &cancel,
            None::<fn(ExecutionProgress)>,
        )
        .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn permanent_removes_two_selected_names_without_claiming_an_external_link() {
        let _guard = crate::test_mutation_guard();
        let root = std::env::temp_dir().join(format!("cd-links-{}", uuid::Uuid::new_v4()));
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let original = root.join("keep.bin");
        std::fs::write(&original, [42u8; 8192]).unwrap();
        for name in ["a.bin", "b.bin"] {
            std::fs::hard_link(&original, cache.join(name)).unwrap();
        }
        let result = run_cache_cleanup(&root, 2);
        assert_eq!(std::fs::read(&original).unwrap(), [42u8; 8192]);
        cleandisk_vault::safe_remove_tree_no_follow(&root).unwrap();
        assert_eq!(
            (result.total_moved_items, result.total_changed_items),
            (2, 0)
        );
        assert_eq!(result.total_bytes_processed, 16384);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Local end-to-end cleanup timing on synthetic files"]
    fn cleanup_timing_sample() {
        let _guard = crate::test_mutation_guard();
        for trial in 0..4 {
            let root = std::env::temp_dir().join(format!("cd-timing-{}", uuid::Uuid::new_v4()));
            let cache = root.join("cache");
            std::fs::create_dir_all(&cache).unwrap();
            for i in 0..512 {
                std::fs::write(cache.join(format!("{i}.tmp")), [7u8; 8192]).unwrap();
            }
            let start = Instant::now();
            let result = run_cache_cleanup(&root, 512);
            eprintln!("cleanup sample {trial}: {:?}", start.elapsed());
            assert_eq!(result.total_moved_items, 512);
            assert_eq!(result.total_skipped_items, 0);
            cleandisk_vault::safe_remove_tree_no_follow(&root).unwrap();
        }
    }

    #[test]
    #[cfg(windows)]
    fn confirmed_permanent_skips_drift_in_one_folder_without_another_prompt() {
        let _test_guard = crate::test_mutation_guard();
        let root = std::env::temp_dir().join(format!("cd-confirm-{}", uuid::Uuid::new_v4()));
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        for n in 0..63 {
            std::fs::write(cache.join(format!("{n}.tmp")), b"old").unwrap();
        }
        let plan = CleanPlan::build(
            "confirm".into(),
            vec![CleanActionItem {
                rule_id: "test.perm_delete".into(),
                path: cache.display().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 189,
                estimated_files: 63,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: vec![],
                required_closed_processes: vec![],
            }],
        );
        let request = ExecutePlanRequest {
            approval_hash: plan.approval_hash.clone(),
            plan,
            track_mode: VaultMode::PermanentDelete,
            cross_vault_drive: None,
            cooling_hours: Some(72),
            dry_run: false,
            expected_preflight: None,
            run_post_health_check: false,
        };
        let cancel = AtomicBool::new(false);
        let graph = ReparseGraph::default();
        let db = root.join("test.db");
        let run = |req, callback: &dyn Fn(ExecutionProgress)| {
            execute_confirmed_permanent(req, &graph, Some(&db), None, &cancel, Some(callback))
        };
        let mut bad = request.clone();
        bad.approval_hash.push('x');
        assert!(run(bad, &|_| {}).is_err());
        let cancelled = run(request.clone(), &|p| {
            if p.dry_run && p.phase == "done" {
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap();
        assert!(cancelled.cancelled && cancelled.total_moved_items == 0);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 63);
        cancel.store(false, Ordering::Release);
        let result = run(request.clone(), &|p| {
            if p.dry_run && p.phase == "done" {
                std::fs::write(cache.join("5.tmp"), b"new").unwrap();
                std::fs::remove_file(cache.join("6.tmp")).unwrap();
                std::fs::write(cache.join("added.tmp"), b"new").unwrap();
            }
        })
        .unwrap();
        assert_eq!(result.total_moved_items, 61);
        assert_eq!(result.total_skipped_items, 3);
        assert_eq!(result.total_changed_items, 3);
        assert_eq!(result.total_failed_items, 0);
        assert_eq!(std::fs::read(cache.join("5.tmp")).unwrap(), b"new");
        assert_eq!(std::fs::read(cache.join("added.tmp")).unwrap(), b"new");
        let none = run(request, &|p| {
            if p.dry_run && p.phase == "done" {
                std::fs::write(cache.join("5.tmp"), b"changed").unwrap();
                std::fs::write(cache.join("added.tmp"), b"changed").unwrap();
            }
        })
        .unwrap();
        assert_eq!((none.total_moved_items, none.total_skipped_items), (0, 2));
        cleandisk_vault::safe_remove_tree_no_follow(&root).unwrap();
    }

    #[test]
    fn permanent_delete_identifies_changed_paths_and_requires_new_subset_approval() {
        let _test_guard = crate::test_mutation_guard();
        let root = std::env::temp_dir().join(format!("cd-retry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let mut actions = Vec::new();
        for index in 0..63 {
            let file = root.join(format!("cache-{index}.tmp"));
            std::fs::write(&file, b"old").unwrap();
            actions.push(CleanActionItem {
                rule_id: "test.perm_delete".into(),
                path: file.display().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 3,
                estimated_files: 1,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            });
        }
        let graph = ReparseGraph::default();
        let run = |plan: &CleanPlan, token: Option<String>| {
            execute_approved_plan(
                ExecutePlanRequest {
                    dry_run: token.is_none(),
                    expected_preflight: token,
                    approval_hash: plan.approval_hash.clone(),
                    plan: plan.clone(),
                    track_mode: VaultMode::PermanentDelete,
                    cross_vault_drive: None,
                    cooling_hours: Some(72),
                    run_post_health_check: false,
                },
                &graph,
                Some(&root.join("state.db")),
                Some(&root.join("vault")),
            )
        };
        let plan = CleanPlan::build("batch".into(), actions.clone());
        let token = run(&plan, None).unwrap().preflight_token;
        let changed = actions.remove(37).path;
        std::fs::write(&changed, b"new").unwrap();
        let error = run(&plan, token.clone()).unwrap_err();
        let paths: BTreeMap<String, String> =
            serde_json::from_str(error.split_once("CLEANDISK_PATHS:").unwrap().1).unwrap();
        assert_eq!(paths, BTreeMap::from([(changed.clone(), "changed".into())]));
        let retry = CleanPlan::build("batch".into(), actions.clone());
        assert!(run(&retry, token).is_err());
        assert!(actions.iter().all(|a| Path::new(&a.path).exists()));
        let checked = run(&retry, None).unwrap();
        assert_eq!(checked.total_moved_items, 62);
        let result = run(&retry, checked.preflight_token).unwrap();
        assert_eq!(result.total_moved_items, 62);
        assert!(actions.iter().all(|a| !Path::new(&a.path).exists()));
        assert_eq!(std::fs::read(changed).unwrap(), b"new");
        cleandisk_vault::safe_remove_tree_no_follow(&root).unwrap();
    }

    #[test]
    fn permanent_delete_requires_matching_preflight_and_removes_plain_targets_safely() {
        let _test_guard = crate::test_mutation_guard();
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

        let mut request = ExecutePlanRequest {
            expected_preflight: None,
            plan,
            approval_hash: hash,
            track_mode: VaultMode::PermanentDelete,
            cross_vault_drive: None,
            cooling_hours: Some(0),
            dry_run: false,
            run_post_health_check: false,
        };
        for missing_or_stale in [None, Some("1.expired".into())] {
            request.expected_preflight = missing_or_stale;
            let error =
                execute_approved_plan(request.clone(), &graph, Some(&db_path), Some(&vault_dir))
                    .unwrap_err();
            assert!(error.contains("preflight"), "{error}");
            assert!(diag_log.exists() && other_tmp.exists());
        }
        request.expected_preflight = dry.preflight_token;
        let res = execute_approved_plan(request, &graph, Some(&db_path), Some(&vault_dir)).unwrap();
        assert_eq!(res.total_moved_items, 2);
        assert_eq!(res.total_bytes_processed, 1536);
        assert_eq!(res.total_skipped_items, 0);
        assert!(!diag_log.exists() && !other_tmp.exists());

        let _ = cleandisk_vault::safe_remove_tree_no_follow(&base);
    }

    #[test]
    fn cancellation_stops_execution_cleanly_without_deleting_remaining_files() {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-cancel-exec-{}", uuid::Uuid::new_v4()));
        let cache_dir = base.join("cache");
        let db_path = base.join("state.db");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let f1 = cache_dir.join("a.bin");
        let f2 = cache_dir.join("b.bin");
        std::fs::write(&f1, vec![1u8; 4096]).unwrap();
        std::fs::write(&f2, vec![2u8; 4096]).unwrap();

        let plan = CleanPlan::build(
            "TEST-CANCEL".into(),
            vec![CleanActionItem {
                rule_id: "test-cancel".into(),
                path: cache_dir.to_string_lossy().to_string(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 8192,
                estimated_files: 2,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            }],
        );
        let cancel = AtomicBool::new(true);
        let res = execute_approved_plan_with_cancel_and_progress::<fn(ExecutionProgress)>(
            ExecutePlanRequest {
                expected_preflight: None,
                approval_hash: plan.approval_hash.clone(),
                plan,
                track_mode: VaultMode::PermanentDelete,
                cross_vault_drive: None,
                cooling_hours: Some(0),
                dry_run: false,
                run_post_health_check: false,
            },
            &ReparseGraph::default(),
            Some(&db_path),
            None,
            &cancel,
            None,
        )
        .unwrap();

        assert!(res.cancelled);
        assert_eq!(res.total_moved_items, 0);
        assert!(f1.exists() && f2.exists());
        let _ = cleandisk_vault::safe_remove_tree_no_follow(&base);
    }
}
