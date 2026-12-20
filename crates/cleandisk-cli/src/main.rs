use clap::{Parser, Subcommand};
use cleandisk_core::{
    default_db_path, list_volumes, probe_user_and_programdata_reparse_edges, scan_path,
    ReparseGraph, ScanOptions, SnapshotStore,
};
use cleandisk_ops::{
    audit_windows_installer_msi, compact_vhdx_disk, dehydrate_onedrive_folder,
    delete_user_profile_safe, execute_approved_plan, get_guard_task_status, inspect_im_storage,
    inspect_ms365_and_profiles, inspect_windows_upgrade_state, inspect_wsl_vhdx_disks,
    install_guard_task, render_markdown_report, run_dism_cleanup, run_guard_cycle,
    scan_orphaned_leftovers, uninstall_guard_task, ExecutePlanRequest, RelocationStore,
};
use cleandisk_rules::{discover_generic_candidates, evaluate_rules_readonly, load_all_packs};
use cleandisk_safety::{
    infer_required_closed_processes, merge_required_closed_processes, sweep_electron_apps,
    AppProtector, AsarHealthStatus, CleanActionItem, CleanPlan, ProtectionVerdict,
};
use cleandisk_vault::{
    check_recycle_bin_quota, list_user_recycle_bin, purge_recycle_bin_entries, purge_session,
    rollback_session_items, VaultMode, VaultStore,
};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "cleandisk",
    version,
    about = "Safe, fast, rollback-first Windows disk analyzer, cleaner & relocator (CLI)"
)]
struct Cli {
    /// Emit machine-readable JSON (friendly for scripts and AI Agents)
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List available local volumes and free space
    Volumes,
    /// Read-only parallel scan with physical On-Disk vs Apparent & OneDrive placeholder accounting
    Scan {
        #[arg(default_value = "C:\\")]
        path: String,
        #[arg(long, default_value_t = 4)]
        depth: u32,
        #[arg(long)]
        save: bool,
    },
    /// Compare the latest two saved snapshots to explain net disk consumption
    Diff,
    /// Validate and list all built-in and user custom TOML rule packs
    Rules,
    /// Generate a read-only cleanup plan with SHA-256 ApprovalHash (deletes nothing)
    Plan {
        #[arg(default_value = "C:")]
        volume: String,
        /// Run deep generic volume discovery (Rust/dev artifacts, venvs, worktrees, installers)
        #[arg(long)]
        full: bool,
        /// Optional file path to save Plan JSON for two-phase `execute`
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Execute a previously generated Plan JSON using its exact SHA-256 ApprovalHash
    Execute {
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        approve: String,
        /// Track: same-volume | cross-volume | recycle-bin | permanent-delete (irreversible)
        #[arg(long, default_value = "same-volume")]
        track: String,
        /// Target drive when --track cross-volume (e.g. D:\)
        #[arg(long)]
        vault_drive: Option<String>,
        #[arg(long, default_value_t = 72)]
        cooling_hours: i64,
        /// Required unless previewing. Use the token from the same plan and options within 10 minutes.
        #[arg(long, required_unless_present = "dry_run", conflicts_with = "dry_run")]
        preflight_token: Option<String>,
        /// Preview the expanded targets without modifying them and print a fresh preflight token.
        #[arg(long)]
        dry_run: bool,
    },
    /// Sweep installed Electron apps and verify app.asar.unpacked integrity
    VerifyApps,
    /// Read-only Microsoft 365 & Windows multi-account audit
    Accounts,
    /// Safely dehydrate cold local OneDrive files back to 0-byte cloud placeholders (zero data loss)
    Dehydrate {
        path: PathBuf,
        #[arg(long, default_value_t = 30)]
        min_age_days: u64,
        #[arg(long)]
        dry_run: bool,
    },
    /// Official Windows DISM WinSxS component cleanup (requires Administrator)
    Dism {
        #[arg(long)]
        reset_base: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect Windows.old rollback window & upgrade leftovers
    UpgradeState,
    /// Strictly read-only C:\Windows\Installer product & orphan MSI/MSP audit
    MsiAudit,
    /// Safely delete an unloaded non-system Windows user profile via DeleteProfileW
    DeleteProfile {
        #[arg(long)]
        sid: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect, roll back, or purge Quarantine Vault sessions
    Vault {
        /// Inspect or restore from a separately rebuilt vault index.
        #[arg(long)]
        recovery_index: Option<PathBuf>,
        #[command(subcommand)]
        action: VaultCommands,
    },
    /// Inspect Recycle Bin quota & $I* binary index entries or surgically purge selected entries
    Recycle {
        #[command(subcommand)]
        action: RecycleCommands,
    },
    /// 6-stage safe NTFS Junction relocation state machine
    Relocate {
        #[command(subcommand)]
        action: RelocateCommands,
    },
    /// Lightweight anti-recurrence Guard (DiagOutputDir ETL / Temp) & Task Scheduler installer
    Guard {
        #[command(subcommand)]
        action: GuardCommands,
    },
    /// Read-only storage audit for Chinese IM apps (WeChat, xwechat, WXWork, QQ/NTQQ, DingTalk, Feishu)
    ImAudit,
    /// Inspect and safely compact WSL2 / Docker Desktop ext4.vhdx virtual disks (read-only mount)
    Vhdx {
        #[command(subcommand)]
        action: VhdxCommands,
    },
    /// Read-only detector for orphaned IDE workspaceStorage, old JetBrains versions & AppData leftovers
    Orphans {
        /// Also run heuristic unowned AppData / ProgramData audit (Review tier)
        #[arg(long)]
        include_review: bool,
    },
    /// Export full diagnostic report as Markdown or JSON
    ExportReport {
        #[arg(long, default_value = "md")]
        format: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum VaultCommands {
    List,
    /// Build a new recovery database using the archived manifests.
    RebuildIndex {
        #[arg(long)]
        output: PathBuf,
    },
    Items {
        session_id: String,
    },
    Rollback {
        session_id: String,
        #[arg(long, value_delimiter = ',')]
        items: Option<Vec<i64>>,
    },
    Purge {
        session_id: String,
        #[arg(long)]
        force_cooling: bool,
    },
}

#[derive(Subcommand)]
enum RecycleCommands {
    Quota {
        #[arg(default_value = "C:")]
        drive: String,
    },
    List {
        #[arg(default_value = "C:")]
        drive: String,
    },
    Purge {
        /// Exact `$I*` index paths returned by `recycle list`
        #[arg(required = true)]
        index_paths: Vec<String>,
    },
}

#[derive(Subcommand)]
enum RelocateCommands {
    List,
    Create {
        src: PathBuf,
        dst: PathBuf,
    },
    Run {
        job_id: String,
        /// copy | check | sync | link | rollback | cleanup
        #[arg(long)]
        stage: String,
    },
}

#[derive(Subcommand)]
enum GuardCommands {
    /// Check known caches and record an estimate without moving files.
    Check {
        /// Scan only when the system volume is low on space.
        #[arg(long)]
        low_space: bool,
        #[arg(long = "isolate-etl-v1", conflicts_with = "low_space")]
        isolate_etl: bool,
    },
    Run {
        #[arg(long)]
        dry_run: bool,
        /// Explicitly authorize quarantine of the built-in maintenance allowlist.
        #[arg(long, conflicts_with = "dry_run")]
        quarantine: bool,
    },
    Status,
    Install {
        #[arg(long, default_value_t = 168)]
        hours: u32,
        #[arg(long)]
        low_space: bool,
        #[arg(long, conflicts_with = "low_space")]
        isolate_etl: bool,
    },
    Uninstall,
}

#[derive(Subcommand)]
enum VhdxCommands {
    List,
    Compact {
        path: PathBuf,
        /// Allow executing `wsl.exe --shutdown` and waiting up to 15s for handles to release
        #[arg(long)]
        allow_shutdown: bool,
        #[arg(long)]
        dry_run: bool,
    },
}

#[test]
fn execute_requires_exactly_one_of_preview_or_token() {
    let args = [
        "cleandisk",
        "execute",
        "--plan",
        "fixture.json",
        "--approve",
        "hash",
    ];
    let parse = |extra: &[&str]| Cli::try_parse_from(args.into_iter().chain(extra.iter().copied()));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--dry-run"]).is_ok());
    assert!(parse(&["--preflight-token", "token"]).is_ok());
    assert!(parse(&["--dry-run", "--preflight-token", "token"]).is_err());
}

fn user_rules_dir() -> Option<PathBuf> {
    Some(cleandisk_rules::loader::user_rules_dir_path())
}

fn main() {
    #[cfg(windows)]
    {
        let mut raw_args = std::env::args().skip(1);
        if raw_args.next().as_deref() == Some("--elevated-compact-vhdx") {
            let (Some(vhdx_path), Some(pipe)) = (raw_args.next(), raw_args.next()) else {
                std::process::exit(2);
            };
            let allow_shutdown = raw_args.next().as_deref() == Some("--shutdown-wsl");
            let code =
                if cleandisk_ops::write_elevated_vhdx_compact(&vhdx_path, &pipe, allow_shutdown)
                    .is_ok()
                {
                    0
                } else {
                    3
                };
            std::process::exit(code);
        }
    }

    let cli = Cli::parse();
    if let Err(err) = run(cli) {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Commands::Volumes => {
            let vols = list_volumes();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&vols)?);
            } else {
                println!(
                    "{:<6} {:<8} {:<10} {:>10} {:>10} {:>7}",
                    "Drive", "FS", "Type", "Used", "Free", "Free%"
                );
                for v in vols {
                    println!(
                        "{:<6} {:<8} {:<10} {:>10} {:>10} {:>6.1}%",
                        v.root,
                        v.filesystem,
                        v.drive_type,
                        fmt_bytes(v.used_bytes),
                        fmt_bytes(v.free_bytes),
                        v.free_percent
                    );
                }
            }
        }
        Commands::Scan { path, depth, save } => {
            let opts = ScanOptions {
                root_path: path,
                max_stored_depth: depth,
                ..ScanOptions::default()
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let snap = scan_path(opts, cancel, None)?;
            if save {
                let store = SnapshotStore::open(&default_db_path())?;
                store.save_snapshot(&snap)?;
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!(
                    "=== CleanDisk Read-Only Scan ({:.2}s, {} files, {} dirs) ===",
                    snap.duration_ms as f64 / 1000.0,
                    snap.total_files,
                    snap.total_dirs
                );
                if let Some(v) = &snap.volume {
                    println!(
                        "Volume {}  Used: {} / {}  Free: {} ({:.1}%)",
                        v.root,
                        fmt_bytes(v.used_bytes),
                        fmt_bytes(v.total_bytes),
                        fmt_bytes(v.free_bytes),
                        v.free_percent
                    );
                }
                println!(
                    "Measured On-Disk: {} | Apparent: {} | Cloud-Only (0B local): {} | NTFS Gap: {} | Inaccessible Dirs: {}",
                    fmt_bytes(snap.accounting.measured_ondisk_bytes),
                    fmt_bytes(snap.accounting.measured_apparent_bytes),
                    fmt_bytes(snap.accounting.cloud_only_apparent_bytes),
                    fmt_signed_bytes(snap.accounting.ntfs_gap_bytes),
                    snap.accounting.inaccessible_dirs,
                );
                println!("\nTop Directories (Depth 1):");
                for d in snap.dirs.iter().filter(|d| d.depth == 1).take(12) {
                    println!(
                        "  [{:?}] {:>10} on-disk ({:>10} apparent)  {}",
                        d.risk_hint,
                        fmt_bytes(d.ondisk_bytes),
                        fmt_bytes(d.apparent_bytes),
                        d.path
                    );
                }
                if save {
                    println!("\nSaved snapshot ID: {}", snap.id);
                }
            }
        }
        Commands::Diff => {
            let store = SnapshotStore::open(&default_db_path())?;
            let list = store.list_summaries(2)?;
            if list.len() < 2 {
                println!(
                    "Need at least 2 saved snapshots. Run `cleandisk scan C:\\ --save` first."
                );
                return Ok(());
            }
            let diff = store.recent_diff(&list[0].root_path, 15)?;
            if diff.is_none() && !cli.json {
                println!("Baseline only. Scan the same volume and folder again with the same permissions.");
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&diff)?);
            } else if let Some(d) = diff {
                println!("=== Net Growth Diff ===");
                println!(
                    "{} to {} | Unlisted: {} | Unread directories: {}",
                    d.base_scanned_at,
                    d.current_scanned_at,
                    fmt_signed_bytes(d.unattributed_bytes),
                    d.inaccessible_dirs
                );
                println!(
                    "Free space change: {} | Measured On-Disk change: {}",
                    fmt_signed_bytes(d.free_space_delta_bytes),
                    fmt_signed_bytes(d.measured_ondisk_delta_bytes)
                );
                for g in d.top_growers {
                    println!("  +{:>9}  {}", fmt_bytes(g.delta_bytes as u64), g.path);
                }
                for g in d.top_shrinkers {
                    println!(
                        "  -{:>9}  {}",
                        fmt_bytes(g.delta_bytes.unsigned_abs()),
                        g.path
                    );
                }
            }
        }
        Commands::Rules => {
            let packs = load_all_packs(user_rules_dir().as_deref())?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&packs)?);
            } else {
                for p in &packs {
                    println!("[{}] {} ({} rules)", p.pack_id, p.name_zh, p.rules.len());
                    for r in &p.rules {
                        println!("   - {:<28} [{:?}] {:?}", r.id, r.tier, r.action);
                    }
                }
            }
        }
        Commands::Plan { volume, full, out } => {
            let packs = load_all_packs(user_rules_dir().as_deref())?;
            let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
            let protector = AppProtector::build(&prot_cfg, true);
            let mut edges = SnapshotStore::open(&default_db_path())
                .and_then(|store| store.latest_drive_reparse_edges())
                .unwrap_or_default();
            edges.extend(cleandisk_core::probe_user_and_programdata_reparse_edges());
            let graph = cleandisk_core::ReparseGraph::from_edges(edges);
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut summary = cleandisk_rules::evaluate_rules_readonly_with_graph::<
                fn(cleandisk_rules::EvaluationProgress),
                _,
            >(
                &packs,
                Some(&volume),
                &cancel,
                &graph,
                |p| matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }),
                None,
            );
            if full {
                let existing: Vec<String> = summary
                    .candidates
                    .iter()
                    .flat_map(|c| c.matched_paths.iter().cloned())
                    .collect();
                let generic_hits =
                    discover_generic_candidates::<_, fn(cleandisk_rules::EvaluationProgress)>(
                        &volume,
                        &existing,
                        9,
                        &graph,
                        |p| matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }),
                        &cancel,
                        0,
                        1,
                        summary.candidates.len(),
                        0,
                        None,
                    );
                if !generic_hits.is_empty() {
                    summary.candidates.extend(generic_hits);
                }
                let vol_norm = volume.trim().trim_end_matches('\\').to_ascii_lowercase();
                let vol_prefix_slash = format!("{vol_norm}\\");
                let matched_vhdx: Vec<_> = cleandisk_ops::inspect_wsl_vhdx_disks()
                    .into_iter()
                    .filter(|d| {
                        d.ondisk_bytes >= 256 * 1024 * 1024
                            && d.vhdx_path
                                .replace('/', "\\")
                                .to_ascii_lowercase()
                                .starts_with(&vol_prefix_slash)
                    })
                    .collect();
                if !matched_vhdx.is_empty()
                    && !summary
                        .candidates
                        .iter()
                        .any(|c| c.rule_id == "dev-wsl2-docker-vhdx")
                {
                    let total_bytes: u64 = matched_vhdx.iter().map(|d| d.ondisk_bytes).sum();
                    summary.candidates.push(cleandisk_rules::CandidateMatch {
                        rule_id: "dev-wsl2-docker-vhdx".into(),
                        exclude_patterns: Vec::new(),
                        pack_id: "dev-toolchains".into(),
                        name_en: "WSL2 / Docker Virtual Disks".into(),
                        name_zh: "WSL2 / Docker 虚拟磁盘".into(),
                        tier: cleandisk_core::RiskTier::L3,
                        category: cleandisk_core::RuleCategory::DevToolchain,
                        action: cleandisk_rules::RuleAction::InAppGuideOnly,
                        rebuild_cost: cleandisk_rules::RebuildCost::Irreversible,
                        matched_paths: matched_vhdx.iter().map(|d| d.vhdx_path.clone()).collect(),
                        matched_path_sizes: matched_vhdx.iter().map(|d| d.ondisk_bytes).collect(),
                        eligible_bytes: total_bytes,
                        eligible_files: matched_vhdx.len() as u64,
                        min_age_minutes: None,
                        min_age_days: None,
                        need_admin: false,
                        guard_eligible: false,
                        recommended: false,
                        opt_in_only: true,
                        required_closed_processes: Vec::new(),
                        description_en: "Safe zero-block compaction via CleanDisk VHDX tool."
                            .into(),
                        description_zh: "可通过 CleanDisk 虚拟磁盘压缩工具只读安全收缩。".into(),
                    });
                }
                summary.candidates.sort_by(|a, b| {
                    b.eligible_bytes
                        .cmp(&a.eligible_bytes)
                        .then_with(|| a.rule_id.cmp(&b.rule_id))
                });
                summary.refresh_totals();
            }
            let retained = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?;

            let mut actions = Vec::new();
            for c in &summary.candidates {
                if c.recommended && !retained.rule_disabled(&c.rule_id) {
                    for (index, p) in c.matched_paths.iter().enumerate() {
                        if matches!(protector.check_path(p), ProtectionVerdict::Allowed)
                            && !retained.overlaps(std::path::Path::new(p))
                        {
                            let required_closed_processes = if c.pack_id == "generic-discovery" {
                                infer_required_closed_processes(p)
                            } else {
                                merge_required_closed_processes(&c.required_closed_processes, p)
                            };
                            actions.push(CleanActionItem {
                                rule_id: c.rule_id.clone(),
                                path: p.clone(),
                                tier: c.tier,
                                action: c.action,
                                estimated_bytes: c
                                    .matched_path_sizes
                                    .get(index)
                                    .copied()
                                    .unwrap_or_default(),
                                estimated_files: if c.matched_paths.len() == 1 {
                                    c.eligible_files
                                } else {
                                    0
                                },
                                need_admin: c.need_admin,
                                min_age_minutes: c.min_age_minutes,
                                min_age_days: c.min_age_days,
                                exclude_patterns: c.exclude_patterns.clone(),
                                required_closed_processes,
                            });
                        }
                    }
                }
            }
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
            let plan = CleanPlan::build(stamp, actions);

            if let Some(out_path) = &out {
                std::fs::write(out_path, serde_json::to_string_pretty(&plan)?)?;
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "summary": summary,
                        "plan": plan,
                        "protected_installed_apps": protector.installed_app_root_count(),
                    }))?
                );
            } else {
                println!(
                    "=== Read-Only Plan (Protected App Roots: {}) ===",
                    protector.installed_app_root_count()
                );
                println!("ApprovalHash: {}", plan.approval_hash);
                for c in summary.candidates.iter().take(20) {
                    println!(
                        "  [{:?}] {:>10} ({:>6} files) {:<28} {:?}",
                        c.tier,
                        fmt_bytes(c.eligible_bytes),
                        c.eligible_files,
                        c.rule_id,
                        c.action
                    );
                }
                if let Some(out_path) = out {
                    println!("\nPlan saved to: {}", out_path.display());
                    println!(
                        "Preview with: cleandisk execute --dry-run --plan \"{}\" --approve {}",
                        out_path.display(),
                        plan.approval_hash
                    );
                }
            }
        }
        Commands::Execute {
            plan,
            approve,
            track,
            vault_drive,
            cooling_hours,
            preflight_token,
            dry_run,
        } => {
            let raw = std::fs::read_to_string(&plan)?;
            let parsed: CleanPlan = serde_json::from_str(&raw)?;
            let track_mode = match track.to_ascii_lowercase().as_str() {
                "cross-volume" | "cross_volume" => VaultMode::CrossVolume,
                "recycle-bin" | "recycle_bin" => VaultMode::RecycleBin,
                "permanent-delete" | "permanent_delete" => VaultMode::PermanentDelete,
                "same-volume" | "same_volume" => VaultMode::SameVolume,
                _ => return Err(format!("Unknown cleanup track: {track}").into()),
            };

            let store = SnapshotStore::open(&default_db_path())?;
            let mut edges = store.latest_drive_reparse_edges().unwrap_or_default();
            edges.extend(probe_user_and_programdata_reparse_edges());
            let reparse_graph = ReparseGraph::from_edges(edges);

            let res = execute_approved_plan(
                ExecutePlanRequest {
                    expected_preflight: preflight_token,
                    plan: parsed,
                    approval_hash: approve,
                    track_mode,
                    cross_vault_drive: vault_drive,
                    cooling_hours: Some(cooling_hours),
                    dry_run,
                    run_post_health_check: !dry_run,
                },
                &reparse_graph,
                None,
                None,
            )?;

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!(
                    "=== {} (session={}, track={:?}) ===",
                    if res.dry_run {
                        "Preview"
                    } else {
                        "Execution Complete"
                    },
                    res.session_id,
                    res.track_mode
                );
                println!(
                    "{}: {} items ({}) | Skipped: {} | Failed: {} | Unverified: {} | Broken Electron Apps: {}",
                    if res.dry_run {
                        "Would process"
                    } else {
                        "Processed"
                    },
                    res.total_moved_items,
                    fmt_bytes(res.total_bytes_processed),
                    res.total_skipped_items.saturating_sub(res.total_failed_items),
                    res.total_failed_items,
                    res.total_unverified_items,
                    res.broken_electron_apps
                );
                if res.dry_run {
                    for row in &res.space_estimate {
                        println!(
                            "{} estimated immediate gain {} | Still shared {} | Unknown files {}",
                            row.root,
                            fmt_bytes(row.immediate_bytes),
                            fmt_bytes(row.shared_bytes),
                            row.unknown_files
                        );
                    }
                }
                for row in &res.volume_space {
                    let display =
                        |v: Option<u64>| v.map(fmt_bytes).unwrap_or_else(|| "unknown".into());
                    println!(
                        "{} observed free space {} -> {}",
                        row.root,
                        display(row.before),
                        display(row.after)
                    );
                }
                if let Some(token) = &res.preflight_token {
                    println!("After review, replace --dry-run with --preflight-token {token} (valid for 10 minutes)");
                }
                if res.rollback_recommended {
                    println!(
                        "WARNING: Post-flight health check detected broken app! Run: cleandisk vault rollback {}",
                        res.session_id
                    );
                }
            }
        }
        Commands::VerifyApps => {
            let reports = sweep_electron_apps(&[]);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&reports)?);
            } else {
                let broken = reports
                    .iter()
                    .filter(|r| r.status == AsarHealthStatus::Broken)
                    .count();
                println!(
                    "=== Electron app.asar.unpacked Integrity Check ({} apps, {} broken) ===",
                    reports.len(),
                    broken
                );
                for r in reports {
                    println!(
                        "  [{:?}] {:>5}/{:<5} real_missing={:<4} {}",
                        r.status,
                        r.present_unpacked,
                        r.expected_unpacked,
                        r.real_missing,
                        r.app_root
                    );
                }
            }
        }
        Commands::Accounts => {
            let report = inspect_ms365_and_profiles();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("=== Microsoft 365 & Windows Multi-Account Audit ===");
                println!("Outlook Profiles : {:?}", report.outlook_profiles);
                println!("WAM Token Caches : {}", fmt_bytes(report.wam_cache_bytes));
                for s in &report.outlook_stores {
                    println!(
                        "  [{}] {:>10}  {}",
                        s.kind.to_uppercase(),
                        fmt_bytes(s.size_bytes),
                        s.path
                    );
                }
                for o in &report.onedrive_folders {
                    println!(
                        "  OneDrive [{}] Apparent: {} | Local: {} | Cloud-Only: {}  {}",
                        if o.is_registered_active {
                            "ACTIVE"
                        } else {
                            "ORPHAN"
                        },
                        fmt_bytes(o.apparent_bytes),
                        fmt_bytes(o.ondisk_bytes),
                        o.cloud_only_files,
                        o.path
                    );
                }
                for u in report.user_profiles.iter().filter(|x| !x.is_special_system) {
                    println!(
                        "  Profile [{}|{}] {} -> {}",
                        if u.is_current_user {
                            "CURRENT"
                        } else {
                            "OTHER"
                        },
                        if u.is_loaded { "LOADED" } else { "UNLOADED" },
                        u.username,
                        u.profile_path
                    );
                }
            }
        }
        Commands::Dehydrate {
            path,
            min_age_days,
            dry_run,
        } => {
            let rep = dehydrate_onedrive_folder(&path, min_age_days, dry_run)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Dism {
            reset_base,
            dry_run,
        } => {
            let rep = run_dism_cleanup(reset_base, dry_run)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::UpgradeState => {
            let st = inspect_windows_upgrade_state();
            println!("{}", serde_json::to_string_pretty(&st)?);
        }
        Commands::MsiAudit => {
            let rep = audit_windows_installer_msi();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!("=== Read-Only C:\\Windows\\Installer Audit ===");
                println!(
                    "Total: {} files ({}) | Referenced: {} ({}) | Unreferenced/Orphan: {} ({})",
                    rep.total_msi_msp_files,
                    fmt_bytes(rep.total_bytes),
                    rep.referenced_files,
                    fmt_bytes(rep.referenced_bytes),
                    rep.orphan_files,
                    fmt_bytes(rep.orphan_bytes)
                );
                for p in rep.top_products.iter().take(12) {
                    println!("  {:>10}  {}", fmt_bytes(p.bytes), p.display_name);
                }
            }
        }
        Commands::DeleteProfile { sid, path, dry_run } => {
            let rep = delete_user_profile_safe(&sid, &path, dry_run)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Vault {
            action: VaultCommands::RebuildIndex { output },
            recovery_index: None,
        } => {
            let _lock =
                cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock")?;
            let rebuilt = cleandisk_vault::rebuild_recovery_index(&default_db_path(), &output)?;
            println!("{}", serde_json::to_string_pretty(&rebuilt)?);
        }
        Commands::Vault {
            action,
            recovery_index,
        } => {
            if recovery_index.as_ref().is_some_and(|path| !path.is_file()) {
                return Err("Recovery database does not exist".into());
            }
            let database = recovery_index.clone().unwrap_or_else(default_db_path);
            let store = VaultStore::open(&database)?;
            if recovery_index.is_some() && !store.is_rebuilt_recovery_index()? {
                return Err("This database is not a rebuilt recovery index".into());
            }
            match action {
                VaultCommands::RebuildIndex { .. } => {
                    return Err("RebuildIndex needs the primary database directory".into())
                }
                VaultCommands::List => {
                    let sessions = store.list_sessions()?;
                    println!("{}", serde_json::to_string_pretty(&sessions)?);
                }
                VaultCommands::Items { session_id } => {
                    let items = store.get_items(&session_id)?;
                    println!("{}", serde_json::to_string_pretty(&items)?);
                }
                VaultCommands::Rollback { session_id, items } => {
                    let _lock = cleandisk_safety::MutationLockGuard::acquire(
                        "Local\\CleanDiskMutationLock",
                    )?;
                    let rep = rollback_session_items(&store, &session_id, items.as_deref())?;
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                }
                VaultCommands::Purge {
                    session_id,
                    force_cooling,
                } => {
                    let _lock = cleandisk_safety::MutationLockGuard::acquire(
                        "Local\\CleanDiskMutationLock",
                    )?;
                    let receipt = purge_session(&store, &session_id, force_cooling)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "session_id": session_id, "purged_bytes": receipt.purged_bytes,
                            "volume_space": receipt.volume_space
                        }))?
                    );
                }
            }
        }
        Commands::Recycle { action } => match action {
            RecycleCommands::Quota { drive } => {
                let q = check_recycle_bin_quota(&drive);
                println!("{}", serde_json::to_string_pretty(&q)?);
            }
            RecycleCommands::List { drive } => {
                let entries = list_user_recycle_bin(&drive);
                println!("{}", serde_json::to_string_pretty(&entries)?);
            }
            RecycleCommands::Purge { index_paths } => {
                let rep = purge_recycle_bin_entries(&index_paths);
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        },
        Commands::Relocate { action } => {
            let store = RelocationStore::open(&default_db_path())?;
            match action {
                RelocateCommands::List => {
                    let jobs = store.list_jobs()?;
                    println!("{}", serde_json::to_string_pretty(&jobs)?);
                }
                RelocateCommands::Create { src, dst } => {
                    let job = store.create_job(&src, &dst)?;
                    println!("{}", serde_json::to_string_pretty(&job)?);
                }
                RelocateCommands::Run { job_id, stage } => {
                    let rep = store.run_stage(&job_id, &stage)?;
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                }
            }
        }
        Commands::Guard { action } => match action {
            GuardCommands::Check {
                low_space,
                isolate_etl,
            } => {
                let report = if isolate_etl {
                    cleandisk_ops::guard::run_scheduled_isolation()?
                } else {
                    cleandisk_ops::run_scheduled_check(low_space)?
                };
                println!("{}", serde_json::to_string_pretty(&report)?);
            }
            GuardCommands::Run {
                dry_run,
                quarantine,
            } => {
                let rep = if dry_run || quarantine {
                    run_guard_cycle(dry_run)?
                } else {
                    cleandisk_ops::run_scheduled_check(false)?
                };
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
            GuardCommands::Status => {
                let st = get_guard_task_status();
                println!("{}", serde_json::to_string_pretty(&st)?);
            }
            GuardCommands::Install {
                hours,
                low_space,
                isolate_etl,
            } => {
                let exe = std::env::current_exe()?;
                let msg = install_guard_task(&exe, hours, low_space, isolate_etl)?;
                println!("{msg}");
            }
            GuardCommands::Uninstall => {
                let msg = uninstall_guard_task()?;
                println!("{msg}");
            }
        },
        Commands::ImAudit => {
            let audit = inspect_im_storage();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&audit)?);
            } else {
                println!("=== IM Storage Audit ({} apps) ===", audit.apps.len());
                println!(
                    "Protected DB (L0): {} | Attachments: {} | Pure Caches: {}",
                    fmt_bytes(audit.total_protected_db_bytes),
                    fmt_bytes(audit.total_attachment_bytes),
                    fmt_bytes(audit.total_pure_cache_bytes)
                );
                for app in &audit.apps {
                    println!(
                        "  [{}] {:<14} DB={} | Attach={} | Cache={}  {}",
                        if app.is_on_system_drive {
                            "SYS"
                        } else {
                            "DATA"
                        },
                        app.app_name_zh,
                        fmt_bytes(app.chat_db_protected_bytes),
                        fmt_bytes(app.attachment_bytes),
                        fmt_bytes(app.pure_cache_bytes),
                        app.root_path
                    );
                }
            }
        }
        Commands::Vhdx { action } => match action {
            VhdxCommands::List => {
                let disks = inspect_wsl_vhdx_disks();
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&disks)?);
                } else {
                    println!("=== WSL2 / Docker Virtual Disks ({}) ===", disks.len());
                    for d in &disks {
                        println!(
                            "  [{:<6}|{}] on-disk={:>10} apparent={:>10} sparse={}  {}",
                            d.kind,
                            if d.is_running { "RUN " } else { "STOP" },
                            fmt_bytes(d.ondisk_bytes),
                            fmt_bytes(d.apparent_bytes),
                            d.is_sparse,
                            d.vhdx_path
                        );
                    }
                }
            }
            VhdxCommands::Compact {
                path,
                allow_shutdown,
                dry_run,
            } => {
                let rep = compact_vhdx_disk(&path, allow_shutdown, dry_run)?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        },
        Commands::Orphans { include_review } => {
            let store = SnapshotStore::open(&default_db_path())?;
            let mut edges = store.latest_drive_reparse_edges().unwrap_or_default();
            edges.extend(probe_user_and_programdata_reparse_edges());
            let graph = ReparseGraph::from_edges(edges);
            let rep = scan_orphaned_leftovers(&graph, include_review);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!(
                    "=== Orphaned Leftovers Audit ({:.2}s, {} items) ===",
                    rep.duration_ms as f64 / 1000.0,
                    rep.candidates.len()
                );
                println!(
                    "High-confidence: {} | Review: {}",
                    fmt_bytes(rep.high_confidence_bytes),
                    fmt_bytes(rep.review_bytes)
                );
                for c in &rep.candidates {
                    println!(
                        "  [{:?}] {:>10} ({:>4}d) {:<28} {}",
                        c.confidence,
                        fmt_bytes(c.size_bytes),
                        c.inactive_days,
                        c.app_or_project_name,
                        c.path
                    );
                }
            }
        }
        Commands::ExportReport { format, out } => {
            let store = SnapshotStore::open(&default_db_path())?;
            let summaries = store.list_summaries(2)?;
            let latest_snap = summaries
                .first()
                .and_then(|s| store.load_snapshot(&s.id).ok().flatten());
            let diff = if summaries.len() >= 2 {
                store.recent_diff(&summaries[0].root_path, 15)?
            } else {
                None
            };
            let packs = load_all_packs(user_rules_dir().as_deref())?;
            let eval = evaluate_rules_readonly(&packs, Some("C:"));
            let ac = inspect_ms365_and_profiles();
            let health = sweep_electron_apps(&[]);

            let content = if format.eq_ignore_ascii_case("json") {
                serde_json::to_string_pretty(&serde_json::json!({
                    "snapshot": latest_snap,
                    "diff": diff,
                    "evaluation": eval,
                    "accounts": ac,
                    "health": health,
                }))?
            } else {
                render_markdown_report(
                    latest_snap.as_ref(),
                    diff.as_ref(),
                    Some(&eval),
                    Some(&ac),
                    &health,
                )
            };

            if let Some(p) = out {
                if let Some(parent) = p.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                std::fs::write(&p, &content)?;
                println!("Report exported to {}", p.display());
            } else {
                println!("{content}");
            }
        }
    }
    Ok(())
}

fn fmt_bytes(b: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    let f = b as f64;
    if f >= GIB {
        format!("{:.2} GiB", f / GIB)
    } else if f >= MIB {
        format!("{:.1} MiB", f / MIB)
    } else if f >= KIB {
        format!("{:.1} KiB", f / KIB)
    } else {
        format!("{b} B")
    }
}

fn fmt_signed_bytes(b: i64) -> String {
    if b < 0 {
        format!("-{}", fmt_bytes(b.unsigned_abs()))
    } else {
        format!("+{}", fmt_bytes(b as u64))
    }
}
