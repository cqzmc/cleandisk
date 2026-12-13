use chrono::{DateTime, Duration, Utc};
use cleandisk_core::reparse::read_reparse_target;
use cleandisk_core::volume::{normalize_drive_root, probe_volume_info};
use cleandisk_core::ReparseKind;
use cleandisk_safety::{detect_file_locks, LockingProcess, MutationLockGuard};
use cleandisk_vault::safe_remove_tree_no_follow;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use uuid::Uuid;

/// Six-stage safe Junction relocation state machine (synthesizing xfc-disk-doctor & CleanDisk lessons).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelocationStage {
    Init,
    Copied,
    Checked,
    Synced,
    Linked,
    Cleaning,
    RolledBack,
    Cleaned,
}

impl RelocationStage {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Copied => "copied",
            Self::Checked => "checked",
            Self::Synced => "synced",
            Self::Linked => "linked",
            Self::Cleaning => "cleaning",
            Self::RolledBack => "rolled_back",
            Self::Cleaned => "cleaned",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "copied" => Self::Copied,
            "checked" => Self::Checked,
            "synced" => Self::Synced,
            "linked" => Self::Linked,
            "cleaning" => Self::Cleaning,
            "rolled_back" => Self::RolledBack,
            "cleaned" => Self::Cleaned,
            _ => Self::Init,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelocationValidation {
    pub allowed: bool,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelocationJob {
    pub job_id: String,
    pub src_path: String,
    pub dst_path: String,
    pub bak_path: String,
    pub stage: RelocationStage,
    pub file_count: u64,
    pub total_bytes: u64,
    pub manifest_hash: String,
    pub last_message: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelocationStepReport {
    pub job: RelocationJob,
    pub blocked: bool,
    pub locking_processes: Vec<LockingProcess>,
    pub recent_writes: Vec<String>,
    pub unexpected_dst_files: Vec<String>,
    pub message: String,
}

/// Pre-flight guard before starting a 6-stage Junction relocation.
pub fn validate_relocation_request(src: &Path, dst: &Path) -> RelocationValidation {
    validate_relocation_paths(src, dst, true)
}

fn validate_relocation_paths(src: &Path, dst: &Path, new_job: bool) -> RelocationValidation {
    let mut blockers = Vec::new();
    let mut warnings = Vec::new();

    let normalized = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    let src_s = normalized(src);
    let dst_s = normalized(dst);

    if new_job && dst.exists() {
        blockers.push("Destination already exists. Choose a new folder.".into());
    }
    #[cfg(windows)]
    for (label, path) in [("Source", src), ("Destination", dst)] {
        use std::path::{Component, Prefix};
        let mut components = path.components();
        let drive_dir = matches!(components.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
            && components.next() == Some(Component::RootDir)
            && components.clone().next().is_some()
            && components.all(|c| {
                matches!(c, Component::Normal(name) if !name.to_string_lossy().ends_with(['.', ' '])
                && !name.to_string_lossy().contains(':'))
            });
        if !drive_dir {
            blockers.push(format!(
                "{label} must be an absolute local directory below a drive root."
            ));
            continue;
        }
        let raw = path.to_string_lossy();
        let protected_root = path.components().nth(2).is_some_and(|part| {
            ["ProgramData", "WindowsApps", "Config.Msi"]
                .iter()
                .any(|name| part.as_os_str().eq_ignore_ascii_case(name))
        });
        let (_, category) = cleandisk_core::classify_path_hint(&raw);
        if protected_root
            || cleandisk_core::is_system_protected_path(&raw)
            || matches!(
                category,
                cleandisk_core::RuleCategory::SystemCore
                    | cleandisk_core::RuleCategory::WindowsUpdate
            )
            || path
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case(".cleandiskvault"))
        {
            blockers.push(format!(
                "{label} is a protected system, installation or recovery folder."
            ));
        }
        if path.ancestors().any(|ancestor| {
            std::fs::symlink_metadata(ancestor).is_ok_and(|metadata| is_reparse_meta(&metadata))
        }) {
            blockers.push(format!(
                "{label} path contains a junction, symbolic link or cloud reparse point."
            ));
        }
    }

    #[cfg(windows)]
    match cleandisk_rules::load_builtin_packs() {
        Ok(packs) => {
            let config = cleandisk_rules::loader::collect_protection_config(&packs);
            let protector = cleandisk_safety::AppProtector::build(&config, true);
            for path in [src, dst] {
                if let cleandisk_safety::ProtectionVerdict::Blocked { reason } =
                    protector.check_path(&path.to_string_lossy())
                {
                    blockers.push(reason);
                }
            }
        }
        Err(error) => blockers.push(format!("Could not load relocation protections: {error}")),
    }

    if !src.is_dir() {
        blockers.push(format!(
            "Source directory does not exist: {}",
            src.display()
        ));
    } else if let Ok(md) = std::fs::symlink_metadata(src) {
        if is_reparse_meta(&md) {
            blockers.push("Source directory is already a Junction/Symlink.".into());
        }
    }

    if src_s.contains(r"\appdata\local\packages\") {
        blockers.push(
            "MSIX/UWP redirected AppData path detected: cross-volume Junctions fail with Windows Error 649. Use app launch flags or built-in settings instead."
                .into(),
        );
    }

    let cloud_path = |path: &str| {
        path.split('\\').any(|part| {
            ["onedrive", "dropbox", "nutstore"]
                .iter()
                .any(|name| part == *name || part.starts_with(&format!("{name} - ")))
        })
    };
    if cloud_path(&src_s) || cloud_path(&dst_s) {
        blockers.push(
            "Source or destination is inside a cloud-synced folder. Use the sync provider to move its contents."
                .into(),
        );
    }

    if src_s == dst_s
        || dst_s.starts_with(&format!("{src_s}\\"))
        || src_s.starts_with(&format!("{dst_s}\\"))
    {
        blockers.push("Source and destination directories must not overlap.".into());
    }

    #[cfg(windows)]
    for path in [src, dst] {
        let volume =
            normalize_drive_root(&path.to_string_lossy()).and_then(|root| probe_volume_info(&root));
        if !volume.is_some_and(|vol| {
            vol.drive_type == "Fixed" && vol.filesystem.eq_ignore_ascii_case("NTFS")
        }) {
            blockers.push(format!(
                "A fixed NTFS drive is required: {}",
                path.display()
            ));
        }
    }

    warnings.push(
        "Close the owning application completely before the `sync` and `link` stages; keep the `.bak` backup until you verify the app launches and writes normally."
            .into(),
    );

    RelocationValidation {
        allowed: blockers.is_empty(),
        warnings,
        blockers,
    }
}

pub struct RelocationStore {
    conn: Connection,
    db_path: PathBuf,
}

impl RelocationStore {
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(p) = db_path.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS relocation_jobs (
                job_id TEXT PRIMARY KEY,
                src_path TEXT NOT NULL,
                dst_path TEXT NOT NULL,
                bak_path TEXT NOT NULL,
                stage TEXT NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 0,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                manifest_hash TEXT NOT NULL DEFAULT '',
                last_message TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            ",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            db_path: db_path.to_path_buf(),
        })
    }

    pub fn create_job(&self, src: &Path, dst: &Path) -> Result<RelocationJob, String> {
        let validation = validate_relocation_request(src, dst);
        if !validation.allowed {
            return Err(format!(
                "Relocation validation failed: {}",
                validation.blockers.join(" | ")
            ));
        }

        let short_id = &Uuid::new_v4().to_string()[..8];
        let job_id = format!("reloc-{short_id}");
        let src_s = src.to_string_lossy().trim_end_matches('\\').to_string();
        let dst_s = dst.to_string_lossy().trim_end_matches('\\').to_string();
        let bak_s = format!("{src_s}.cleandisk-bak-{short_id}");
        let now = Utc::now();

        let job = RelocationJob {
            job_id: job_id.clone(),
            src_path: src_s,
            dst_path: dst_s,
            bak_path: bak_s,
            stage: RelocationStage::Init,
            file_count: 0,
            total_bytes: 0,
            manifest_hash: String::new(),
            last_message: "Validated and initialized".into(),
            created_at: now,
            updated_at: now,
        };
        self.upsert(&job)?;
        Ok(job)
    }

    pub fn list_jobs(&self) -> Result<Vec<RelocationJob>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT job_id, src_path, dst_path, bak_path, stage, file_count, total_bytes,
                        manifest_hash, last_message, created_at, updated_at
                 FROM relocation_jobs ORDER BY updated_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], row_to_job).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get_job(&self, job_id: &str) -> Result<RelocationJob, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT job_id, src_path, dst_path, bak_path, stage, file_count, total_bytes,
                        manifest_hash, last_message, created_at, updated_at
                 FROM relocation_jobs WHERE job_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(params![job_id]).map_err(|e| e.to_string())?;
        if let Some(r) = rows.next().map_err(|e| e.to_string())? {
            row_to_job(r).map_err(|e| e.to_string())
        } else {
            Err(format!("Relocation job '{job_id}' not found"))
        }
    }

    pub fn upsert(&self, job: &RelocationJob) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO relocation_jobs
                 (job_id, src_path, dst_path, bak_path, stage, file_count, total_bytes,
                  manifest_hash, last_message, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    job.job_id,
                    job.src_path,
                    job.dst_path,
                    job.bak_path,
                    job.stage.as_str(),
                    job.file_count as i64,
                    job.total_bytes as i64,
                    job.manifest_hash,
                    job.last_message,
                    job.created_at.to_rfc3339(),
                    job.updated_at.to_rfc3339(),
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Runs one stage of the 6-stage state machine: `copy` | `check` | `sync` | `link` | `rollback` | `cleanup`.
    pub fn run_stage(
        &self,
        job_id: &str,
        stage_name: &str,
    ) -> Result<RelocationStepReport, String> {
        let _lock = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
            .map_err(|e| e.to_string())?;
        let mut job = self.get_job(job_id)?;
        let src = PathBuf::from(&job.src_path);
        let dst = PathBuf::from(&job.dst_path);
        let bak = PathBuf::from(&job.bak_path);
        let stage = stage_name.to_ascii_lowercase();
        if matches!(stage.as_str(), "copy" | "sync" | "link" | "cleanup") {
            let retained = crate::retained::RetainedPaths::load(&self.db_path)?;
            if [&src, &dst, &bak]
                .iter()
                .any(|path| retained.overlaps(path))
            {
                return Err("Relocation overlaps a path marked Always keep".into());
            }
        }
        if matches!(stage.as_str(), "copy" | "check" | "sync" | "link")
            && !matches!(
                job.stage,
                RelocationStage::Linked | RelocationStage::Cleaning | RelocationStage::Cleaned
            )
        {
            let validation = validate_relocation_paths(&src, &dst, false);
            if !validation.allowed {
                return Err(validation.blockers.join(" | "));
            }
        }

        match stage.as_str() {
            "copy" => {
                if matches!(
                    job.stage,
                    RelocationStage::Linked | RelocationStage::Cleaning | RelocationStage::Cleaned
                ) {
                    return Err("Cannot run `copy` after directory has already been linked.".into());
                }
                if job.stage == RelocationStage::Init {
                    let (_, _, source_bytes) = scan_for_locks_and_writes(&src);
                    if let Some(volume) = normalize_drive_root(&job.dst_path).and_then(|root| probe_volume_info(&root)) {
                        if source_bytes > volume.free_bytes {
                            return Err(format!("Insufficient free space on {} ({} bytes needed).", volume.root, source_bytes));
                        }
                    }
                }
                let (files, bytes) = copy_tree_preserving_junctions(&src, &dst)?;
                job.stage = RelocationStage::Copied;
                job.file_count = files;
                job.total_bytes = bytes;
                job.last_message = format!("Copied {files} files ({bytes} bytes) preserving reparse points");
                job.updated_at = Utc::now();
                self.upsert(&job)?;
                Ok(RelocationStepReport {
                    message: job.last_message.clone(),
                    job,
                    blocked: false,
                    locking_processes: Vec::new(),
                    recent_writes: Vec::new(),
                    unexpected_dst_files: Vec::new(),
                })
            }
            "check" => {
                let (sample_files, recent_writes, src_bytes) = scan_for_locks_and_writes(&src);
                let refs: Vec<&Path> = sample_files.iter().map(|p| p.as_path()).collect();
                let locks = detect_file_locks(&refs);

                let mut space_blocker = None;
                if let Some(dst_root) = normalize_drive_root(&job.dst_path) {
                    if let Some(vol) = probe_volume_info(&dst_root) {
                        let required = (src_bytes as f64 * 1.15) as u64;
                        if vol.free_bytes < required && job.stage == RelocationStage::Init {
                            space_blocker = Some(format!(
                                "Insufficient free space on {}: need {} bytes, have {} bytes",
                                vol.root, required, vol.free_bytes
                            ));
                        }
                    }
                }

                let blocked = !locks.is_empty() || space_blocker.is_some();
                let msg = if let Some(sb) = space_blocker {
                    sb
                } else if !locks.is_empty() {
                    let names: Vec<String> = locks
                        .iter()
                        .map(|l| format!("{} (PID {})", l.app_name, l.pid))
                        .collect();
                    format!(
                        "BLOCKED: Close these processes before `sync`/`link`: {}",
                        names.join(", ")
                    )
                } else {
                    job.stage = RelocationStage::Checked;
                    format!(
                        "CHECK OK: 0 locked files ({} recent writes <5m; close app before `sync`)",
                        recent_writes.len()
                    )
                };
                job.last_message = msg.clone();
                job.updated_at = Utc::now();
                self.upsert(&job)?;
                Ok(RelocationStepReport {
                    job,
                    blocked,
                    locking_processes: locks,
                    recent_writes,
                    unexpected_dst_files: Vec::new(),
                    message: msg,
                })
            }
            "sync" => {
                if matches!(
                    job.stage,
                    RelocationStage::Linked | RelocationStage::Cleaning | RelocationStage::Cleaned
                ) {
                    return Err("Job is already linked.".into());
                }
                let (sample_files, _, _) = scan_for_locks_and_writes(&src);
                let refs: Vec<&Path> = sample_files.iter().map(|p| p.as_path()).collect();
                let locks = detect_file_locks(&refs);
                if !locks.is_empty() {
                    return Ok(RelocationStepReport {
                        job,
                        blocked: true,
                        locking_processes: locks,
                        recent_writes: Vec::new(),
                        unexpected_dst_files: Vec::new(),
                        message: "BLOCKED: App still holds open file handles; close completely before `sync`.".into(),
                    });
                }

                let (files, bytes) = copy_tree_preserving_junctions(&src, &dst)?;
                let (src_map, src_hash) = compute_tree_blake3_manifest(&src)?;
                let (dst_map, dst_hash) = compute_tree_blake3_manifest(&dst)?;

                // Catch target-only extra files (xfc-disk-doctor Pitfall #10!)
                let unexpected: Vec<String> = dst_map
                    .keys()
                    .filter(|k| !src_map.contains_key(*k))
                    .cloned()
                    .collect();
                if !unexpected.is_empty() {
                    return Ok(RelocationStepReport {
                        job,
                        blocked: true,
                        locking_processes: Vec::new(),
                        recent_writes: Vec::new(),
                        unexpected_dst_files: unexpected.clone(),
                        message: format!(
                            "BLOCKED: Destination contains {} unexpected extra files not in source. Review or use a clean destination.",
                            unexpected.len()
                        ),
                    });
                }
                if src_hash != dst_hash {
                    return Err(format!(
                        "BLAKE3 manifest mismatch after sync (src={src_hash}, dst={dst_hash}). Ensure app is fully closed and re-run `sync`."
                    ));
                }

                job.stage = RelocationStage::Synced;
                job.file_count = files;
                job.total_bytes = bytes;
                job.manifest_hash = src_hash.clone();
                job.last_message = format!(
                    "SYNC VERIFIED: {files} files 100% BLAKE3 identical (manifest {src_hash})"
                );
                job.updated_at = Utc::now();
                self.upsert(&job)?;
                Ok(RelocationStepReport {
                    message: job.last_message.clone(),
                    job,
                    blocked: false,
                    locking_processes: Vec::new(),
                    recent_writes: Vec::new(),
                    unexpected_dst_files: Vec::new(),
                })
            }
            "link" => {
                if job.stage != RelocationStage::Synced {
                    return Err("Must pass `sync` with 100% BLAKE3 verification before `link`.".into());
                }
                if bak.exists() {
                    return Err(format!("Backup path already exists: {}", bak.display()));
                }
                let (_, src_hash) = compute_tree_blake3_manifest(&src)?;
                let (_, dst_hash) = compute_tree_blake3_manifest(&dst)?;
                if src_hash != dst_hash || src_hash != job.manifest_hash {
                    return Err(
                        "Source or destination changed since `sync`! Re-run `sync` with app closed."
                            .into(),
                    );
                }

                // Atomic switch: rename src -> bak, create NTFS Junction src -> dst
                std::fs::rename(&src, &bak)
                    .map_err(|e| format!("Failed to rename source to .bak (still locked?): {e}"))?;

                if let Err(e) = create_ntfs_junction(&src, &dst) {
                    // Immediate automatic rollback if Junction creation fails!
                    let _ = std::fs::rename(&bak, &src);
                    return Err(format!("Junction creation failed (auto-rolled back): {e}"));
                }

                // Verify junction points to dst
                let verified = read_reparse_target(&src)
                    .map(|(k, t)| {
                        k == ReparseKind::Junction
                            && t.trim_end_matches('\\')
                                .eq_ignore_ascii_case(job.dst_path.trim_end_matches('\\'))
                    })
                    .unwrap_or(false);
                if !verified {
                    let _ = std::fs::remove_dir(&src);
                    let _ = std::fs::rename(&bak, &src);
                    return Err("Junction verification failed; auto-rolled back to original folder.".into());
                }

                job.stage = RelocationStage::Linked;
                job.last_message = format!(
                    "LINKED: {} -> {} (original kept at {} until you verify app and run `cleanup`)",
                    job.src_path, job.dst_path, job.bak_path
                );
                job.updated_at = Utc::now();
                self.upsert(&job)?;
                Ok(RelocationStepReport {
                    message: job.last_message.clone(),
                    job,
                    blocked: false,
                    locking_processes: Vec::new(),
                    recent_writes: Vec::new(),
                    unexpected_dst_files: Vec::new(),
                })
            }
            "rollback" => {
                if job.stage != RelocationStage::Linked {
                    return Err(format!(
                        "Rollback is only permitted in `linked` stage before `cleanup` starts (current stage: {:?}).",
                        job.stage
                    ));
                }
                if !bak.exists() {
                    return Err(format!("Backup directory missing: {}", bak.display()));
                }
                if !points_to_destination(&src, &dst) {
                    return Err("Source no longer points to the saved destination. Restore manually from the backup.".into());
                }
                // Non-recursively unlink the Junction at src (NEVER touches dst files!)
                std::fs::remove_dir(&src)
                    .map_err(|e| format!("Failed to unlink Junction {}: {e}", src.display()))?;
                std::fs::rename(&bak, &src)
                    .map_err(|e| format!("Failed to restore .bak to {}: {e}", src.display()))?;

                job.stage = RelocationStage::RolledBack;
                job.last_message =
                    "ROLLED BACK: Original directory restored; any post-switch files remain safely on target drive."
                        .into();
                job.updated_at = Utc::now();
                self.upsert(&job)?;
                Ok(RelocationStepReport {
                    message: job.last_message.clone(),
                    job,
                    blocked: false,
                    locking_processes: Vec::new(),
                    recent_writes: Vec::new(),
                    unexpected_dst_files: Vec::new(),
                })
            }
            "cleanup" => {
                if job.stage != RelocationStage::Linked && job.stage != RelocationStage::Cleaning {
                    return Err("Can only run `cleanup` after `link` has succeeded and app is verified.".into());
                }
                // Verify Junction and destination are still intact before destroying .bak!
                if !points_to_destination(&src, &dst)
                    || !std::fs::symlink_metadata(&dst).is_ok_and(|md| md.is_dir() && !is_reparse_meta(&md))
                    || bak.ancestors().any(|path| std::fs::symlink_metadata(path).is_ok_and(|md| is_reparse_meta(&md)))
                {
                    return Err(
                        "Safety abort: Junction at source or target directory is missing! Refusing to delete .bak."
                            .into(),
                    );
                }

                // Disable rollback permanently once cleanup begins (xfc-disk-doctor invariant!)
                job.stage = RelocationStage::Cleaning;
                job.updated_at = Utc::now();
                self.upsert(&job)?;

                if bak.exists() {
                    safe_remove_tree_no_follow(&bak).map_err(|e| e.to_string())?;
                }

                job.stage = RelocationStage::Cleaned;
                job.last_message = format!(
                    "CLEANUP COMPLETE: Removed .bak backup safely (Junction {} -> {} active).",
                    job.src_path, job.dst_path
                );
                job.updated_at = Utc::now();
                self.upsert(&job)?;
                Ok(RelocationStepReport {
                    message: job.last_message.clone(),
                    job,
                    blocked: false,
                    locking_processes: Vec::new(),
                    recent_writes: Vec::new(),
                    unexpected_dst_files: Vec::new(),
                })
            }
            other => Err(format!(
                "Unknown relocation stage '{other}'. Use: copy | check | sync | link | rollback | cleanup"
            )),
        }
    }
}

fn points_to_destination(source: &Path, destination: &Path) -> bool {
    matches!(read_reparse_target(source), Some((ReparseKind::Junction, target))
        if target.trim_end_matches('\\').eq_ignore_ascii_case(destination.to_string_lossy().trim_end_matches('\\')))
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<RelocationJob> {
    let parse_dt = |s: String| {
        DateTime::parse_from_rfc3339(&s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now())
    };
    Ok(RelocationJob {
        job_id: r.get(0)?,
        src_path: r.get(1)?,
        dst_path: r.get(2)?,
        bak_path: r.get(3)?,
        stage: RelocationStage::from_str(&r.get::<_, String>(4)?),
        file_count: r.get::<_, i64>(5)? as u64,
        total_bytes: r.get::<_, i64>(6)? as u64,
        manifest_hash: r.get(7)?,
        last_message: r.get(8)?,
        created_at: parse_dt(r.get(9)?),
        updated_at: parse_dt(r.get(10)?),
    })
}

/// Copies a directory tree while preserving internal Junctions as real NTFS Junctions
/// instead of dereferencing and duplicating gigabytes of external targets (xfc Pitfall #2!).
fn copy_tree_preserving_junctions(src: &Path, dst: &Path) -> Result<(u64, u64), String> {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];

    while let Some((cur_s, cur_d)) = stack.pop() {
        if std::fs::symlink_metadata(&cur_d)
            .is_ok_and(|meta| !meta.is_dir() || is_reparse_meta(&meta))
        {
            return Err(format!(
                "Destination contains an unexpected link or file: {}",
                cur_d.display()
            ));
        }
        std::fs::create_dir_all(&cur_d).map_err(|e| e.to_string())?;
        let rd = std::fs::read_dir(&cur_s).map_err(|e| e.to_string())?;
        for e in rd.flatten() {
            let sp = e.path();
            let dp = cur_d.join(e.file_name());
            let md = std::fs::symlink_metadata(&sp).map_err(|e| e.to_string())?;

            if is_reparse_meta(&md) {
                if let Some((ReparseKind::Junction, target)) = read_reparse_target(&sp) {
                    if target.is_empty() {
                        return Err(format!("Cannot resolve junction: {}", sp.display()));
                    }
                    if std::fs::symlink_metadata(&dp).is_err() {
                        create_ntfs_junction(&dp, Path::new(&target))?;
                    } else if !matches!(read_reparse_target(&dp), Some((ReparseKind::Junction, ref existing)) if existing.eq_ignore_ascii_case(&target))
                    {
                        return Err(format!(
                            "Destination junction does not match: {}",
                            dp.display()
                        ));
                    }
                } else {
                    return Err(format!("Unsupported cloud or link entry: {}", sp.display()));
                }
                continue;
            }

            if md.is_dir() {
                stack.push((sp, dp));
            } else if md.is_file() {
                // Skip identical size + mtime during incremental `sync`
                let needs_copy = match std::fs::symlink_metadata(&dp) {
                    Ok(dm) if !dm.is_file() || is_reparse_meta(&dm) => {
                        return Err(format!(
                            "Destination contains an unexpected entry: {}",
                            dp.display()
                        ));
                    }
                    Ok(dm) => dm.len() != md.len() || dm.modified().ok() != md.modified().ok(),
                    Err(_) => true,
                };
                if needs_copy {
                    std::fs::copy(&sp, &dp)
                        .map_err(|err| format!("Copy failed for {}: {err}", sp.display()))?;
                }
                files += 1;
                bytes += md.len();
            }
        }
    }
    Ok((files, bytes))
}

fn compute_tree_blake3_manifest(root: &Path) -> Result<(BTreeMap<String, String>, String), String> {
    let mut map = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(cur) = stack.pop() {
        let rd = std::fs::read_dir(&cur).map_err(|e| e.to_string())?;
        for e in rd.flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_ascii_lowercase();
            let md = std::fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
            if is_reparse_meta(&md) {
                let target = read_reparse_target(&p)
                    .map(|(_, t)| t.to_ascii_lowercase())
                    .unwrap_or_default();
                map.insert(rel, format!("reparse:{target}"));
                continue;
            }
            if md.is_dir() {
                stack.push(p);
            } else if md.is_file() {
                let h = hash_file_blake3(&p)?;
                map.insert(rel, h);
            }
        }
    }

    let mut combined = blake3::Hasher::new();
    for (k, v) in &map {
        combined.update(k.as_bytes());
        combined.update(b"=");
        combined.update(v.as_bytes());
        combined.update(b"\n");
    }
    let digest = combined.finalize().to_hex()[..16].to_string();
    Ok((map, digest))
}

fn hash_file_blake3(p: &Path) -> Result<String, String> {
    let mut f = File::open(p).map_err(|e| format!("Open failed {}: {e}", p.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn scan_for_locks_and_writes(root: &Path) -> (Vec<PathBuf>, Vec<String>, u64) {
    let recent_cut = SystemTime::from(Utc::now() - Duration::minutes(5));
    let mut lock_candidates = Vec::new();
    let mut recent = Vec::new();
    let mut seen_exts: HashSet<String> = HashSet::new();
    let mut bytes = 0u64;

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
            if is_reparse_meta(&md) {
                continue;
            }
            if md.is_dir() {
                stack.push(p);
            } else if md.is_file() {
                bytes += md.len();
                let ext = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_hot_ext = matches!(
                    ext.as_str(),
                    "db" | "sqlite"
                        | "sqlite3"
                        | "vscdb"
                        | "ost"
                        | "ldb"
                        | "log"
                        | "lock"
                        | "node"
                        | "dll"
                );
                if (is_hot_ext || seen_exts.insert(ext)) && lock_candidates.len() < 48 {
                    lock_candidates.push(p.clone());
                }
                if md.modified().map(|m| m >= recent_cut).unwrap_or(false) && recent.len() < 20 {
                    recent.push(p.to_string_lossy().to_string());
                }
            }
        }
    }
    (lock_candidates, recent, bytes)
}

fn is_reparse_meta(md: &std::fs::Metadata) -> bool {
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (md.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Creates a native Windows NTFS Directory Junction (`link_path -> target_path`)
/// directly via `DeviceIoControl(FSCTL_SET_REPARSE_POINT)` — zero shell/`mklink` dependency!
#[cfg(windows)]
pub fn create_ntfs_junction(link_path: &Path, target_path: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows::Win32::System::IO::DeviceIoControl;

    std::fs::create_dir(link_path).map_err(|e| {
        format!(
            "Failed to create junction mount dir {}: {e}",
            link_path.display()
        )
    })?;

    let target_abs = target_path
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string();
    let substitute = format!(r"\??\{target_abs}");
    let print_name = target_abs;

    let sub_u16: Vec<u16> = substitute.encode_utf16().collect();
    let prt_u16: Vec<u16> = print_name.encode_utf16().collect();

    let sub_bytes = (sub_u16.len() * 2) as u16;
    let prt_bytes = (prt_u16.len() * 2) as u16;
    let prt_offset = sub_bytes + 2; // +2 for UTF-16 NUL terminator
    let data_len: u16 = 8 + sub_bytes + 2 + prt_bytes + 2;

    let mut buf = Vec::with_capacity(8 + data_len as usize);
    // REPARSE_DATA_BUFFER header: ReparseTag (IO_REPARSE_TAG_MOUNT_POINT = 0xA0000003)
    buf.extend_from_slice(&0xA000_0003u32.to_le_bytes());
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
                                                // MountPointReparseBuffer
    buf.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
    buf.extend_from_slice(&sub_bytes.to_le_bytes());
    buf.extend_from_slice(&prt_offset.to_le_bytes());
    buf.extend_from_slice(&prt_bytes.to_le_bytes());
    for w in &sub_u16 {
        buf.extend_from_slice(&w.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
    for w in &prt_u16 {
        buf.extend_from_slice(&w.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());

    let wide_link: Vec<u16> = link_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_link.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| {
        let _ = std::fs::remove_dir(link_path);
        format!("CreateFileW on junction dir failed: {e}")
    })?;

    if handle == INVALID_HANDLE_VALUE {
        let _ = std::fs::remove_dir(link_path);
        return Err("INVALID_HANDLE_VALUE opening junction directory".into());
    }

    let mut returned = 0u32;
    let io_res = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buf.as_ptr() as *const c_void),
            buf.len() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }

    if let Err(e) = io_res {
        let _ = std::fs::remove_dir(link_path);
        return Err(format!("FSCTL_SET_REPARSE_POINT failed: {e}"));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn create_ntfs_junction(_link_path: &Path, _target_path: &Path) -> Result<(), String> {
    Err("NTFS Junctions are only supported on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_msix_and_onedrive_destination() {
        let res = validate_relocation_request(
            Path::new(r"C:\Users\dev\AppData\Local\Packages\OpenAI.Codex_123\LocalCache\Roaming"),
            Path::new(r"D:\Users\dev\OneDrive - Org\Codex"),
        );
        assert!(!res.allowed);
        assert!(res.blockers.iter().any(|b| b.contains("Error 649")));
        assert!(res.blockers.iter().any(|b| b.contains("cloud-synced")));
    }

    #[cfg(windows)]
    #[test]
    fn six_stage_relocation_link_rollback_and_cleanup_e2e() {
        let _test_guard = crate::test_mutation_guard();
        let base =
            std::env::temp_dir().join(format!("cleandisk-reloc-e2e-{}", uuid::Uuid::new_v4()));
        let src = base.join("app_data");
        let dst = base.join("moved_app_data");
        let external_target = base.join("external_output");
        let db_path = base.join("reloc.db");

        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&external_target).unwrap();
        std::fs::write(src.join("session.jsonl"), b"{\"msg\":\"hello\"}").unwrap();
        std::fs::write(external_target.join("important.png"), b"DO-NOT-DELETE").unwrap();

        // Create an internal Junction inside src (reproduces xfc Pitfall #1 & #2!)
        create_ntfs_junction(&src.join("linked_images"), &external_target).unwrap();

        let store = RelocationStore::open(&db_path).unwrap();
        let job = store.create_job(&src, &dst).unwrap();

        // Stage 1: copy (must preserve internal junction without duplicating external_target!)
        let r_copy = store.run_stage(&job.job_id, "copy").unwrap();
        assert_eq!(r_copy.job.stage, RelocationStage::Copied);
        assert!(read_reparse_target(&dst.join("linked_images")).is_some());

        // Stage 2: check
        let r_check = store.run_stage(&job.job_id, "check").unwrap();
        assert!(!r_check.blocked);
        assert_eq!(r_check.job.stage, RelocationStage::Checked);

        // Stage 3: sync + BLAKE3 verify
        let r_sync = store.run_stage(&job.job_id, "sync").unwrap();
        assert!(!r_sync.blocked);
        assert_eq!(r_sync.job.stage, RelocationStage::Synced);

        // Stage 4: atomic link
        let r_link = store.run_stage(&job.job_id, "link").unwrap();
        assert_eq!(r_link.job.stage, RelocationStage::Linked);
        assert!(src.join("session.jsonl").exists()); // readable transparently through Junction!

        // Stage 5: cleanup (.bak contains internal Junction -> MUST NOT delete external_target!)
        let r_clean = store.run_stage(&job.job_id, "cleanup").unwrap();
        assert_eq!(r_clean.job.stage, RelocationStage::Cleaned);
        assert_eq!(
            std::fs::read(external_target.join("important.png")).unwrap(),
            b"DO-NOT-DELETE"
        );
        // Clean up test junction before removing temp dir
        let _ = safe_remove_tree_no_follow(&base);
    }
}
