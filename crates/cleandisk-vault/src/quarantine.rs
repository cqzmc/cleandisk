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

const COPY_HASH_BUF_SIZE: usize = 256 * 1024;
const SAME_VOLUME_TX_BATCH: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarantineReport {
    pub session_id: String,
    pub mode: VaultMode,
    pub moved_items: usize,
    pub skipped_items: usize,
    pub moved_bytes: u64,
    pub vault_root: String,
    pub skipped_reasons: Vec<String>,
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
    let mut moved_bytes = 0u64;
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
            let mut prepared: Vec<PreparedMove> = Vec::with_capacity(chunk.len());
            for (rule_id, orig, size_bytes) in chunk {
                let Ok(meta) = std::fs::symlink_metadata(orig) else {
                    skipped_items += 1;
                    skipped_reasons.push(format!("Absent: {}", orig.display()));
                    continue;
                };
                if is_reparse_or_symlink(&meta) {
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
                    size_bytes: *size_bytes,
                });
            }

            if prepared.is_empty() {
                continue;
            }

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
            let do_rename = |m: &PreparedMove, id: i64| match std::fs::rename(&m.orig, &m.dest) {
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
                        error: Some((format!("Skipped {}: {e}", m.orig.display()), mark_failed)),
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
                        }
                        skipped_items += 1;
                        skipped_reasons.push(reason);
                    }
                }
            }
            store.complete_items_batch(session_id, &completed_ids, &failed_ids)?;
        }

        if let Err(err) = crate::recovery_index::save_recovery_manifest(store, session_id) {
            skipped_reasons.push(format!("Recovery manifest could not be saved: {err}"));
        }
        return Ok(QuarantineReport {
            session_id: session_id.to_string(),
            mode,
            moved_items,
            skipped_items,
            moved_bytes,
            vault_root: primary_session_root.to_string_lossy().to_string(),
            skipped_reasons,
        });
    }

    for (rule_id, orig, size_bytes) in targets {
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
                skipped_items += 1;
                skipped_reasons.push(format!("Mkdir failed for {}: {e}", orig.display()));
                continue;
            }
        }

        let item_id = store.stage_item(
            session_id,
            rule_id,
            &orig.to_string_lossy(),
            &dest.to_string_lossy(),
            meta.is_dir(),
            *size_bytes,
        )?;
        let move_res = match mode {
            VaultMode::SameVolume => std::fs::rename(orig, &dest)
                .map(|()| *size_bytes)
                .map_err(|e| e.to_string()),
            VaultMode::CrossVolume => copy_verify_and_remove_source(orig, &dest, |bytes| {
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
                let recorded = if actual_bytes > 0 {
                    actual_bytes
                } else {
                    *size_bytes
                };
                store.complete_item(item_id, recorded)?;
                moved_items += 1;
                moved_bytes += recorded;
            }
            Err(reason) => {
                if path_is_absent(&dest) && orig.try_exists().unwrap_or(false) {
                    store.set_item_status(item_id, "move_failed")?;
                }
                skipped_items += 1;
                skipped_reasons.push(format!("Skipped {}: {reason}", orig.display()));
            }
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
        moved_bytes,
        vault_root: primary_session_root.to_string_lossy().to_string(),
        skipped_reasons,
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
        if !is_reparse_or_symlink(&meta) && meta.is_dir() == item.is_dir {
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
    let mut restored = 0usize;
    let mut failed = 0usize;
    let mut remaining_quarantined = 0usize;
    let mut errors = Vec::new();
    let mut alternate_path = None;

    for item in items {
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
            let mut name = dst.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".restored-{}", item.id));
            dst.set_file_name(name);
        }

        if !has_plain_cleanup_ancestry(&src) {
            failed += 1;
            remaining_quarantined += 1;
            errors.push(format!("Vault file missing: {}", item.vault_path));
            continue;
        }
        if rebuilt_index && !crate::recovery_index::verify_rebuilt_item(store, &item)? {
            failed += 1;
            remaining_quarantined += 1;
            errors.push(format!(
                "Archived item changed after index recovery: {}",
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
                    copy_verify_and_remove_source(&src, &dst, |_| Ok(())).map(|_| ())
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
            for root in &vault_roots {
                let _ = safe_remove_tree_no_follow(root);
            }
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
pub fn purge_session(
    store: &VaultStore,
    session_id: &str,
    force_override_cooling: bool,
) -> VaultResult<u64> {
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
    store.set_session_status(session_id, VaultStatus::Purging)?;
    for root in vault_roots {
        if root.try_exists().map_err(|source| VaultError::Io {
            path: root.display().to_string(),
            source,
        })? {
            safe_remove_tree_no_follow(&root)?;
        }
    }
    store.set_session_status(session_id, VaultStatus::Purged)?;
    let _ = crate::recovery_index::save_recovery_manifest(store, session_id);
    Ok(session.total_bytes)
}

/// Copies a file or directory tree without following symlinks/junctions, verifies every file's
/// BLAKE3 digest between source and destination, and ONLY THEN removes the source tree.
/// Uses single-pass streaming copy+hash (256 KiB buffer) and parallel verification to cut disk I/O.
fn copy_verify_and_remove_source(
    src: &Path,
    dst: &Path,
    verified: impl FnOnce(u64) -> Result<(), String>,
) -> Result<u64, String> {
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if is_reparse_or_symlink(&meta) {
        return Err("Refusing to cross-volume copy a reparse point/symlink".into());
    }
    if meta.is_dir() {
        ensure_supported_cross_volume_entry(src, &meta)?;
    }

    if meta.is_file() {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let (copied_bytes, dst_hash) = copy_and_verify_single_file(src, dst)?;
        verified(copied_bytes)?;
        // Re-verify source was not modified before removal without re-reading the vault copy
        let src_after =
            blake3_file(src).map_err(|e| format!("Hash failed on {}: {e}", src.display()))?;
        if src_after != dst_hash {
            return Err(format!(
                "Source modified during transfer: {}",
                src.display()
            ));
        }
        std::fs::remove_file(src).map_err(|e| e.to_string())?;
        return Ok(copied_bytes);
    }

    // Collect directory structure & files first (no reparse points allowed)
    std::fs::create_dir(dst).map_err(|e| e.to_string())?;
    let mut file_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut source_dirs = Vec::new();
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((cur_s, cur_d)) = stack.pop() {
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
            if is_reparse_or_symlink(&md) {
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

    // Single-pass stream-copy + BLAKE3 verify across up to 4 I/O workers
    let copy_results: Vec<(PathBuf, blake3::Hash, u64)> = if file_pairs.len() > 2 {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build();
        let run = || {
            file_pairs
                .par_iter()
                .map(|(sp, dp)| {
                    let (n, hash) = copy_and_verify_single_file(sp, dp)?;
                    Ok((sp.clone(), hash, n))
                })
                .collect::<Result<Vec<_>, String>>()
        };
        match pool {
            Ok(p) => p.install(run)?,
            Err(_) => run()?,
        }
    } else {
        let mut out = Vec::with_capacity(file_pairs.len());
        for (sp, dp) in &file_pairs {
            let (n, hash) = copy_and_verify_single_file(sp, dp)?;
            out.push((sp.clone(), hash, n));
        }
        out
    };

    let copied_bytes: u64 = copy_results.iter().map(|(_, _, n)| *n).sum();
    verified(copied_bytes)?;

    // Remove only the verified files (re-check source digest against verified vault hash; leaves new files intact).
    if copy_results.len() > 4 {
        copy_results
            .par_iter()
            .try_for_each(|(original, expected_hash, _)| {
                verify_source_matches_hash(original, *expected_hash)?;
                std::fs::remove_file(original).map_err(|e| e.to_string())
            })?;
    } else {
        for (original, expected_hash, _) in &copy_results {
            verify_source_matches_hash(original, *expected_hash)?;
            std::fs::remove_file(original).map_err(|e| e.to_string())?;
        }
    }

    for directory in source_dirs.iter().rev() {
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

fn copy_and_verify_single_file(src: &Path, dst: &Path) -> Result<(u64, blake3::Hash), String> {
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if !meta.is_file() || is_reparse_or_symlink(&meta) {
        return Err(format!("Cannot copy non-regular file: {}", src.display()));
    }
    ensure_supported_cross_volume_entry(src, &meta)?;
    let mut reader = File::open(src).map_err(|e| e.to_string())?;
    let mut writer = File::options()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| e.to_string())?;
    let mut hasher = blake3::Hasher::new();
    let total = with_copy_buf(|buf| -> Result<u64, String> {
        let mut total = 0u64;
        loop {
            let n = reader.read(buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        Ok(total)
    })?;
    let times = std::fs::FileTimes::new()
        .set_modified(meta.modified().map_err(|e| e.to_string())?)
        .set_accessed(meta.accessed().map_err(|e| e.to_string())?);
    writer.set_times(times).map_err(|e| e.to_string())?;
    drop(writer);
    let src_hash = hasher.finalize();
    let dst_meta = std::fs::symlink_metadata(dst).map_err(|e| e.to_string())?;
    if !dst_meta.is_file() || is_reparse_or_symlink(&dst_meta) {
        return Err(format!("Cannot verify non-regular file: {}", dst.display()));
    }
    let dst_hash =
        blake3_file(dst).map_err(|e| format!("Hash failed on {}: {e}", dst.display()))?;
    if src_hash != dst_hash {
        return Err(format!(
            "BLAKE3 mismatch between {} and {}",
            src.display(),
            dst.display()
        ));
    }
    Ok((total, dst_hash))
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

fn verify_source_matches_hash(src: &Path, expected_hash: blake3::Hash) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if !meta.is_file() || is_reparse_or_symlink(&meta) {
        return Err(format!(
            "Cannot verify a non-regular file: {}",
            src.display()
        ));
    }
    let current_hash =
        blake3_file(src).map_err(|e| format!("Hash failed on {}: {e}", src.display()))?;
    if current_hash != expected_hash {
        return Err(format!(
            "Source file changed before removal: {}",
            src.display()
        ));
    }
    Ok(())
}

fn blake3_file(p: &Path) -> std::io::Result<blake3::Hash> {
    let mut f = File::open(p)?;
    let mut hasher = blake3::Hasher::new();
    with_copy_buf(|buf| -> std::io::Result<()> {
        loop {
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

fn remove_file_clearing_readonly(path: &Path) -> VaultResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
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
                        Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => Ok(()),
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
        assert_eq!(std::fs::read(&source).unwrap(), b"recreated");
        assert_eq!(std::fs::read(&alternate).unwrap(), marker.as_bytes());

        drop(store);
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(alternate).unwrap();
        std::fs::remove_file(db).unwrap();
        std::fs::remove_dir(source_dir).unwrap();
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
    fn cross_volume_move_leaves_new_source_files_in_place() {
        let base =
            std::env::temp_dir().join(format!("cleandisk-copy-race-{}", uuid::Uuid::new_v4()));
        let source = base.join("source");
        let destination = base.join("vault");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("old.log"), b"verified").unwrap();
        let result = copy_verify_and_remove_source(&source, &destination, |_| {
            std::fs::write(source.join("new.log"), b"new data").map_err(|error| error.to_string())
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

        let err = purge_session(&store, "sess-001", false).expect_err("cooling lock must block");
        assert!(matches!(err, VaultError::CoolingLocked { .. }));

        let rb = rollback_session(&store, "sess-001").unwrap();
        assert_eq!(rb.restored_items, 1);
        assert_eq!(rb.failed_items, 0);
        assert_eq!(std::fs::read(&f1).unwrap(), b"hello");
        assert_eq!(std::fs::read(&f2).unwrap(), b"world!");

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
        let freed = purge_session(&store, "sess-purge", true).unwrap();
        assert_eq!(freed, 6);
        assert!(
            !root_c.exists() && !root_d.exists(),
            "purge must delete all per-drive session roots"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
