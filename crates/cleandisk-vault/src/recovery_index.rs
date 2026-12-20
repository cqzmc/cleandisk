//! Redundant recovery records kept beside the local state database.
use crate::db::VaultResult;
use crate::{VaultItem, VaultMode, VaultSession, VaultStatus, VaultStore};
use cleandisk_core::reparse::has_plain_cleanup_ancestry;
use cleandisk_core::volume::{normalize_drive_root, volume_guid};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

const FORMAT_VERSION: u16 = 1;
const MAX_MANIFEST_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct RecoveryManifest {
    version: u16,
    session: VaultSession,
    items: Vec<VaultItem>,
    volumes: BTreeMap<String, String>,
    #[serde(default)]
    identities: BTreeMap<i64, ArchiveIdentity>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct ArchiveIdentity {
    file_id: (u32, u64),
    modified: std::time::SystemTime,
    size: u64,
    is_dir: bool,
}

#[cfg(windows)]
fn archive_identity(path: &Path) -> Option<ArchiveIdentity> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let handle = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let meta = handle.metadata().ok()?;
    if cleandisk_core::reparse::is_cleanup_reparse(&meta) {
        return None;
    }
    Some(ArchiveIdentity {
        file_id: cleandisk_core::volume::query_windows_file_id(&handle)?,
        modified: meta.modified().ok()?,
        size: meta.len(),
        is_dir: meta.is_dir(),
    })
}

#[cfg(not(windows))]
fn archive_identity(_path: &Path) -> Option<ArchiveIdentity> {
    None
}

#[derive(Debug, Serialize)]
pub struct RebuiltRecoveryIndex {
    pub database_path: PathBuf,
    pub sessions: usize,
    pub items: usize,
    pub skipped_items: usize,
}

fn manifests_dir(database: &Path) -> PathBuf {
    database.with_file_name("vault-recovery")
}

fn safe_session_id(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 120
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn archive_root<'a>(path: &'a Path, session_id: &str) -> Option<&'a Path> {
    path.ancestors().find(|ancestor| {
        ancestor.file_name().is_some_and(|name| name == session_id)
            && ancestor
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == ".CleanDiskVault")
    })
}

pub(crate) fn save_recovery_manifest(store: &VaultStore, session_id: &str) -> Result<(), String> {
    if store
        .is_rebuilt_recovery_index()
        .map_err(|err| err.to_string())?
    {
        return Ok(());
    }
    if !safe_session_id(session_id) {
        return Err("Invalid recovery manifest session ID".into());
    }
    let directory = manifests_dir(&store.db_path);
    let destination = directory.join(format!("{session_id}.json"));
    let session = store
        .get_session(session_id)
        .map_err(|err| err.to_string())?;
    let items: Vec<_> = store
        .get_items(session_id)
        .map_err(|err| err.to_string())?
        .into_iter()
        .filter(|item| item.item_status == "quarantined")
        .collect();
    if session.status != VaultStatus::Active || items.is_empty() {
        if !directory.try_exists().map_err(|err| err.to_string())? {
            return Ok(());
        }
        if !has_plain_cleanup_ancestry(&directory) {
            return Err("Recovery manifests must be stored in an ordinary local directory".into());
        }
        return match fs::remove_file(destination) {
            Ok(()) => {
                let _ = fs::remove_dir(&directory);
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.to_string()),
        };
    }
    fs::create_dir_all(&directory).map_err(|err| err.to_string())?;
    if !has_plain_cleanup_ancestry(&directory) {
        return Err("Recovery manifests must be stored in an ordinary local directory".into());
    }
    let roots = items
        .iter()
        .flat_map(|item| [&item.orig_path, &item.vault_path])
        .filter_map(|path| normalize_drive_root(path))
        .map(|root| (root, ()))
        .collect::<BTreeMap<_, _>>();
    let mut volumes: BTreeMap<_, _> = roots
        .into_keys()
        .filter_map(|root| volume_guid(&root).map(|guid| (root, guid)))
        .collect();
    let mut identities = BTreeMap::new();
    if destination.try_exists().map_err(|err| err.to_string())? {
        let mut previous = read_manifest(&destination)?;
        if previous.version != FORMAT_VERSION || previous.session.session_id != session_id {
            return Err(
                "Existing recovery manifest belongs to a different format or session".into(),
            );
        }
        // Preserve the original evidence for untouched items during partial restore or purge.
        volumes.extend(previous.volumes);
        identities.extend(items.iter().filter_map(|item| {
            previous
                .identities
                .remove(&item.id)
                .map(|identity| (item.id, identity))
        }));
    } else {
        identities.extend(items.iter().filter_map(|item| {
            archive_identity(Path::new(&item.vault_path)).map(|identity| (item.id, identity))
        }));
    }
    let manifest = RecoveryManifest {
        version: FORMAT_VERSION,
        session,
        items,
        volumes,
        identities,
    };
    let pending = directory.join(format!("pending-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .open(&pending)
        .map_err(|err| err.to_string())?;
    let write = {
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, &mut file);
        serde_json::to_writer(&mut writer, &manifest)
            .map_err(|err| err.to_string())
            .and_then(|()| std::io::Write::flush(&mut writer).map_err(|err| err.to_string()))
    }
    .and_then(|()| file.sync_all().map_err(|err| err.to_string()));
    drop(file);
    let result =
        write.and_then(|()| fs::rename(&pending, destination).map_err(|err| err.to_string()));
    if result.is_err() {
        let _ = fs::remove_file(pending);
    }
    result
}

fn read_manifest(path: &Path) -> Result<RecoveryManifest, String> {
    let meta = fs::symlink_metadata(path).map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES || !has_plain_cleanup_ancestry(path) {
        return Err(
            "Recovery manifest must be an ordinary local file within the size limit".into(),
        );
    }
    let file = File::open(path).map_err(|err| err.to_string())?;
    serde_json::from_reader(std::io::BufReader::new(file)).map_err(|err| err.to_string())
}

fn verified_items(mut manifest: RecoveryManifest) -> Option<(RecoveryManifest, usize)> {
    if manifest.version != FORMAT_VERSION
        || manifest.session.status != VaultStatus::Active
        || manifest.session.mode == VaultMode::RecycleBin
        || !safe_session_id(&manifest.session.session_id)
    {
        return None;
    }
    let live_volumes: BTreeMap<_, _> = manifest
        .volumes
        .keys()
        .map(|root| (root.clone(), volume_guid(root)))
        .collect();
    let total = manifest.items.len();
    manifest.items.retain(|item| {
        if item.session_id != manifest.session.session_id || item.item_status != "quarantined" {
            return false;
        }
        let original = Path::new(&item.orig_path);
        let vault = Path::new(&item.vault_path);
        let Some(root) = archive_root(vault, &item.session_id) else {
            return false;
        };
        if !original.is_absolute()
            || original
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            || cleandisk_core::model::is_system_protected_path(&item.orig_path)
            || !vault
                .strip_prefix(root)
                .is_ok_and(|path| path.components().count() >= 2)
            || !has_plain_cleanup_ancestry(vault)
        {
            return false;
        }
        let matches_volume = |path: &str| {
            normalize_drive_root(path).is_some_and(|root| {
                manifest.volumes.get(&root).is_some_and(|expected| {
                    live_volumes.get(&root).and_then(|guid| guid.as_ref()) == Some(expected)
                })
            })
        };
        matches_volume(&item.orig_path)
            && matches_volume(&item.vault_path)
            && manifest.identities.get(&item.id).is_some_and(|expected| {
                expected.is_dir == item.is_dir
                    && (item.is_dir || expected.size == item.size_bytes)
                    && archive_identity(vault).as_ref() == Some(expected)
            })
    });
    let skipped = total - manifest.items.len();
    Some((manifest, skipped))
}

/// Consult the original evidence once per batch, including for the live database.
/// Older sessions without a manifest still use journal and path checks.
pub(crate) fn archive_check(
    store: &VaultStore,
    session_id: &str,
    resuming_purge: bool,
) -> VaultResult<impl Fn(&VaultItem, bool) -> bool> {
    let path = manifests_dir(&store.db_path).join(format!("{session_id}.json"));
    let invalid = |reason: String| crate::VaultError::Io {
        path: path.display().to_string(),
        source: std::io::Error::other(reason),
    };
    if !safe_session_id(session_id) {
        return Err(invalid("Invalid quarantine identifier".into()));
    }
    let mut expected = BTreeMap::new();
    let mut volumes = BTreeMap::new();
    if !store.is_rebuilt_recovery_index()?
        && path.try_exists().map_err(|e| invalid(e.to_string()))?
    {
        let mut manifest = read_manifest(&path).map_err(invalid)?;
        if manifest.version != FORMAT_VERSION || manifest.session.session_id != session_id {
            return Err(invalid("Unexpected recovery manifest".into()));
        }
        for item in manifest.items {
            expected.insert(
                item.id,
                (
                    item.orig_path,
                    item.vault_path,
                    manifest.identities.remove(&item.id),
                ),
            );
        }
        volumes = manifest.volumes;
    }
    Ok(move |item: &VaultItem, restoring: bool| {
        let matches_volume = |name: &str| {
            normalize_drive_root(name).is_none_or(|root| {
                volumes
                    .get(&root)
                    .is_none_or(|id| volume_guid(&root).as_ref() == Some(id))
            })
        };
        matches_volume(&item.vault_path)
            && (!restoring || matches_volume(&item.orig_path))
            && expected
                .get(&item.id)
                .is_none_or(|(orig, vault, identity)| {
                    item.orig_path == *orig
                        && item.vault_path == *vault
                        && identity.as_ref().is_none_or(|id| {
                            archive_identity(Path::new(vault)).is_some_and(|live| {
                                // Interrupted directory purges change the directory time.
                                live == *id
                                    || (!restoring
                                        && live.is_dir
                                        && id.is_dir
                                        && live.file_id == id.file_id
                                        && item.is_dir
                                        && resuming_purge)
                            })
                        })
                })
    })
}

pub(crate) fn verify_rebuilt_item(store: &VaultStore, item: &VaultItem) -> VaultResult<bool> {
    let stored: Option<(String, String, String)> = store.conn.query_row(
        "SELECT identity, original_volume, archive_volume FROM rebuilt_recovery_items WHERE item_id = ?1",
        [item.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    let Some((serialized, original_volume, archive_volume)) = stored else {
        return Ok(false);
    };
    let on_volume = |path: &str, expected: &str| {
        normalize_drive_root(path)
            .and_then(|root| volume_guid(&root))
            .as_deref()
            == Some(expected)
    };
    Ok(on_volume(&item.orig_path, &original_volume)
        && on_volume(&item.vault_path, &archive_volume)
        && serde_json::from_str::<ArchiveIdentity>(&serialized).is_ok_and(|identity| {
            archive_identity(Path::new(&item.vault_path)).as_ref() == Some(&identity)
        }))
}

/// Creates a separate vault SQLite index from completed manifests, without moving files.
pub fn rebuild_recovery_index(
    primary_database: &Path,
    output: &Path,
) -> Result<RebuiltRecoveryIndex, String> {
    let directory = manifests_dir(primary_database);
    if !has_plain_cleanup_ancestry(&directory) {
        return Err("No local recovery manifest directory was found".into());
    }
    let parent = output
        .parent()
        .ok_or("Choose an absolute output file path")?;
    if !output.is_absolute() || !has_plain_cleanup_ancestry(parent) {
        return Err("Choose a new database filename in an ordinary existing directory".into());
    }
    let mut manifests = BTreeMap::new();
    let mut skipped_items = 0usize;
    for file in fs::read_dir(directory).map_err(|err| err.to_string())? {
        let path = file.map_err(|err| err.to_string())?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        if let Some((manifest, skipped)) = verified_items(manifest) {
            skipped_items += skipped;
            if !manifest.items.is_empty() {
                manifests.insert(manifest.session.session_id.clone(), manifest);
            }
        }
    }
    if manifests.is_empty() {
        return Err("No verified archived items were found for a recovery index".into());
    }
    File::options()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|err| err.to_string())?;
    let store = VaultStore::open(output).map_err(|err| err.to_string())?;
    let transaction = store
        .conn
        .unchecked_transaction()
        .map_err(|err| err.to_string())?;
    transaction
        .execute_batch(
            "CREATE TABLE rebuilt_recovery_index (format_version INTEGER NOT NULL);
             CREATE TABLE rebuilt_recovery_items (
                item_id INTEGER PRIMARY KEY REFERENCES vault_items(id),
                identity TEXT NOT NULL, original_volume TEXT NOT NULL, archive_volume TEXT NOT NULL
             );",
        )
        .map_err(|err| err.to_string())?;
    transaction
        .execute(
            "INSERT INTO rebuilt_recovery_index VALUES (?1)",
            [FORMAT_VERSION],
        )
        .map_err(|err| err.to_string())?;
    let mut items = 0;
    for manifest in manifests.values() {
        let session = &manifest.session;
        let used = manifest
            .items
            .iter()
            .try_fold(0i64, |sum, item| {
                i64::try_from(item.size_bytes)
                    .ok()
                    .and_then(|size| sum.checked_add(size))
            })
            .ok_or("The archived size exceeds the recovery index limit")?;
        let mode = if session.mode == VaultMode::SameVolume {
            "same_volume"
        } else {
            "cross_volume"
        };
        let vault_root = archive_root(
            Path::new(&manifest.items[0].vault_path),
            &session.session_id,
        )
        .ok_or("The verified recovery session has no archive root")?
        .to_string_lossy();
        transaction.execute(
            "INSERT INTO vault_sessions (session_id, created_at, plan_hash, mode, vault_root,
              cooling_until, total_bytes, item_count, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active')",
            params![session.session_id, session.created_at.to_rfc3339(), session.plan_hash, mode,
                vault_root, session.cooling_until.to_rfc3339(), used, manifest.items.len() as i64],
        ).map_err(|err| err.to_string())?;
        for item in &manifest.items {
            transaction.execute(
                "INSERT INTO vault_items (session_id, rule_id, orig_path, vault_path, is_dir,
                 size_bytes, moved_at, item_status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'quarantined')",
                params![item.session_id, item.rule_id, item.orig_path, item.vault_path, item.is_dir,
                    item.size_bytes as i64, item.moved_at.to_rfc3339()],
            ).map_err(|err| err.to_string())?;
            let volume_for = |path: &str| {
                normalize_drive_root(path)
                    .and_then(|root| manifest.volumes.get(&root))
                    .ok_or("Verified item volume record was missing")
            };
            let evidence = serde_json::to_string(&manifest.identities[&item.id])
                .map_err(|err| err.to_string())?;
            transaction
                .execute(
                    "INSERT INTO rebuilt_recovery_items VALUES (?1, ?2, ?3, ?4)",
                    params![
                        transaction.last_insert_rowid(),
                        evidence,
                        volume_for(&item.orig_path)?,
                        volume_for(&item.vault_path)?
                    ],
                )
                .map_err(|err| err.to_string())?;
            items += 1;
        }
    }
    transaction.commit().map_err(|err| err.to_string())?;
    Ok(RebuiltRecoveryIndex {
        database_path: output.to_path_buf(),
        sessions: manifests.len(),
        items,
        skipped_items,
    })
}

#[cfg(all(test, windows))]
#[test]
fn rebuilds_one_verified_item_without_purging_unconfirmed_files() {
    let scratch = std::env::temp_dir().join(format!("cleandisk-rebuild-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&scratch).unwrap();
    let first = scratch.join("a.tmp");
    let second = scratch.join("b.tmp");
    let third = scratch.join("c.tmp");
    let fourth = scratch.join("d.tmp");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, b"second").unwrap();
    fs::write(&third, b"third").unwrap();
    fs::write(&fourth, b"fourth").unwrap();
    let primary = scratch.join("state.db");
    let store = VaultStore::open(&primary).unwrap();
    let session_id = "recovery-test";
    let report = crate::quarantine_paths_with_mode(
        &store,
        session_id,
        "fixture",
        VaultMode::CrossVolume,
        &scratch.join(".CleanDiskVault"),
        72,
        &[
            ("example".into(), first.clone(), 5),
            ("example".into(), second.clone(), 6),
            ("example".into(), third.clone(), 5),
            ("example".into(), fourth.clone(), 6),
        ],
    )
    .unwrap();
    assert_eq!(report.moved_items, 4, "{:?}", report.skipped_reasons);
    let archived = store.get_items(session_id).unwrap();
    let stored = |path: &Path| {
        archived
            .iter()
            .find(|item| Path::new(&item.orig_path) == path)
            .unwrap()
    };
    let replace = |item: &VaultItem, bytes: &[u8]| {
        fs::remove_file(&item.vault_path).unwrap();
        fs::write(&item.vault_path, bytes).unwrap();
    };
    replace(stored(&second), b"forged");
    let partial =
        crate::rollback_session_items(&store, session_id, Some(&[stored(&fourth).id])).unwrap();
    assert_eq!(partial.restored_items, 1);
    assert!(partial.errors.is_empty(), "{:?}", partial.errors);
    drop(store);
    fs::write(&primary, b"synthetic corrupted SQLite file").unwrap();

    let output = scratch.join("recovered.db");
    let rebuilt = rebuild_recovery_index(&primary, &output).unwrap();
    assert_eq!(
        (rebuilt.sessions, rebuilt.items, rebuilt.skipped_items),
        (1, 2, 1)
    );
    let recovery = VaultStore::open(&output).unwrap();
    assert!(crate::purge_session(&recovery, session_id, true).is_err());
    replace(stored(&third), b"other");
    let restored = crate::rollback_session(&recovery, session_id).unwrap();
    assert_eq!((restored.restored_items, restored.failed_items), (1, 1));
    assert_eq!(fs::read(first).unwrap(), b"first");
    assert_eq!(fs::read(fourth).unwrap(), b"fourth");
    assert!(Path::new(&stored(&second).vault_path).is_file());
    assert!(Path::new(&stored(&third).vault_path).is_file());
    assert_eq!(
        fs::read(primary).unwrap(),
        b"synthetic corrupted SQLite file"
    );
    drop(recovery);
    crate::safe_remove_tree_no_follow(&scratch).unwrap();
}
