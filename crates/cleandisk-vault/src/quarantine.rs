use crate::db::{
    VaultError, VaultItem, VaultMode, VaultResult, VaultSession, VaultStatus, VaultStore,
};
use chrono::Utc;
use cleandisk_core::reparse::has_plain_cleanup_ancestry;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const COPY_HASH_BUF_SIZE: usize = 256 * 1024;
const SAME_VOLUME_TX_BATCH: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarantineReport {
    pub session_id: String,
    pub mode: VaultMode,
    pub moved_items: usize,
    pub skipped_items: usize,
    /// Subsets of skipped_items, kept separately for older consumers.
    #[serde(default)]
    pub failed_items: usize,
    #[serde(default)]
    pub unverified_items: usize,
    pub moved_bytes: u64,
    pub vault_root: String,
    pub skipped_reasons: Vec<String>,
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RemoveTreeOutcome {
    pub deleted_files: usize,
    /// Allocation attributed to successfully removed last links.
    pub deleted_bytes: u64,
    /// Logical lengths of the directory entries actually removed.
    pub processed_bytes: u64,
    pub skipped_files: usize,
    pub root_removed: bool,
    pub cancelled: bool,
    pub first_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackReport {
    pub session_id: String,
    pub restored_items: usize,
    pub failed_items: usize,
    #[serde(default)]
    pub alternate_path: Option<String>,
    pub errors: Vec<String>,
}

fn extract_drive_root(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().strip_prefix(r"\\?\").unwrap_or(raw.trim());
    let b = trimmed.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(format!("{}:\\", (b[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

fn resolve_item_session_root(
    mode: VaultMode,
    vault_base_dir: &Path,
    session_id: &str,
    orig: &Path,
) -> PathBuf {
    if mode == VaultMode::SameVolume {
        if let (Some(item_drv), Some(base_drv)) =
            (extract_drive_root(orig), extract_drive_root(vault_base_dir))
        {
            if !item_drv.eq_ignore_ascii_case(&base_drv) {
                return PathBuf::from(item_drv)
                    .join(".CleanDiskVault")
                    .join(session_id);
            }
        }
    }
    vault_base_dir.join(session_id)
}

fn collect_session_vault_roots(session: &VaultSession, items: &[VaultItem]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if !p.is_absolute()
            || !p.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .eq_ignore_ascii_case(&session.session_id)
            })
        {
            return;
        }
        let key = p
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            roots.push(p);
        }
    };

    if !session.vault_root.trim().is_empty() {
        push(PathBuf::from(&session.vault_root));
    }
    for item in items {
        let vp = Path::new(&item.vault_path);
        for anc in vp.ancestors() {
            if anc.file_name().is_some_and(|n| {
                n.to_string_lossy()
                    .eq_ignore_ascii_case(&session.session_id)
            }) {
                push(anc.to_path_buf());
                break;
            }
        }
    }
    roots
}

fn item_root<'a>(path: &Path, roots: &'a [PathBuf]) -> Option<&'a PathBuf> {
    roots
        .iter()
        .find(|root| path != *root && path.starts_with(root))
}

// Never recursively delete a batch root. It may contain untracked files, or
// other applications may have recreated a previously restored name.
fn prune_empty_parents(roots: &[PathBuf], items: &[VaultItem]) {
    let mut dirs = std::collections::BTreeSet::new();
    for item in items {
        let path = Path::new(&item.vault_path);
        if let Some(root) = item_root(path, roots) {
            dirs.extend(path.ancestors().skip(1).take_while(|p| p.starts_with(root)));
        }
    }
    for dir in dirs.into_iter().rev() {
        if has_plain_cleanup_ancestry(dir) {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Moves items into a Quarantine Vault using either:
/// - `VaultMode::SameVolume`: O(1) atomic `MoveFileExW` / `rename` (zero copy, instant),
///   dynamically bucketing mixed-drive items into `<ItemDrive>:\.CleanDiskVault\<session_id>\...`
///   to avoid cross-volume `EXDEV` rename errors.
/// - `VaultMode::CrossVolume`: streams files to another drive (e.g. D:), verifies count & BLAKE3 hash,
///   then deletes source via `safe_remove_tree_no_follow` — immediately freeing C: space while keeping 100% rollback!
pub fn quarantine_paths_with_mode(
    store: &VaultStore,
    session_id: &str,
    plan_hash: &str,
    mode: VaultMode,
    vault_base_dir: &Path,
    cooling_hours: i64,
    targets: &[(String, PathBuf, u64)],
) -> VaultResult<QuarantineReport> {
    let never = AtomicBool::new(false);
    quarantine_paths_with_mode_cancelable::<fn(usize, usize, u64, &str)>(
        store,
        session_id,
        plan_hash,
        mode,
        vault_base_dir,
        cooling_hours,
        targets,
        &never,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn quarantine_paths_with_mode_cancelable<F>(
    store: &VaultStore,
    session_id: &str,
    plan_hash: &str,
    mode: VaultMode,
    vault_base_dir: &Path,
    cooling_hours: i64,
    targets: &[(String, PathBuf, u64)],
    cancel: &AtomicBool,
    mut on_progress: Option<F>,
) -> VaultResult<QuarantineReport>
where
    F: FnMut(usize, usize, u64, &str),
{
    if store.is_rebuilt_recovery_index()? {
        return Err(VaultError::Io {
            path: vault_base_dir.display().to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "A rebuilt index only supports restoration",
            ),
        });
    }
    if !safe_identifier(session_id) {
        return Err(VaultError::Io {
            path: vault_base_dir.display().to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Invalid quarantine identifier",
            ),
        });
    }
    let primary_session_root = targets
        .first()
        .map(|(_, orig, _)| resolve_item_session_root(mode, vault_base_dir, session_id, orig))
        .unwrap_or_else(|| vault_base_dir.join(session_id));

    ensure_plain_directory(&primary_session_root).map_err(|source| VaultError::Io {
        path: primary_session_root.to_string_lossy().to_string(),
        source,
    })?;

    store.create_session(
        session_id,
        plan_hash,
        mode,
        &primary_session_root.to_string_lossy(),
        cooling_hours,
    )?;

    let mut moved_items = 0usize;
    let mut skipped_items = 0usize;
    let mut failed_items = 0usize;
    let mut unverified_items = 0usize;
    let mut moved_bytes = 0u64;
    let mut processed_targets = 0usize;
    let mut cancelled = false;
    let mut skipped_reasons = Vec::new();
    let mut created_roots: HashSet<String> = HashSet::new();
    let mut verified_src_parents: HashSet<String> = HashSet::new();
    let mut verified_dst_parents: HashSet<String> = HashSet::new();
    created_roots.insert(primary_session_root.to_string_lossy().to_ascii_lowercase());

    // Fast path for SameVolume: batch SQLite transactions + cache verified ancestors + parallel rename
    if mode == VaultMode::SameVolume {
        struct PreparedMove {
            rule_id: String,
            orig: PathBuf,
            dest: PathBuf,
            is_dir: bool,
            size_bytes: u64,
        }

        for chunk in targets.chunks(SAME_VOLUME_TX_BATCH) {
            if cancel.load(Ordering::Acquire) {
                cancelled = true;
                break;
            }
            let mut prepared: Vec<PreparedMove> = Vec::with_capacity(chunk.len());
            for (rule_id, orig, size_bytes) in chunk {
                if cancel.load(Ordering::Acquire) {
                    cancelled = true;
                    break;
                }
                processed_targets += 1;
                let Ok(meta) = std::fs::symlink_metadata(orig) else {
                    skipped_items += 1;
                    skipped_reasons.push(format!("Absent: {}", orig.display()));
                    continue;
                };
                if cleandisk_core::reparse::is_cleanup_reparse(&meta) {
                    skipped_items += 1;
                    skipped_reasons
                        .push(format!("Skipped ReparsePoint/Symlink: {}", orig.display()));
                    continue;
                }
                // Check parent ancestry once per unique source parent folder
                let parent_ok = match orig.parent() {
                    Some(parent) => {
                        let pkey = parent.to_string_lossy().to_ascii_lowercase();
                        if verified_src_parents.contains(&pkey) {
                            true
                        } else if has_plain_cleanup_ancestry(parent) {
                            verified_src_parents.insert(pkey);
                            true
                        } else {
                            false
                        }
                    }
                    None => has_plain_cleanup_ancestry(orig),
                };
                if !parent_ok {
                    skipped_items += 1;
                    skipped_reasons
                        .push(format!("Skipped ReparsePoint/Symlink: {}", orig.display()));
                    continue;
                }

                let item_session_root =
                    resolve_item_session_root(mode, vault_base_dir, session_id, orig);
                let root_key = item_session_root.to_string_lossy().to_ascii_lowercase();
                if !created_roots.contains(&root_key) {
                    if let Err(e) = ensure_plain_directory(&item_session_root) {
                        failed_items += 1;
                        skipped_items += 1;
                        skipped_reasons.push(format!(
                            "Mkdir failed for vault root {}: {e}",
                            item_session_root.display()
                        ));
                        continue;
                    }
                    created_roots.insert(root_key);
                }

                let rel_path = make_unique_vault_rel(orig);
                let bucket = if safe_identifier(rule_id) {
                    rule_id.clone()
                } else {
                    format!("rule-{}", blake3::hash(rule_id.as_bytes()).to_hex())
                };
                let dest = item_session_root.join(bucket).join(rel_path);
                if let Some(parent) = dest.parent() {
                    let dp_key = parent.to_string_lossy().to_ascii_lowercase();
                    if !verified_dst_parents.contains(&dp_key) {
                        if let Err(e) = ensure_plain_directory(parent) {
                            failed_items += 1;
                            skipped_items += 1;
                            skipped_reasons
                                .push(format!("Mkdir failed for {}: {e}", orig.display()));
                            continue;
                        }
                        verified_dst_parents.insert(dp_key);
                    }
                }

                prepared.push(PreparedMove {
                    rule_id: rule_id.clone(),
                    orig: orig.clone(),
                    dest,
                    is_dir: meta.is_dir(),
                    size_bytes: if meta.is_file() {
                        meta.len()
                    } else {
                        *size_bytes
                    },
                });
            }

            if prepared.is_empty() {
                if cancelled {
                    break;
                }
                continue;
            }

            let last_path = prepared
                .last()
                .map(|m| m.orig.to_string_lossy().into_owned())
                .unwrap_or_default();

            let stage_rows: Vec<(String, String, String, bool, u64)> = prepared
                .iter()
                .map(|m| {
                    (
                        m.rule_id.clone(),
                        m.orig.to_string_lossy().into_owned(),
                        m.dest.to_string_lossy().into_owned(),
                        m.is_dir,
                        m.size_bytes,
                    )
                })
                .collect();
            let item_ids = store.stage_items_batch(session_id, &stage_rows)?;

            struct BatchRenameOutcome {
                id: i64,
                size_bytes: u64,
                error: Option<(String, bool)>,
            }
            let do_rename =
                |m: &PreparedMove, id: i64| match if !has_plain_cleanup_ancestry(&m.orig)
                    || !m.dest.parent().is_some_and(has_plain_cleanup_ancestry)
                {
                    Err(std::io::Error::other("Transfer path changed"))
                } else {
                    rename_without_replace(&m.orig, &m.dest)
                } {
                    Ok(()) => BatchRenameOutcome {
                        id,
                        size_bytes: m.size_bytes,
                        error: None,
                    },
                    Err(e) => {
                        let mark_failed =
                            path_is_absent(&m.dest) && m.orig.try_exists().unwrap_or(false);
                        BatchRenameOutcome {
                            id,
                            size_bytes: m.size_bytes,
                            error: Some((
                                format!("Skipped {}: {e}", m.orig.display()),
                                mark_failed,
                            )),
                        }
                    }
                };
            let results: Vec<BatchRenameOutcome> = if prepared.len() > 16 {
                prepared
                    .par_iter()
                    .zip(item_ids.par_iter())
                    .map(|(m, &id)| do_rename(m, id))
                    .collect()
            } else {
                prepared
                    .iter()
                    .zip(item_ids.iter())
                    .map(|(m, &id)| do_rename(m, id))
                    .collect()
            };

            let mut completed_ids = Vec::with_capacity(results.len());
            let mut failed_ids = Vec::new();
            for outcome in results {
                match outcome.error {
                    None => {
                        completed_ids.push((outcome.id, outcome.size_bytes));
                        moved_items += 1;
                        moved_bytes += outcome.size_bytes;
                    }
                    Some((reason, mark_failed)) => {
                        if mark_failed {
                            failed_ids.push(outcome.id);
                            failed_items += 1;
                        } else {
                            unverified_items += 1;
                        }
                        skipped_items += 1;
                        skipped_reasons.push(reason);
                    }
                }
            }
            store.complete_items_batch(session_id, &completed_ids, &failed_ids)?;
            if let Some(ref mut cb) = on_progress {
                cb(processed_targets, moved_items, moved_bytes, &last_path);
            }
            if cancelled {
                break;
            }
        }

        if let Err(err) = crate::recovery_index::save_recovery_manifest(store, session_id) {
            skipped_reasons.push(format!("Recovery manifest could not be saved: {err}"));
        }
        return Ok(QuarantineReport {
            session_id: session_id.to_string(),
            mode,
            moved_items,
            skipped_items,
            failed_items,
            unverified_items,
            moved_bytes,
            vault_root: primary_session_root.to_string_lossy().to_string(),
            skipped_reasons,
            cancelled,
        });
    }

    for (rule_id, orig, size_bytes) in targets {
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }
        processed_targets += 1;
        let orig_display = orig.to_string_lossy().into_owned();
        if let Some(ref mut cb) = on_progress {
            cb(
                processed_targets.saturating_sub(1),
                moved_items,
                moved_bytes,
                &orig_display,
            );
        }
        let Ok(meta) = std::fs::symlink_metadata(orig) else {
            skipped_items += 1;
            skipped_reasons.push(format!("Absent: {}", orig.display()));
            continue;
        };
        if !has_plain_cleanup_ancestry(orig) {
            skipped_items += 1;
            skipped_reasons.push(format!("Skipped ReparsePoint/Symlink: {}", orig.display()));
            continue;
        }

        let item_session_root = resolve_item_session_root(mode, vault_base_dir, session_id, orig);
        let root_key = item_session_root.to_string_lossy().to_ascii_lowercase();
        if !created_roots.contains(&root_key) {
            if let Err(e) = ensure_plain_directory(&item_session_root) {
                failed_items += 1;
                skipped_items += 1;
                skipped_reasons.push(format!(
                    "Mkdir failed for vault root {}: {e}",
                    item_session_root.display()
                ));
                continue;
            }
            created_roots.insert(root_key);
        }

        let rel_path = make_unique_vault_rel(orig);
        // Diagnostic rule IDs can contain colons. Keep the original ID in the journal.
        let bucket = if safe_identifier(rule_id) {
            rule_id.clone()
        } else {
            format!("rule-{}", blake3::hash(rule_id.as_bytes()).to_hex())
        };
        let dest = item_session_root.join(bucket).join(rel_path);
        if let Some(parent) = dest.parent() {
            if let Err(e) = ensure_plain_directory(parent) {
                failed_items += 1;
                skipped_items += 1;
                skipped_reasons.push(format!("Mkdir failed for {}: {e}", orig.display()));
                continue;
            }
        }

        let item_id = store.stage_item(
            session_id,
            rule_id,
            &orig_display,
            &dest.to_string_lossy(),
            meta.is_dir(),
            *size_bytes,
        )?;
        let move_res = match mode {
            VaultMode::SameVolume => rename_without_replace(orig, &dest)
                .map(|()| *size_bytes)
                .map_err(|e| e.to_string()),
            VaultMode::CrossVolume => copy_verify_and_remove_source(orig, &dest, cancel, |bytes| {
                store
                    .mark_item_verified(item_id, bytes)
                    .map_err(|error| error.to_string())
            }),
            VaultMode::RecycleBin => {
                Err("Use send_to_recycle_bin_checked for RecycleBin track".into())
            }
            VaultMode::PermanentDelete => {
                Err("Use direct permanent deletion path for PermanentDelete track".into())
            }
        };

        match move_res {
            Ok(actual_bytes) => {
                let recorded = actual_bytes;
                store.complete_item(item_id, recorded)?;
                moved_items += 1;
                moved_bytes += recorded;
            }
            Err(reason) => {
                if cancel.load(Ordering::Acquire) {
                    // A verified batch may already contain the only remaining copy.
                    // Only the transfer itself may clean up before the commit point.
                    if path_is_absent(&dest) && orig.try_exists().unwrap_or(false) {
                        store.set_item_status(item_id, "move_failed")?;
                    } else {
                        skipped_items += 1;
                        unverified_items += 1;
                    }
                    cancelled = true;
                    break;
                }
                if path_is_absent(&dest) && orig.try_exists().unwrap_or(false) {
                    store.set_item_status(item_id, "move_failed")?;
                    failed_items += 1;
                } else {
                    unverified_items += 1;
                }
                skipped_items += 1;
                skipped_reasons.push(format!("Skipped {}: {reason}", orig.display()));
            }
        }
        if let Some(ref mut cb) = on_progress {
            cb(processed_targets, moved_items, moved_bytes, &orig_display);
        }
    }

    if let Err(err) = crate::recovery_index::save_recovery_manifest(store, session_id) {
        skipped_reasons.push(format!("Recovery manifest could not be saved: {err}"));
    }
    Ok(QuarantineReport {
        session_id: session_id.to_string(),
        mode,
        moved_items,
        skipped_items,
        failed_items,
        unverified_items,
        moved_bytes,
        vault_root: primary_session_root.to_string_lossy().to_string(),
        skipped_reasons,
        cancelled,
    })
}

fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn ensure_plain_directory(path: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if !meta.is_dir() || !has_plain_cleanup_ancestry(ancestor) {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "Vault path is not a plain directory",
                    ));
                }
                break;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    std::fs::create_dir_all(path)?;
    if !has_plain_cleanup_ancestry(path) {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "Vault path contains a link or reparse point",
        ));
    }
    Ok(())
}

fn path_is_absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn reconcile_session(store: &VaultStore, session: &VaultSession) -> VaultResult<()> {
    for item in store.get_items(&session.session_id)? {
        // A same-volume rename is atomic. A cross-volume move must have a durable
        // verification record before an absent source can imply a complete transfer.
        let can_recover = item.item_status == "verified"
            || (session.mode == VaultMode::SameVolume && item.item_status == "moving");
        if !can_recover || !path_is_absent(Path::new(&item.orig_path)) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&item.vault_path) else {
            continue;
        };
        if has_plain_cleanup_ancestry(Path::new(&item.vault_path))
            && meta.is_dir() == item.is_dir
            && (item.is_dir || meta.len() == item.size_bytes)
        {
            store.complete_item(item.id, item.size_bytes)?;
        }
    }
    Ok(())
}

pub fn reconcile_interrupted_moves(store: &VaultStore) -> VaultResult<()> {
    for id in store.interrupted_sessions()? {
        reconcile_session(store, &store.get_session(&id)?)?;
    }
    Ok(())
}

/// Restores all quarantined items in reverse order back to their exact original paths.
pub fn rollback_session(store: &VaultStore, session_id: &str) -> VaultResult<RollbackReport> {
    rollback_session_items(store, session_id, None)
}

/// Restores either the full session (`item_ids == None`) or a specific subset of quarantined items.
/// Handles BOTH same-volume atomic rename AND cross-volume verified copy-back!
pub fn rollback_session_items(
    store: &VaultStore,
    session_id: &str,
    item_ids: Option<&[i64]>,
) -> VaultResult<RollbackReport> {
    rollback_items(store, session_id, item_ids, false)
}

/// Restore a single item under a unique sibling name, leaving the current file in place.
pub fn rollback_item_as_copy(
    store: &VaultStore,
    session_id: &str,
    item_id: i64,
) -> VaultResult<RollbackReport> {
    rollback_items(store, session_id, Some(&[item_id]), true)
}

fn rollback_items(
    store: &VaultStore,
    session_id: &str,
    item_ids: Option<&[i64]>,
    alternate_name: bool,
) -> VaultResult<RollbackReport> {
    let session = store.get_session(session_id)?;
    if session.status != VaultStatus::Active {
        return Err(VaultError::InvalidState {
            session_id: session_id.to_string(),
            from: session.status,
            to: VaultStatus::RolledBack,
        });
    }
    reconcile_session(store, &session)?;
    let rebuilt_index = store.is_rebuilt_recovery_index()?;

    let filter_set: Option<HashSet<i64>> = item_ids.map(|ids| ids.iter().copied().collect());
    let items = store.get_items(session_id)?;
    let vault_roots = collect_session_vault_roots(&session, &items);
    let check_archive = crate::recovery_index::archive_check(store, session_id, false)?;
    let mut restored = 0usize;
    let mut failed = 0usize;
    let mut remaining_quarantined = 0usize;
    let mut errors = Vec::new();
    let mut alternate_path = None;

    for item in &items {
        if matches!(item.item_status.as_str(), "moving" | "verified") {
            remaining_quarantined += 1;
            if filter_set.as_ref().is_none_or(|set| set.contains(&item.id)) {
                failed += 1;
                errors.push(format!(
                    "Interrupted transfer needs review: {} → {}",
                    item.orig_path, item.vault_path
                ));
            }
            continue;
        }
        if item.item_status != "quarantined" {
            continue;
        }
        if let Some(ref set) = filter_set {
            if !set.contains(&item.id) {
                remaining_quarantined += 1;
                continue;
            }
        }

        let src = PathBuf::from(&item.vault_path);
        let mut dst = PathBuf::from(&item.orig_path);
        if alternate_name {
            let mut name = dst.file_stem().unwrap_or_default().to_os_string();
            name.push(format!(".restored-{}", item.id));
            if let Some(ext) = dst.extension() {
                name.push(".");
                name.push(ext);
            }
            dst.set_file_name(name);
        }

        if !has_plain_cleanup_ancestry(&src) {
            failed += 1;
            remaining_quarantined += 1;
            errors.push(format!("Vault file missing: {}", item.vault_path));
            continue;
        }
        if item_root(&src, &vault_roots).is_none()
            || !check_archive(item, true)
            || (rebuilt_index && !crate::recovery_index::verify_rebuilt_item(store, item)?)
        {
            failed += 1;
            remaining_quarantined += 1;
            errors.push(format!(
                "Archived item changed or volume unavailable: {}",
                item.vault_path
            ));
            continue;
        }
        if !path_is_absent(&dst) {
            failed += 1;
            remaining_quarantined += 1;
            errors.push(format!(
                "Original path already recreated, skipping to avoid overwrite: {}",
                dst.display()
            ));
            continue;
        }
        let restore_res = (|| {
            let parent = dst
                .parent()
                .ok_or("Missing restore destination directory")?;
            ensure_plain_directory(parent).map_err(|err| err.to_string())?;
            match rename_without_replace(&src, &dst) {
                Ok(()) => Ok(()),
                Err(err) if is_cross_device(&err) && session.mode == VaultMode::CrossVolume => {
                    let drive = cleandisk_core::volume::normalize_drive_root(&item.orig_path)
                        .and_then(|root| cleandisk_core::probe_volume_info(&root))
                        .ok_or("无法确认原盘可用空间，隔离副本已保留")?;
                    check_restore_space(drive.free_bytes, item.size_bytes)?;
                    copy_verify_and_remove_source(&src, &dst, &AtomicBool::new(false), |_| Ok(()))
                        .map(|_| ())
                }
                Err(err) => Err(err.to_string()),
            }
        })();

        match restore_res {
            Ok(()) => {
                store.set_item_status(item.id, "restored")?;
                restored += 1;
                if alternate_name {
                    alternate_path = Some(dst.to_string_lossy().into_owned());
                }
            }
            Err(e) => {
                failed += 1;
                remaining_quarantined += 1;
                errors.push(format!("Failed to restore {}: {e}", item.orig_path));
            }
        }
    }

    if failed == 0 && remaining_quarantined == 0 {
        store.set_session_status(session_id, VaultStatus::RolledBack)?;
        if !rebuilt_index {
            prune_empty_parents(&vault_roots, &items);
        }
    }
    if let Err(err) = crate::recovery_index::save_recovery_manifest(store, session_id) {
        errors.push(format!("Recovery manifest could not be updated: {err}"));
    }

    Ok(RollbackReport {
        session_id: session_id.to_string(),
        restored_items: restored,
        failed_items: failed,
        alternate_path,
        errors,
    })
}

#[cfg(windows)]
fn rename_without_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::MoveFileExW;
    use windows::Win32::Storage::FileSystem::MOVE_FILE_FLAGS;
    let source = src.canonicalize()?;
    let destination = dst
        .parent()
        .ok_or(std::io::ErrorKind::InvalidInput)?
        .canonicalize()?
        .join(dst.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
    unsafe {
        MoveFileExW(
            &HSTRING::from(source.as_os_str()),
            &HSTRING::from(destination.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|err| std::io::Error::from_raw_os_error(err.code().0 & 0xffff))
}

#[cfg(not(windows))]
fn rename_without_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !path_is_absent(dst) {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(src, dst)
}

fn is_cross_device(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::CrossesDevices
}

/// Permanently deletes a session's vault directory AFTER the 72-hour cooling lock expires.
fn check_restore_space(free: u64, required: u64) -> Result<(), String> {
    if free < required {
        return Err("原盘空间不足，隔离副本已保留。请腾出空间后重试。".into());
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct PurgeReceipt {
    pub purged_bytes: u64,
    pub volume_space: Vec<VolumeObservation>,
}

#[derive(Debug, Serialize)]
pub struct VolumeObservation {
    pub root: String,
    pub before: Option<u64>,
    pub after: Option<u64>,
}

pub fn purge_session(
    store: &VaultStore,
    session_id: &str,
    force_override_cooling: bool,
) -> VaultResult<PurgeReceipt> {
    if store.is_rebuilt_recovery_index()? {
        return Err(VaultError::Io {
            path: session_id.into(),
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "A rebuilt index only supports restoration",
            ),
        });
    }
    let session = store.get_session(session_id)?;
    if session.status != VaultStatus::Active && session.status != VaultStatus::Purging {
        return Err(VaultError::InvalidState {
            session_id: session_id.to_string(),
            from: session.status,
            to: VaultStatus::Purged,
        });
    }

    let now = Utc::now();
    if !force_override_cooling && now < session.cooling_until {
        return Err(VaultError::CoolingLocked {
            session_id: session_id.to_string(),
            cooling_until: session.cooling_until.to_rfc3339(),
        });
    }

    reconcile_session(store, &session)?;
    let items = store.get_items(session_id)?;
    if items
        .iter()
        .any(|item| matches!(item.item_status.as_str(), "moving" | "verified"))
    {
        return Err(VaultError::Io {
            path: session.vault_root,
            source: std::io::Error::other("Review interrupted transfers before purging this batch"),
        });
    }
    let vault_roots = collect_session_vault_roots(&session, &items);
    #[cfg(windows)]
    for root in &vault_roots {
        if let Some(drive) = extract_drive_root(root) {
            if !Path::new(&drive).is_dir() {
                return Err(VaultError::Io {
                    path: drive,
                    source: std::io::Error::other(
                        "Vault drive is unavailable; reconnect it before purging",
                    ),
                });
            }
        }
    }
    let check_archive = crate::recovery_index::archive_check(
        store,
        session_id,
        session.status == VaultStatus::Purging,
    )?;
    let mut targets = Vec::new();
    for item in items
        .iter()
        .filter(|item| item.item_status == "quarantined")
    {
        let path = Path::new(&item.vault_path);
        if item_root(path, &vault_roots).is_none() || !safe_identifier(session_id) {
            return Err(VaultError::Io {
                path: item.vault_path.clone(),
                source: std::io::Error::other("Invalid quarantine path"),
            });
        }
        if session.status == VaultStatus::Purging && path_is_absent(path) {
            continue;
        }
        if !has_plain_cleanup_ancestry(path)
            || !check_archive(item, false)
            || !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() == item.is_dir)
        {
            return Err(VaultError::Io {
                path: item.vault_path.clone(),
                source: std::io::Error::other("Quarantine item changed or unavailable"),
            });
        }
        targets.push(item);
    }
    let mut purged_bytes = 0u64;
    store.set_session_status(session_id, VaultStatus::Purging)?;
    let samples: Vec<_> = targets
        .iter()
        .filter_map(|item| cleandisk_core::volume::normalize_drive_root(&item.vault_path))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|root| {
            let sample = cleandisk_core::volume::sample_space(&root);
            (root, sample)
        })
        .collect();
    for item in targets {
        let path = Path::new(&item.vault_path);
        if !has_plain_cleanup_ancestry(path) || !check_archive(item, false) {
            return Err(VaultError::Io {
                path: item.vault_path.clone(),
                source: std::io::Error::other("Quarantine item changed during purge"),
            });
        }
        if item.is_dir {
            safe_remove_tree_no_follow(path)?;
        } else {
            let remove = || -> Result<(), String> {
                let file = CheckedFile::open(path)?;
                if !check_archive(item, false) {
                    return Err("Archived file was replaced".into());
                }
                file.remove()
            };
            remove().map_err(|reason| VaultError::Io {
                path: item.vault_path.clone(),
                source: std::io::Error::other(reason),
            })?;
        }
        purged_bytes = purged_bytes.saturating_add(item.size_bytes);
    }
    prune_empty_parents(&vault_roots, &items);
    let volume_space = samples
        .into_iter()
        .map(|(root, before)| {
            let after = cleandisk_core::volume::sample_space(&root)
                .filter(|v| before.as_ref().is_some_and(|b| b.id == v.id));
            VolumeObservation {
                root,
                before: before.map(|v| v.available),
                after: after.map(|v| v.available),
            }
        })
        .collect();
    store.set_session_status(session_id, VaultStatus::Purged)?;
    let _ = crate::recovery_index::save_recovery_manifest(store, session_id);
    Ok(PurgeReceipt {
        purged_bytes,
        volume_space,
    })
}

/// Copies a file or directory tree without following symlinks/junctions, verifies every file's
/// BLAKE3 digest between source and destination, and ONLY THEN removes the source tree.
/// Uses single-pass streaming copy+hash (256 KiB buffer) and parallel verification to cut disk I/O.
fn copy_verify_and_remove_source(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    verified: impl FnOnce(u64) -> Result<(), String>,
) -> Result<u64, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled by user".into());
    }
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if cleandisk_core::reparse::is_cleanup_reparse(&meta) {
        return Err("Refusing to cross-volume copy a reparse point/symlink".into());
    }
    if meta.is_dir() {
        ensure_supported_cross_volume_entry(src, &meta)?;
    }

    if meta.is_file() {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let evidence = copy_and_verify_single_file(src, dst, cancel)?;
        if cancel.load(Ordering::Acquire) {
            evidence.discard(dst);
            return Err("Cancelled by user".into());
        }
        verified(evidence.bytes)?;
        finish_transfer(src, dst, &evidence, cancel)?;
        return Ok(evidence.bytes);
    }

    // Collect directory structure & files first (no reparse points allowed)
    std::fs::create_dir(dst).map_err(|e| e.to_string())?;
    let mut file_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut source_dirs = Vec::new();
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((cur_s, cur_d)) = stack.pop() {
        if cancel.load(Ordering::Acquire) {
            // No files have been copied yet. Remove only empty directories.
            for directory in source_dirs.iter().rev() {
                if let Ok(relative) = Path::new(directory).strip_prefix(src) {
                    let _ = std::fs::remove_dir(dst.join(relative));
                }
            }
            return Err("Cancelled by user".into());
        }
        if cur_d != dst {
            std::fs::create_dir(&cur_d).map_err(|e| e.to_string())?;
        }
        let rd = std::fs::read_dir(&cur_s).map_err(|e| e.to_string())?;
        source_dirs.push(cur_s);
        for entry in rd {
            let entry = entry.map_err(|e| e.to_string())?;
            let sp = entry.path();
            let dp = cur_d.join(entry.file_name());
            let md = std::fs::symlink_metadata(&sp).map_err(|e| e.to_string())?;
            if cleandisk_core::reparse::is_cleanup_reparse(&md) {
                return Err(format!(
                    "Aborted cross-volume move: nested reparse point found at {}",
                    sp.display()
                ));
            }
            if md.is_dir() {
                ensure_supported_cross_volume_entry(&sp, &md)?;
                stack.push((sp, dp));
            } else if md.is_file() {
                file_pairs.push((sp, dp));
            } else {
                return Err(format!("Unsupported entry: {}", sp.display()));
            }
        }
    }

    // Only remove our own verified copies on cancellation, never a whole
    // tree that may have received new files while a transfer was in flight.
    let failed = AtomicBool::new(false);
    let copy = |(src, dst): &(PathBuf, PathBuf)| {
        if failed.load(Ordering::Acquire) {
            return Err("Batch interrupted".into());
        }
        copy_and_verify_single_file(src, dst, cancel)
            .inspect_err(|_| failed.store(true, Ordering::Release))
    };
    let copies: Vec<_> = if file_pairs.len() > 2 {
        let run = || file_pairs.par_iter().map(copy).collect();
        match rayon::ThreadPoolBuilder::new().num_threads(4).build() {
            Ok(pool) => pool.install(run),
            Err(_) => run(),
        }
    } else {
        file_pairs.iter().map(copy).collect()
    };
    if cancel.load(Ordering::Acquire) || copies.iter().any(Result::is_err) {
        for ((_, target), result) in file_pairs.iter().zip(&copies) {
            if let Ok(evidence) = result {
                evidence.discard(target);
            }
        }
        for directory in source_dirs.iter().rev() {
            let target = dst.join(directory.strip_prefix(src).map_err(|e| e.to_string())?);
            if has_plain_cleanup_ancestry(&target) {
                let _ = std::fs::remove_dir(target);
            }
        }
        return Err(copies
            .into_iter()
            .find_map(Result::err)
            .unwrap_or_else(|| "Cancelled by user".into()));
    }
    let copies = copies.into_iter().collect::<Result<Vec<_>, _>>()?;
    let copied_bytes = copies.iter().map(|copy| copy.bytes).sum();
    verified(copied_bytes)?;

    // The journal is durable. From here on a failed transfer must retain the copies.
    let finish = |((original, copy), evidence): (&(PathBuf, PathBuf), &TransferEvidence)| {
        finish_transfer(original, copy, evidence, cancel)
    };
    if copies.len() > 4 {
        file_pairs.par_iter().zip(&copies).try_for_each(finish)?;
    } else {
        file_pairs.iter().zip(&copies).try_for_each(finish)?;
    }

    for directory in source_dirs.iter().rev() {
        let target = dst.join(directory.strip_prefix(src).map_err(|e| e.to_string())?);
        if cancel.load(Ordering::Acquire)
            || !has_plain_cleanup_ancestry(directory)
            || !has_plain_cleanup_ancestry(&target)
            || !target.is_dir()
        {
            return Err("Directory transfer interrupted".into());
        }
        std::fs::remove_dir(directory).map_err(|e| e.to_string())?;
    }
    Ok(copied_bytes)
}

fn with_copy_buf<T>(f: impl FnOnce(&mut [u8]) -> T) -> T {
    thread_local! {
        static BUF: std::cell::RefCell<Vec<u8>> =
            std::cell::RefCell::new(vec![0u8; COPY_HASH_BUF_SIZE]);
    }
    BUF.with(|cell| f(&mut cell.borrow_mut()))
}

struct TransferEvidence {
    source: (u32, u64),
    destination: (u32, u64),
    bytes: u64,
    digest: blake3::Hash,
}

impl TransferEvidence {
    fn discard(&self, path: &Path) {
        if let Ok(file) = CheckedFile::recheck(
            path,
            self.destination,
            Some(self.digest),
            &AtomicBool::new(false),
        ) {
            let _ = file.remove();
        }
    }
}

fn copy_and_verify_single_file(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
) -> Result<TransferEvidence, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled by user".into());
    }
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if !meta.is_file()
        || !has_plain_cleanup_ancestry(src)
        || !dst.parent().is_some_and(has_plain_cleanup_ancestry)
    {
        return Err(format!("Cannot copy non-regular file: {}", src.display()));
    }
    ensure_supported_cross_volume_entry(src, &meta)?;
    let mut reader = File::open(src).map_err(|e| e.to_string())?;
    let source = CheckedFile::identity(&reader)?;
    let mut writer = File::options()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| e.to_string())?;
    let destination = CheckedFile::identity(&writer)?;
    let mut hasher = blake3::Hasher::new();
    let total = with_copy_buf(|buf| -> Result<u64, String> {
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("Cancelled by user".into());
            }
            let n = reader.read(buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        Ok(total)
    });
    let total = match total {
        Ok(n) => n,
        Err(err) => {
            drop(writer);
            if let Ok(file) = CheckedFile::open(dst) {
                if CheckedFile::identity(file.file())? == destination {
                    let _ = file.remove();
                }
            }
            return Err(err);
        }
    };
    let times = std::fs::FileTimes::new()
        .set_modified(meta.modified().map_err(|e| e.to_string())?)
        .set_accessed(meta.accessed().map_err(|e| e.to_string())?);
    writer.set_times(times).map_err(|e| e.to_string())?;
    writer.sync_all().map_err(|e| e.to_string())?;
    drop(writer);
    let src_hash = hasher.finalize();
    let dst_meta = std::fs::symlink_metadata(dst).map_err(|e| e.to_string())?;
    if !dst_meta.is_file() || cleandisk_core::reparse::is_cleanup_reparse(&dst_meta) {
        return Err(format!("Cannot verify non-regular file: {}", dst.display()));
    }
    let copy = File::open(dst).map_err(|err| err.to_string())?;
    if CheckedFile::identity(&copy)? != destination {
        return Err("Copy replaced during transfer".into());
    }
    let dst_hash = hash_open_file(&copy, cancel)
        .map_err(|e| format!("Hash failed on {}: {e}", dst.display()))?;
    if src_hash != dst_hash {
        return Err(format!(
            "BLAKE3 mismatch between {} and {}",
            src.display(),
            dst.display()
        ));
    }
    Ok(TransferEvidence {
        source,
        destination,
        bytes: total,
        digest: dst_hash,
    })
}

#[cfg(windows)]
fn ensure_supported_cross_volume_entry(
    path: &Path,
    meta: &std::fs::Metadata,
) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{ERROR_HANDLE_EOF, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard,
        FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_SPARSE_FILE, WIN32_FIND_STREAM_DATA,
    };

    if meta.file_attributes() & (FILE_ATTRIBUTE_ENCRYPTED.0 | FILE_ATTRIBUTE_SPARSE_FILE.0) != 0 {
        return Err(format!(
            "Cross-drive quarantine cannot preserve this file's attributes: {}",
            path.display()
        ));
    }
    let canonical = path.canonicalize().map_err(|err| err.to_string())?;
    let raw = HSTRING::from(canonical.as_os_str());
    let mut stream = WIN32_FIND_STREAM_DATA::default();
    let stream_ptr = std::ptr::from_mut(&mut stream).cast();
    let handle = match unsafe { FindFirstStreamW(&raw, FindStreamInfoStandard, stream_ptr, 0) } {
        Ok(handle) => handle,
        Err(err) if err.code() == ERROR_HANDLE_EOF.to_hresult() => return Ok(()),
        Err(err) => {
            return Err(format!(
                "Could not verify streams on {}: {err}",
                path.display()
            ))
        }
    };
    struct StreamHandle(HANDLE);
    impl Drop for StreamHandle {
        fn drop(&mut self) {
            let _ = unsafe { FindClose(self.0) };
        }
    }
    let handle = StreamHandle(handle);
    // "::$DATA\0" as UTF-16LE constant (zero heap allocation per file).
    const DEFAULT_STREAM: &[u16] = &[
        b':' as u16,
        b':' as u16,
        b'$' as u16,
        b'D' as u16,
        b'A' as u16,
        b'T' as u16,
        b'A' as u16,
        0,
    ];
    loop {
        if !stream.cStreamName.starts_with(DEFAULT_STREAM) {
            return Err(format!(
                "Cross-drive quarantine cannot preserve extra data streams: {}",
                path.display()
            ));
        }
        match unsafe { FindNextStreamW(handle.0, std::ptr::from_mut(&mut stream).cast()) } {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_HANDLE_EOF.to_hresult() => return Ok(()),
            Err(err) => {
                return Err(format!(
                    "Could not verify streams on {}: {err}",
                    path.display()
                ))
            }
        }
    }
}

#[cfg(not(windows))]
fn ensure_supported_cross_volume_entry(_: &Path, _: &std::fs::Metadata) -> Result<(), String> {
    Ok(())
}

/// Keep the verified object open until disposition. On Windows this excludes
/// writers and renames, including replacement of the same path during hashing.
pub struct CheckedFile {
    file: File,
    path: PathBuf,
}

impl CheckedFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_entry(path, false)
    }

    fn open_entry(path: &Path, directory: bool) -> Result<Self, String> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{
                DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
                FILE_GENERIC_READ, FILE_SHARE_READ,
            };
            options
                .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
                .share_mode(FILE_SHARE_READ.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0);
        }
        let file = options.open(path).map_err(|e| e.to_string())?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if meta.is_dir() != directory
            || (!directory && !meta.is_file())
            || cleandisk_core::reparse::is_cleanup_reparse(&meta)
        {
            return Err("Not an ordinary local file".into());
        }
        Ok(Self {
            file,
            path: path.to_owned(),
        })
    }

    pub fn identity(file: &File) -> Result<(u32, u64), String> {
        #[cfg(windows)]
        {
            cleandisk_core::volume::query_windows_file_id(file)
                .ok_or_else(|| "File identity unavailable".into())
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::MetadataExt;
            let m = file.metadata().map_err(|err| err.to_string())?;
            Ok((m.dev() as u32, m.ino()))
        }
    }

    pub fn recheck(
        path: &Path,
        id: (u32, u64),
        contents: Option<blake3::Hash>,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        if !has_plain_cleanup_ancestry(path) {
            return Err("Path changed during cleanup".into());
        }
        let current = Self::open_entry(path, contents.is_none())?;
        if Self::identity(current.file())? != id {
            return Err("File identity changed during cleanup".into());
        }
        if let Some(hash) = contents {
            if hash_open_file(current.file(), cancel).map_err(|err| err.to_string())? != hash {
                return Err("File contents changed during cleanup".into());
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled by user".into());
        }
        Ok(current)
    }

    pub fn remove_measured(self) -> Result<(u64, u64), String> {
        let meta = self.file.metadata().map_err(|e| e.to_string())?;
        #[cfg(windows)]
        let info = {
            use std::os::windows::fs::MetadataExt;
            cleandisk_core::volume::file_allocation(&self.file, meta.file_attributes())
        };
        #[cfg(not(windows))]
        let info = file_storage(&self.path, 0);
        self.remove()?;
        Ok((meta.len(), last_link_bytes(info)))
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn remove(self) -> Result<(), String> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::Storage::FileSystem::{
                FileDispositionInfo, FileDispositionInfoEx, SetFileInformationByHandle,
                FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
                FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
            };
            let handle = HANDLE(self.file.as_raw_handle());
            let disposition = FILE_DISPOSITION_INFO_EX {
                Flags: windows::Win32::Storage::FileSystem::FILE_DISPOSITION_INFO_EX_FLAGS(
                    FILE_DISPOSITION_FLAG_DELETE.0
                        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
                ),
            };
            // Older file systems only support the original disposition class.
            unsafe {
                SetFileInformationByHandle(
                    handle,
                    FileDispositionInfoEx,
                    std::ptr::from_ref(&disposition).cast(),
                    std::mem::size_of_val(&disposition) as u32,
                )
                .or_else(|_| {
                    let basic = FILE_DISPOSITION_INFO {
                        DeleteFile: true.into(),
                    };
                    SetFileInformationByHandle(
                        handle,
                        FileDispositionInfo,
                        std::ptr::from_ref(&basic).cast(),
                        std::mem::size_of_val(&basic) as u32,
                    )
                })
            }
            .map_err(|e| e.to_string())?;
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::MetadataExt;
            let live = std::fs::symlink_metadata(&self.path).map_err(|err| err.to_string())?;
            let checked = self.file.metadata().map_err(|err| err.to_string())?;
            if (live.dev(), live.ino()) != (checked.dev(), checked.ino()) {
                return Err("File changed during removal".into());
            }
            if live.is_dir() {
                std::fs::remove_dir(&self.path)
            } else {
                std::fs::remove_file(&self.path)
            }
            .map_err(|e| e.to_string())?;
        }
        drop(self.file);
        if !path_is_absent(&self.path) {
            return Err(format!("Removal not confirmed: {}", self.path.display()));
        }
        Ok(())
    }
}

fn finish_transfer(
    src: &Path,
    dst: &Path,
    evidence: &TransferEvidence,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled after verification".into());
    }
    if !has_plain_cleanup_ancestry(src) || !has_plain_cleanup_ancestry(dst) {
        return Err("A transfer path is missing or no longer safe".into());
    }
    let source = CheckedFile::open(src)?;
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
        options
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let copy = options.open(dst).map_err(|err| err.to_string())?;
    let meta = copy.metadata().map_err(|err| err.to_string())?;
    if !meta.is_file() || cleandisk_core::reparse::is_cleanup_reparse(&meta) {
        return Err("Unsafe transfer destination".into());
    }
    if CheckedFile::identity(source.file())? != evidence.source
        || CheckedFile::identity(&copy)? != evidence.destination
        || hash_open_file(source.file(), cancel).map_err(|e| e.to_string())? != evidence.digest
        || hash_open_file(&copy, cancel).map_err(|e| e.to_string())? != evidence.digest
    {
        return Err("Source or copy changed after verification".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled after verification".into());
    }
    source.remove()
}

fn hash_open_file(mut f: &File, cancel: &AtomicBool) -> std::io::Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    with_copy_buf(|buf| -> std::io::Result<()> {
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(std::io::Error::other("Cancelled during verification"));
            }
            let n = f.read(buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(())
    })?;
    Ok(hasher.finalize())
}

/// Junction-safe high-throughput directory deletion primitive (absorbs xfc-disk-doctor Pitfall #1):
/// NEVER follows any NTFS Reparse Point / Junction / Symlink during recursive removal.
/// On Windows, uses `FindFirstFileExW` (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`) with
/// Rayon parallel file/subtree removal to eliminate per-entry `symlink_metadata` overhead.
pub fn safe_remove_tree_no_follow(path: &Path) -> VaultResult<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(VaultError::Io {
                path: path.display().to_string(),
                source,
            })
        }
    };

    if is_reparse_or_symlink(&meta) {
        if is_directory_attr(&meta) {
            std::fs::remove_dir(path).map_err(|source| VaultError::Io {
                path: path.to_string_lossy().to_string(),
                source,
            })?;
        } else {
            std::fs::remove_file(path).map_err(|source| VaultError::Io {
                path: path.to_string_lossy().to_string(),
                source,
            })?;
        }
        return Ok(());
    }

    if meta.is_file() {
        return remove_file_clearing_readonly(path);
    }

    #[cfg(windows)]
    {
        safe_remove_dir_contents_win(path, 0)?;
    }

    #[cfg(not(windows))]
    {
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                safe_remove_tree_no_follow(&entry.path())?;
            }
        }
    }

    std::fs::remove_dir(path).map_err(|source| VaultError::Io {
        path: path.to_string_lossy().to_string(),
        source,
    })?;
    Ok(())
}

#[cfg(windows)]
fn safe_remove_dir_contents_win(dir: &Path, depth: u32) -> VaultResult<()> {
    // Pin the directory while enumerating and deleting its children. A
    // junction swapped in after parent enumeration must never be followed.
    let _directory = lock_cleanup_directory(dir).map_err(|source| VaultError::Io {
        path: dir.display().to_string(),
        source,
    })?;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
        WIN32_FIND_DATAW,
    };

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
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
        _ => return Ok(()),
    };
    let _guard = FindGuard(handle);

    let mut files: Vec<PathBuf> = Vec::new();
    let mut reparse_dirs: Vec<PathBuf> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();

    loop {
        let name_len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let slice = &data.cFileName[..name_len];
        let is_dot = slice == [b'.' as u16] || slice == [b'.' as u16, b'.' as u16];
        if !is_dot {
            let child = dir.join(std::ffi::OsString::from_wide(slice));
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
            if is_reparse {
                if is_dir {
                    reparse_dirs.push(child);
                } else {
                    files.push(child);
                }
            } else if is_dir {
                subdirs.push(child);
            } else {
                files.push(child);
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }
    drop(_guard);

    let remove_file_checked = |p: &PathBuf| -> VaultResult<()> { remove_file_clearing_readonly(p) };

    if files.len() > 16 {
        files.par_iter().try_for_each(remove_file_checked)?;
    } else {
        for f in &files {
            remove_file_checked(f)?;
        }
    }

    for rp in &reparse_dirs {
        match std::fs::remove_dir(rp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(VaultError::Io {
                    path: rp.to_string_lossy().to_string(),
                    source,
                });
            }
        }
    }

    let remove_subdir = |sub: &PathBuf| -> VaultResult<()> {
        safe_remove_dir_contents_win(sub, depth + 1)?;
        match std::fs::remove_dir(sub) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(VaultError::Io {
                path: sub.to_string_lossy().to_string(),
                source,
            }),
        }
    };

    if depth <= 2 && subdirs.len() > 1 {
        subdirs.par_iter().try_for_each(remove_subdir)?;
    } else {
        for sub in &subdirs {
            remove_subdir(sub)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn file_storage(path: &Path, attrs: u32) -> Option<(u64, u32)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    cleandisk_core::volume::file_allocation(&file, attrs)
}

#[cfg(not(windows))]
fn file_storage(path: &Path, _attrs: u32) -> Option<(u64, u32)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((
        meta.blocks().saturating_mul(512),
        meta.nlink().try_into().ok()?,
    ))
}

fn last_link_bytes(info: Option<(u64, u32)>) -> u64 {
    match info {
        Some((bytes, 1)) => bytes,
        _ => 0,
    }
}

/// Cancelable, junction-safe permanent removal that continues past locked files inside a directory
/// and accounts for real reclaimable on-disk bytes (excluding hardlinked/cloud/sparse inflation).
pub fn permanent_delete_tree_cancelable(path: &Path, cancel: &AtomicBool) -> RemoveTreeOutcome {
    if cancel.load(Ordering::Acquire) {
        return RemoveTreeOutcome {
            cancelled: true,
            ..Default::default()
        };
    }

    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(source) => {
            return RemoveTreeOutcome {
                skipped_files: 1,
                first_error: Some(format!("{}: {source}", path.display())),
                ..Default::default()
            };
        }
    };

    if is_reparse_or_symlink(&meta) {
        let res = if is_directory_attr(&meta) {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        };
        return match res {
            Ok(()) => RemoveTreeOutcome {
                root_removed: path_is_absent(path),
                ..Default::default()
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => RemoveTreeOutcome {
                root_removed: true,
                ..Default::default()
            },
            Err(source) => RemoveTreeOutcome {
                skipped_files: 1,
                first_error: Some(format!("{}: {source}", path.display())),
                ..Default::default()
            },
        };
    }

    if meta.is_file() {
        #[cfg(windows)]
        let attrs = {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes()
        };
        #[cfg(not(windows))]
        let attrs = 0u32;

        let reclaimable = last_link_bytes(file_storage(path, attrs));
        return match remove_existing_file(path) {
            Ok(()) => {
                if path_is_absent(path) {
                    RemoveTreeOutcome {
                        deleted_files: 1,
                        deleted_bytes: reclaimable,
                        processed_bytes: meta.len(),
                        root_removed: true,
                        ..Default::default()
                    }
                } else {
                    RemoveTreeOutcome {
                        skipped_files: 1,
                        first_error: Some(format!(
                            "Delete pending (file still held open): {}",
                            path.display()
                        )),
                        ..Default::default()
                    }
                }
            }
            Err(err) => RemoveTreeOutcome {
                skipped_files: 1,
                first_error: Some(err.to_string()),
                ..Default::default()
            },
        };
    }

    let mut outcome = RemoveTreeOutcome::default();
    #[cfg(windows)]
    {
        permanent_delete_dir_contents_win(path, cancel, &mut outcome);
    }
    #[cfg(not(windows))]
    {
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                if cancel.load(Ordering::Acquire) {
                    outcome.cancelled = true;
                    break;
                }
                let child = permanent_delete_tree_cancelable(&entry.path(), cancel);
                outcome.deleted_files += child.deleted_files;
                outcome.deleted_bytes = outcome.deleted_bytes.saturating_add(child.deleted_bytes);
                outcome.processed_bytes = outcome
                    .processed_bytes
                    .saturating_add(child.processed_bytes);
                outcome.skipped_files += child.skipped_files;
                outcome.cancelled |= child.cancelled;
                if outcome.first_error.is_none() {
                    outcome.first_error = child.first_error;
                }
            }
        }
    }

    if outcome.skipped_files == 0 && !outcome.cancelled && !cancel.load(Ordering::Acquire) {
        match std::fs::remove_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                outcome.skipped_files += 1;
                if outcome.first_error.is_none() {
                    outcome.first_error = Some(format!("{}: {source}", path.display()));
                }
            }
        }
    }
    outcome.root_removed = path_is_absent(path);
    outcome
}

#[cfg(windows)]
fn lock_cleanup_directory(dir: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    if dir.to_str().is_none() || !has_plain_cleanup_ancestry(dir) {
        return Err(std::io::Error::other("Unsafe directory path"));
    }
    let handle = File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(dir)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() || cleandisk_core::reparse::is_cleanup_reparse(&meta) {
        return Err(std::io::Error::other("Directory changed during cleanup"));
    }
    Ok(handle)
}

#[cfg(windows)]
fn permanent_delete_dir_contents_win(dir: &Path, cancel: &AtomicBool, out: &mut RemoveTreeOutcome) {
    let _directory = match lock_cleanup_directory(dir) {
        Ok(handle) => handle,
        Err(error) => {
            out.skipped_files += 1;
            out.first_error = Some(error.to_string());
            return;
        }
    };
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
        WIN32_FIND_DATAW,
    };

    if cancel.load(Ordering::Acquire) {
        out.cancelled = true;
        return;
    }

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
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
        _ => return,
    };
    let _guard = FindGuard(handle);

    let mut files: Vec<(PathBuf, u64, u32, bool)> = Vec::new();
    let mut reparse_dirs: Vec<PathBuf> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();

    loop {
        if cancel.load(Ordering::Acquire) {
            out.cancelled = true;
            return;
        }
        let name_len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let slice = &data.cFileName[..name_len];
        let is_dot = slice == [b'.' as u16] || slice == [b'.' as u16, b'.' as u16];
        if !is_dot {
            let child = dir.join(std::ffi::OsString::from_wide(slice));
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
            if is_reparse {
                if is_dir {
                    reparse_dirs.push(child);
                } else {
                    files.push((child, 0, attrs, true));
                }
            } else if is_dir {
                subdirs.push(child);
            } else {
                let len = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
                files.push((child, len, attrs, false));
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }
    drop(_guard);

    // Only names sharing a file need serialization. Re-read the link count
    // after earlier deletes in this directory before crediting the last name.
    let link_lock = std::sync::Mutex::new(());
    let delete_one = |(p, _, attrs, is_reparse): &(PathBuf, u64, u32, bool)| -> (usize, u64, usize, Option<String>) {
        if cancel.load(Ordering::Acquire) {
            return (0, 0, 0, None);
        }
        let mut info = if *is_reparse { None } else { file_storage(p, *attrs) };
        let _guard = if info.is_some_and(|(_,links)| links > 1) {
            let guard = link_lock.lock().unwrap();
            info = file_storage(p, *attrs);
            Some(guard)
        } else { None };
        let reclaimable = last_link_bytes(info);
        match remove_existing_file(p) {
            Ok(()) => {
                if path_is_absent(p) {
                    (1, reclaimable, 0, None)
                } else {
                    (
                        0,
                        0,
                        1,
                        Some(format!("Delete pending (in use): {}", p.display())),
                    )
                }
            }
            Err(err) => (0, 0, 1, Some(err.to_string())),
        }
    };

    for chunk in files.chunks(64) {
        if cancel.load(Ordering::Acquire) {
            out.cancelled = true;
            return;
        }
        let batch_res: Vec<(usize, u64, usize, Option<String>)> = if chunk.len() > 16 {
            chunk.par_iter().map(delete_one).collect()
        } else {
            chunk.iter().map(delete_one).collect()
        };
        for ((del, bytes, skip, err), (_, len, _, _)) in batch_res.into_iter().zip(chunk) {
            if del != 0 {
                out.processed_bytes = out.processed_bytes.saturating_add(*len);
            }
            out.deleted_files += del;
            out.deleted_bytes = out.deleted_bytes.saturating_add(bytes);
            out.skipped_files += skip;
            if out.first_error.is_none() && err.is_some() {
                out.first_error = err;
            }
        }
    }

    for rp in &reparse_dirs {
        if cancel.load(Ordering::Acquire) {
            out.cancelled = true;
            return;
        }
        match std::fs::remove_dir(rp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                out.skipped_files += 1;
                if out.first_error.is_none() {
                    out.first_error = Some(format!("{}: {source}", rp.display()));
                }
            }
        }
    }

    for sub in &subdirs {
        if cancel.load(Ordering::Acquire) {
            out.cancelled = true;
            return;
        }
        let mut sub_out = RemoveTreeOutcome::default();
        permanent_delete_dir_contents_win(sub, cancel, &mut sub_out);
        if sub_out.skipped_files == 0 && !sub_out.cancelled && !cancel.load(Ordering::Acquire) {
            match std::fs::remove_dir(sub) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    sub_out.skipped_files += 1;
                    if sub_out.first_error.is_none() {
                        sub_out.first_error = Some(format!("{}: {source}", sub.display()));
                    }
                }
            }
        }
        out.deleted_files += sub_out.deleted_files;
        out.deleted_bytes = out.deleted_bytes.saturating_add(sub_out.deleted_bytes);
        out.processed_bytes = out.processed_bytes.saturating_add(sub_out.processed_bytes);
        out.skipped_files += sub_out.skipped_files;
        out.cancelled |= sub_out.cancelled;
        if out.first_error.is_none() && sub_out.first_error.is_some() {
            out.first_error = sub_out.first_error;
        }
        if out.cancelled {
            return;
        }
    }
}

fn remove_file_clearing_readonly(path: &Path) -> VaultResult<()> {
    match remove_existing_file(path) {
        Err(VaultError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(())
        }
        result => result,
    }
}

fn remove_existing_file(path: &Path) -> VaultResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            #[cfg(windows)]
            if let Ok(meta) = std::fs::symlink_metadata(path) {
                if !is_reparse_or_symlink(&meta) && meta.is_file() && meta.permissions().readonly()
                {
                    let mut perms = meta.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(path, perms);
                    return match std::fs::remove_file(path) {
                        Ok(()) => Ok(()),
                        Err(source) => Err(VaultError::Io {
                            path: path.to_string_lossy().to_string(),
                            source,
                        }),
                    };
                }
            }
            Err(VaultError::Io {
                path: path.to_string_lossy().to_string(),
                source: e,
            })
        }
        Err(source) => Err(VaultError::Io {
            path: path.to_string_lossy().to_string(),
            source,
        }),
    }
}

fn is_directory_attr(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_DIRECTORY = 0x0010 (true even for directory junctions where Rust's meta.is_dir() returns false!)
        (meta.file_attributes() & 0x0010) != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_dir()
    }
}

fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn make_unique_vault_rel(orig: &Path) -> PathBuf {
    let s = orig.to_string_lossy();
    let trimmed = s
        .strip_prefix(r"\\?\")
        .unwrap_or(&s)
        .replace(':', "")
        .trim_start_matches('\\')
        .to_string();
    PathBuf::from(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn restore_space_shortage_stops_copy() {
        assert!(check_restore_space(100, 101).is_err());
        assert!(check_restore_space(101, 101).is_ok());
    }

    #[test]
    fn missing_active_archive_never_marks_a_batch_purged() {
        let base = std::env::temp_dir().join(format!("cleandisk-missing-{}", uuid::Uuid::new_v4()));
        let store = VaultStore::open(&base.join("vault.db")).unwrap();
        let src = base.join("file.dat");
        let vault = base.join(".CleanDiskVault");
        std::fs::write(&src, b"sample").unwrap();
        quarantine_paths_with_mode(
            &store,
            "batch",
            "plan",
            VaultMode::SameVolume,
            &vault,
            0,
            &[("rule".into(), src.clone(), 6)],
        )
        .unwrap();
        let offline = base.join("offline");
        std::fs::rename(&vault, &offline).unwrap();
        assert!(purge_session(&store, "batch", true).is_err());
        assert_eq!(
            store.get_session("batch").unwrap().status,
            VaultStatus::Active
        );
        std::fs::rename(offline, vault).unwrap();
        assert_eq!(rollback_session(&store, "batch").unwrap().restored_items, 1);
        assert_eq!(std::fs::read(src).unwrap(), b"sample");
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn fault_archive_replacement_blocks_rollback_and_purge() {
        let base = std::env::temp_dir().join(format!("cleandisk-fault-{}", uuid::Uuid::new_v4()));
        let src = base.join("cache.txt");
        let vault = base.join(".CleanDiskVault");
        let store = VaultStore::open(&base.join("vault.db")).unwrap();
        std::fs::write(&src, b"abcd").unwrap();
        quarantine_paths_with_mode(
            &store,
            "batch",
            "plan",
            VaultMode::SameVolume,
            &vault,
            0,
            &[("rule".into(), src.clone(), 4)],
        )
        .unwrap();
        let archived = PathBuf::from(&store.get_items("batch").unwrap()[0].vault_path);
        let saved = archived.with_extension("bak");
        std::fs::rename(&archived, &saved).unwrap();
        std::fs::write(&archived, b"dcba").unwrap();
        assert_eq!(rollback_session(&store, "batch").unwrap().failed_items, 1);
        assert!(purge_session(&store, "batch", true).is_err());
        assert_eq!(
            store.get_session("batch").unwrap().status,
            VaultStatus::Active
        );
        assert_eq!(std::fs::read(archived).unwrap(), b"dcba");
        assert_eq!(std::fs::read(saved).unwrap(), b"abcd");
        assert!(!src.exists());
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Requires a second writable local NTFS volume for synthetic-file testing"]
    fn real_cross_volume_restore_keeps_current_file() {
        let other = std::env::var_os("CLEANDISK_TEST_SECOND_VOLUME")
            .map(PathBuf::from)
            .expect("set a writable test directory on a different NTFS volume");
        let source_root = std::env::temp_dir();
        let volume = |path: &Path| {
            let root =
                cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy()).unwrap();
            cleandisk_core::volume::volume_guid(&root).unwrap()
        };
        assert_ne!(volume(&source_root), volume(&other));
        let marker = format!("cleandisk-cross-check-{}", uuid::Uuid::new_v4());
        let source_dir = source_root.join(&marker);
        let test_vault = other.join(&marker);
        std::fs::create_dir(&source_dir).unwrap();
        std::fs::create_dir(&test_vault).unwrap();
        let source = source_dir.join("fixture.txt");
        std::fs::write(&source, marker.as_bytes()).unwrap();

        let db = source_dir.join("state.db");
        let store = VaultStore::open(&db).unwrap();
        let report = quarantine_paths_with_mode(
            &store,
            &marker,
            "synthetic",
            VaultMode::CrossVolume,
            &test_vault,
            72,
            &[("test".into(), source.clone(), marker.len() as u64)],
        )
        .unwrap();
        assert_eq!(report.moved_items, 1, "{:?}", report.skipped_reasons);
        assert!(!source.exists());
        let item = store.get_items(&marker).unwrap().pop().unwrap();

        std::fs::write(&source, b"recreated").unwrap();
        let refused = rollback_session(&store, &marker).unwrap();
        assert_eq!(refused.restored_items, 0);
        let restored = rollback_item_as_copy(&store, &marker, item.id).unwrap();
        let alternate = PathBuf::from(
            restored
                .alternate_path
                .expect("restore reports the sibling path"),
        );
        assert_eq!(alternate.extension().unwrap(), "txt");
        assert_eq!(std::fs::read(&source).unwrap(), b"recreated");
        assert_eq!(std::fs::read(&alternate).unwrap(), marker.as_bytes());

        drop(store);
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(alternate).unwrap();
        std::fs::remove_file(db).unwrap();
        // The temporary DB owns a vault-recovery manifest alongside its SQLite files.
        safe_remove_tree_no_follow(&source_dir).unwrap();
        std::fs::remove_dir(test_vault).unwrap();
    }

    #[test]
    fn interrupted_moves_are_found_without_approving_unverified_copies() {
        let base = std::env::temp_dir().join(format!("cleandisk-journal-{}", uuid::Uuid::new_v4()));
        let db_path = base.join("vault.db");
        let store = VaultStore::open(&db_path).unwrap();
        for (id, mode, verified, expected) in [
            ("local", VaultMode::SameVolume, false, "quarantined"),
            ("cross", VaultMode::CrossVolume, true, "quarantined"),
            ("partial", VaultMode::CrossVolume, false, "moving"),
            ("truncated", VaultMode::CrossVolume, true, "verified"),
        ] {
            let original = base.join(format!("{id}-example.log"));
            let vault_root = base.join(id);
            std::fs::create_dir_all(&vault_root).unwrap();
            let copy = vault_root.join("example.log");
            store
                .create_session(id, "plan", mode, &vault_root.to_string_lossy(), 0)
                .unwrap();
            let item = store
                .stage_item(
                    id,
                    "rule",
                    &original.to_string_lossy(),
                    &copy.to_string_lossy(),
                    false,
                    4,
                )
                .unwrap();
            std::fs::write(&copy, b"test").unwrap();
            if verified {
                store.mark_item_verified(item, 4).unwrap();
                if id == "truncated" {
                    std::fs::write(&copy, b"t").unwrap();
                }
            }
            reconcile_interrupted_moves(&store).unwrap();
            reconcile_interrupted_moves(&store).unwrap();
            assert_eq!(store.get_items(id).unwrap()[0].item_status, expected);
            assert_eq!(
                store.get_session(id).unwrap().item_count,
                u64::from(expected == "quarantined")
            );
        }
        let found = store.search_sessions("LOCAL-EXAMPLE.LOG").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "local");
        assert_eq!(rollback_session(&store, "local").unwrap().restored_items, 1);
        assert_eq!(
            std::fs::read(base.join("local-example.log")).unwrap(),
            b"test"
        );
        assert!(purge_session(&store, "partial", true).is_err());
        assert!(base.join("partial/example.log").is_file());
        drop(store);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn fault_after_copy_preserves_originals() {
        for fault in [
            "missing",
            "corrupt",
            "replace",
            "cancel",
            "directory",
            "journal",
        ] {
            let base =
                std::env::temp_dir().join(format!("cleandisk-fault-{}", uuid::Uuid::new_v4()));
            let src = base.join("source");
            let dst = base.join("vault");
            std::fs::create_dir_all(&base).unwrap();
            let original = if fault == "directory" {
                std::fs::create_dir(&src).unwrap();
                src.join("a.log")
            } else {
                src.clone()
            };
            std::fs::write(&original, b"original").unwrap();
            let cancel = AtomicBool::new(false);
            let result = copy_verify_and_remove_source(&src, &dst, &cancel, |_| {
                match fault {
                    "missing" => std::fs::remove_file(&dst).unwrap(),
                    "directory" => std::fs::write(dst.join("a.log"), b"tampered").unwrap(),
                    "corrupt" => std::fs::write(&dst, b"tampered").unwrap(),
                    "replace" => {
                        std::fs::rename(&src, base.join("previous")).unwrap();
                        std::fs::write(&src, b"original").unwrap();
                    }
                    "cancel" => cancel.store(true, Ordering::Release),
                    _ => return Err("journal unavailable".into()),
                }
                Ok(())
            });
            assert!(result.is_err(), "{fault}");
            assert_eq!(std::fs::read(&original).unwrap(), b"original", "{fault}");
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn fault_vault_destination_collision_preserves_both_files() {
        let base = std::env::temp_dir().join(format!("cleandisk-fault-{}", uuid::Uuid::new_v4()));
        let src = base.join("source.txt");
        let vault = base.join("vault");
        let dest = vault.join("batch/rule").join(make_unique_vault_rel(&src));
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&src, b"original").unwrap();
        std::fs::write(&dest, b"existing").unwrap();
        let store = VaultStore::open(&base.join("vault.db")).unwrap();
        let result = quarantine_paths_with_mode(
            &store,
            "batch",
            "plan",
            VaultMode::SameVolume,
            &vault,
            0,
            &[("rule".into(), src.clone(), 8)],
        )
        .unwrap();
        assert_eq!(result.moved_items, 0);
        assert_eq!(std::fs::read(src).unwrap(), b"original");
        assert_eq!(std::fs::read(dest).unwrap(), b"existing");
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn fault_untracked_files_survive_batch_cleanup() {
        for purge in [true, false] {
            let base =
                std::env::temp_dir().join(format!("cleandisk-fault-{}", uuid::Uuid::new_v4()));
            let src = base.join("cache.txt");
            let vault = base.join("vault");
            let store = VaultStore::open(&base.join("vault.db")).unwrap();
            std::fs::write(&src, b"abcd").unwrap();
            let report = quarantine_paths_with_mode(
                &store,
                "batch",
                "plan",
                VaultMode::SameVolume,
                &vault,
                0,
                &[("rule".into(), src.clone(), 8)],
            )
            .unwrap();
            let extra = vault.join("batch/rule/extra.txt");
            std::fs::write(&extra, b"unrelated").unwrap();
            if purge {
                purge_session(&store, "batch", true).unwrap();
            } else {
                rollback_session(&store, "batch").unwrap();
                assert_eq!(std::fs::read(src).unwrap(), b"abcd");
            }
            assert_eq!(std::fs::read(extra).unwrap(), b"unrelated");
            assert_eq!(report.moved_bytes, 4);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn cross_volume_move_leaves_new_source_files_in_place() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-copy-race-{}", uuid::Uuid::new_v4()));
        let source = base.join("source");
        let destination = base.join("vault");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("old.log"), b"verified").unwrap();
        let result =
            copy_verify_and_remove_source(&source, &destination, &AtomicBool::new(false), |_| {
                std::fs::write(source.join("new.log"), b"new data")
                    .map_err(|error| error.to_string())
            });
        assert!(result.is_err());
        assert_eq!(std::fs::read(source.join("new.log")).unwrap(), b"new data");
        assert_eq!(
            std::fs::read(destination.join("old.log")).unwrap(),
            b"verified"
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn quarantine_cooling_lock_and_full_rollback() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-vault-test-{}", uuid::Uuid::new_v4()));
        let src_dir = base.join("src_cache");
        let vault_dir = base.join(".CleanDiskVault");
        let db_path = base.join("vault.db");

        std::fs::create_dir_all(&src_dir).unwrap();
        let f1 = src_dir.join("a.log");
        let f2 = src_dir.join("b.log");
        std::fs::write(&f1, b"hello").unwrap();
        std::fs::write(&f2, b"world!").unwrap();

        let store = VaultStore::open(&db_path).unwrap();
        let rep = quarantine_paths_with_mode(
            &store,
            "sess-001",
            "0123456789abcdef",
            VaultMode::SameVolume,
            &vault_dir,
            72,
            &[("test-rule".into(), src_dir.clone(), 11)],
        )
        .unwrap();

        assert_eq!(rep.moved_items, 1);
        assert!(!src_dir.exists());
        assert_eq!(
            store.previous_locations().unwrap(),
            vec![(src_dir.display().to_string(), "sess-001".into(), false)]
        );

        let err = purge_session(&store, "sess-001", false).expect_err("cooling lock must block");
        assert!(matches!(err, VaultError::CoolingLocked { .. }));

        let rb = rollback_session(&store, "sess-001").unwrap();
        assert_eq!(rb.restored_items, 1);
        assert_eq!(rb.failed_items, 0);
        assert_eq!(std::fs::read(&f1).unwrap(), b"hello");
        assert_eq!(std::fs::read(&f2).unwrap(), b"world!");
        assert_eq!(
            store.previous_locations().unwrap(),
            vec![(src_dir.display().to_string(), "sess-001".into(), true)]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cross_volume_blake3_quarantine_and_partial_rollback() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-xvol-test-{}", uuid::Uuid::new_v4()));
        let src1 = base.join("cache_one");
        let src2 = base.join("cache_two");
        let vault_dir = base.join(".CrossVault");
        let db_path = base.join("vault.db");

        std::fs::create_dir_all(&src1).unwrap();
        std::fs::create_dir_all(&src2).unwrap();
        std::fs::write(src1.join("x.bin"), b"payload-one").unwrap();
        std::fs::write(src2.join("y.bin"), b"payload-two").unwrap();

        let store = VaultStore::open(&db_path).unwrap();
        let rep = quarantine_paths_with_mode(
            &store,
            "sess-xvol",
            "abcdef0123456789",
            VaultMode::CrossVolume,
            &vault_dir,
            72,
            &[
                ("r1".into(), src1.clone(), 11),
                ("r2".into(), src2.clone(), 11),
            ],
        )
        .unwrap();

        assert_eq!(rep.moved_items, 2);
        assert!(!src1.exists() && !src2.exists());

        // Restore ONLY the first item -> session remains Active!
        let items = store.get_items("sess-xvol").unwrap();
        let first_id = items.iter().find(|i| i.rule_id == "r1").unwrap().id;
        let rb1 = rollback_session_items(&store, "sess-xvol", Some(&[first_id])).unwrap();
        assert_eq!(rb1.restored_items, 1);
        assert!(src1.join("x.bin").exists());
        assert!(!src2.exists());
        assert_eq!(
            store.get_session("sess-xvol").unwrap().status,
            VaultStatus::Active
        );

        // Restore remaining -> session transitions to RolledBack!
        let rb2 = rollback_session(&store, "sess-xvol").unwrap();
        assert_eq!(rb2.restored_items, 1);
        assert_eq!(std::fs::read(src2.join("y.bin")).unwrap(), b"payload-two");
        assert_eq!(
            store.get_session("sess-xvol").unwrap().status,
            VaultStatus::RolledBack
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_volume_routes_items_to_their_own_drive_and_cleans_all_roots() {
        // Pure routing check across drives
        assert_eq!(
            resolve_item_session_root(
                VaultMode::SameVolume,
                Path::new(r"C:\.CleanDiskVault"),
                "cd-mix",
                Path::new(r"D:\Users\dev\cache\a.bin"),
            ),
            PathBuf::from(r"D:\.CleanDiskVault\cd-mix")
        );
        assert_eq!(
            resolve_item_session_root(
                VaultMode::SameVolume,
                Path::new(r"C:\custom\.Vault"),
                "cd-mix",
                Path::new(r"C:\Users\dev\cache\a.bin"),
            ),
            PathBuf::from(r"C:\custom\.Vault\cd-mix")
        );
        assert_eq!(
            resolve_item_session_root(
                VaultMode::CrossVolume,
                Path::new(r"E:\.CleanDiskVault"),
                "cd-mix",
                Path::new(r"C:\Users\dev\cache\a.bin"),
            ),
            PathBuf::from(r"E:\.CleanDiskVault\cd-mix")
        );

        // Multi-root rollback + purge cleanup verification using two distinct vault roots
        let base =
            std::env::temp_dir().join(format!("cleandisk-multiroots-{}", uuid::Uuid::new_v4()));
        let orig_a = base.join("orig_a.bin");
        let orig_b = base.join("orig_b.bin");
        let root_a = base.join("vault_c").join("sess-multi");
        let root_b = base.join("vault_d").join("sess-multi");
        let vp_a = root_a.join("r1").join("orig_a.bin");
        let vp_b = root_b.join("r2").join("orig_b.bin");
        std::fs::create_dir_all(vp_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(vp_b.parent().unwrap()).unwrap();
        std::fs::write(&vp_a, b"aaa").unwrap();
        std::fs::write(&vp_b, b"bbb").unwrap();

        let store = VaultStore::open(&base.join("vault.db")).unwrap();
        store
            .create_session(
                "sess-multi",
                "0123456789abcdef",
                VaultMode::SameVolume,
                &root_a.to_string_lossy(),
                0,
            )
            .unwrap();
        store
            .record_item(
                "sess-multi",
                "r1",
                &orig_a.to_string_lossy(),
                &vp_a.to_string_lossy(),
                false,
                3,
            )
            .unwrap();
        store
            .record_item(
                "sess-multi",
                "r2",
                &orig_b.to_string_lossy(),
                &vp_b.to_string_lossy(),
                false,
                3,
            )
            .unwrap();

        let rb = rollback_session(&store, "sess-multi").unwrap();
        assert_eq!(rb.restored_items, 2);
        assert_eq!(rb.failed_items, 0);
        assert_eq!(std::fs::read(&orig_a).unwrap(), b"aaa");
        assert_eq!(std::fs::read(&orig_b).unwrap(), b"bbb");
        assert!(
            !root_a.exists() && !root_b.exists(),
            "both per-drive session roots must be cleaned up"
        );

        // Verify purge also removes both roots
        let root_c = base.join("vault_c").join("sess-purge");
        let root_d = base.join("vault_d").join("sess-purge");
        let vp_c = root_c.join("r1").join("c.bin");
        let vp_d = root_d.join("r2").join("d.bin");
        std::fs::create_dir_all(vp_c.parent().unwrap()).unwrap();
        std::fs::create_dir_all(vp_d.parent().unwrap()).unwrap();
        std::fs::write(&vp_c, b"ccc").unwrap();
        std::fs::write(&vp_d, b"ddd").unwrap();
        store
            .create_session(
                "sess-purge",
                "fedcba9876543210",
                VaultMode::SameVolume,
                &root_c.to_string_lossy(),
                0,
            )
            .unwrap();
        store
            .record_item(
                "sess-purge",
                "r1",
                &orig_a.to_string_lossy(),
                &vp_c.to_string_lossy(),
                false,
                3,
            )
            .unwrap();
        store
            .record_item(
                "sess-purge",
                "r2",
                &orig_b.to_string_lossy(),
                &vp_d.to_string_lossy(),
                false,
                3,
            )
            .unwrap();
        std::fs::remove_file(&orig_a).unwrap();
        let first = store
            .get_items("sess-purge")
            .unwrap()
            .into_iter()
            .find(|item| Path::new(&item.orig_path) == orig_a)
            .unwrap()
            .id;
        let restored = rollback_session_items(&store, "sess-purge", Some(&[first])).unwrap();
        assert_eq!(restored.restored_items, 1, "{:?}", restored.errors);
        let receipt = purge_session(&store, "sess-purge", true).unwrap();
        assert_eq!(receipt.purged_bytes, 3);
        assert!(
            !root_c.exists() && !root_d.exists(),
            "purge must delete all per-drive session roots"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn parallel_deletion_counts_the_last_hardlink_once() {
        let root = std::env::temp_dir().join(format!("cd-linked-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("0.dat");
        std::fs::write(&file, [7; 8193]).unwrap();
        let allocated = file_storage(&file, 0).unwrap().0;
        for i in 1..32 {
            std::fs::hard_link(&file, root.join(format!("{i}.dat"))).unwrap();
        }
        let result = permanent_delete_tree_cancelable(&root, &AtomicBool::new(false));
        assert!(result.root_removed);
        assert_eq!(result.deleted_files, 32);
        assert_eq!(result.processed_bytes, 32 * 8193);
        assert_eq!(result.deleted_bytes, allocated);
    }

    #[test]
    fn permanent_delete_tree_cancelable_stops_when_cancelled_and_accounts_hardlinks() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-permdel-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();

        let keep = base.join("keep.bin");
        let payload = vec![b'x'; 8192];
        std::fs::write(&keep, &payload).unwrap();

        let cancelled = AtomicBool::new(true);
        let aborted = permanent_delete_tree_cancelable(&keep, &cancelled);
        assert!(aborted.cancelled);
        assert_eq!(aborted.deleted_files, 0);
        assert!(keep.exists());

        #[cfg(windows)]
        {
            let link = base.join("link.bin");
            std::fs::hard_link(&keep, &link).unwrap();
            let active = AtomicBool::new(false);
            let first = permanent_delete_tree_cancelable(&link, &active);
            assert!(first.root_removed);
            assert_eq!(first.deleted_files, 1);
            assert_eq!(
                first.deleted_bytes, 0,
                "deleting one hardlink must not claim freed physical bytes"
            );
            assert!(keep.exists());

            let second = permanent_delete_tree_cancelable(&keep, &active);
            assert!(second.root_removed);
            assert_eq!(second.deleted_files, 1);
            assert!(second.deleted_bytes > 0);
            assert_eq!(first.processed_bytes + second.processed_bytes, 16384);
            let missing = permanent_delete_tree_cancelable(&keep, &active);
            assert!(!missing.root_removed);
            assert_eq!(missing.processed_bytes, 0);
            assert!(!keep.exists());
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
