use crate::{AppState, TrayMenuHandles};
use cleandisk_core::system_diagnostics::{self, ProcessRow, StartupRow};
use cleandisk_core::{
    collect_hardware_report, collect_live_metrics, dedupe_file_with_hardlink, default_db_path,
    is_elevated, is_network_path, is_system_protected_path, list_volumes,
    measure_dir_fast_parallel, probe_user_and_programdata_reparse_edges,
    run_elevated_scan_with_progress, scan_duplicates, scan_path, DirNode, DuplicateScanOptions,
    DuplicateScanReport, HardwareLiveMetrics, HardwareReport, ReparseGraph, RiskTier, ScanOptions,
    ScanSnapshot, SnapshotDiff, SnapshotStore, SnapshotSummary, VolumeInfo,
};
use cleandisk_ops::orphans::{OrphanOutcome, QuarantineOrphansRequest};
use cleandisk_ops::{
    audit_windows_installer_msi, clean_app_leftovers, clean_wsl_internal_target, compact_vhdx_disk,
    dehydrate_onedrive_folder, delete_user_profile_safe,
    discover_im_attachment_dirs as ops_discover_im_attachment_dirs, execute_approved_plan,
    execute_approved_plan_with_cancel_and_progress, get_guard_task_status, inspect_im_storage,
    inspect_ms365_and_profiles, inspect_windows_upgrade_state, inspect_wsl_vhdx_disks,
    install_guard_task, launch_app_uninstaller, launch_windows_cleanmgr, list_installed_apps,
    measure_registered_app_locations as ops_measure_registered_app_locations,
    open_wsl_internal_dir_in_explorer, quarantine_orphan_candidates, render_markdown_report,
    run_dism_cleanup, scan_app_leftovers, scan_orphaned_leftovers as ops_scan_orphaned_leftovers,
    uninstall_guard_task, validate_relocation_request, AccountsAuditReport, AppLeftoverCleanResult,
    AppLeftoverReport, CleanAppLeftoversRequest, DehydrationReport, DismCleanupResult,
    ExecutePlanRequest, GuardRunReport, GuardTaskStatus, ImStorageAudit, InstalledAppEntry,
    MsiAuditReport, OrphanScanReport, PlanExecutionResult, ProfileDeleteResult, RelocationJob,
    RelocationStepReport, RelocationStore, RelocationValidation, UninstallLaunchResult,
    VhdxCompactReport, VhdxDiskInfo, WindowsUpgradeState, WslCleanupReport,
};
use cleandisk_rules::loader::user_rules_dir_path;
use cleandisk_rules::{
    discover_generic_candidates, discover_quick_profile_generic_candidates,
    evaluate_rules_readonly, evaluate_rules_readonly_with_graph, load_all_packs,
    scan_contextual_artifacts, CandidateMatch, EvaluationProgress, EvaluationSummary, RuleAction,
    RulePack,
};
use cleandisk_safety::{
    infer_required_closed_processes, merge_required_closed_processes, sweep_electron_apps,
    AppProtector, AsarAppReport, CleanActionItem, CleanPlan, ProtectionVerdict,
};
use cleandisk_vault::{
    check_recycle_bin_quota, list_user_recycle_bin, purge_recycle_bin_entries, purge_session,
    reconcile_interrupted_moves, rollback_session_items, RecycleBinEntry, RecycleBinPurgeReport,
    RecycleBinQuotaInfo, RollbackReport, VaultItem, VaultMode, VaultSession, VaultStore,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

#[derive(Debug, Clone, Serialize)]
pub struct SystemOverview {
    pub is_elevated: bool,
    pub volumes: Vec<VolumeInfo>,
    pub db_path: String,
    pub latest_snapshot: Option<ScanSnapshot>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartScanRequest {
    pub root_path: String,
    pub max_stored_depth: Option<u32>,
    pub save_snapshot: Option<bool>,
    pub low_priority: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuickFolderItem {
    pub id: String,
    pub label_zh: String,
    pub label_en: String,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuarantineDuplicatesRequest {
    pub pairs: Vec<HardlinkPair>,
    pub track_mode: VaultMode,
    pub cross_vault_drive: Option<String>,
    pub cooling_hours: Option<i64>,
    pub dry_run: bool,
    pub expected_preflight: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardlinkPair {
    pub keep_path: String,
    pub dup_path: String,
    pub expected_hash: String,
    pub reference_root: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardlinkBatchReport {
    pub linked_count: usize,
    pub failed_count: usize,
    pub freed_bytes: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanEvaluationResponse {
    pub history_notes: std::collections::BTreeMap<String, String>,
    pub summary: EvaluationSummary,
    pub plan: CleanPlan,
    pub protected_installed_app_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BuildCustomPlanRequest {
    pub selected_candidates: Vec<CandidateMatch>,
    #[serde(default)]
    pub retained_paths: Vec<String>,
}

fn cleanup_path_key(path: &str) -> String {
    cleandisk_ops::retained::path_key(path)
}

#[derive(Default)]
struct CleanupHistory(
    std::collections::BTreeMap<String, (bool, std::collections::HashSet<String>)>,
);

impl CleanupHistory {
    fn record(&mut self, path: &str, batch: String, restored: bool) {
        let entry = self.0.entry(cleanup_path_key(path)).or_default();
        entry.0 |= restored;
        entry.1.insert(batch);
    }

    fn note(&self, paths: &[String]) -> Option<&'static str> {
        let mut recurring = false;
        for raw in paths {
            let path = cleanup_path_key(raw);
            if Path::new(&path).ancestors().any(|parent| {
                self.0
                    .get(parent.to_string_lossy().as_ref())
                    .is_some_and(|entry| entry.0)
            }) {
                return Some("restored");
            }
            let prefix = format!("{path}\\");
            let mut first_batch = None;
            for (restored, batches) in self.0.get(&path).into_iter().chain(
                self.0
                    .range(prefix.clone()..)
                    .take_while(|(p, _)| p.starts_with(&prefix))
                    .map(|(_, v)| v),
            ) {
                if *restored {
                    return Some("restored");
                }
                for batch in batches {
                    if *first_batch.get_or_insert(batch) != batch {
                        recurring = true;
                        break;
                    }
                }
            }
        }
        recurring.then_some("recurring")
    }
}

fn overlaps_retained_path(path: &str, retained: &str) -> bool {
    cleandisk_ops::retained::overlaps_key(path, retained)
}

#[tauri::command]
pub async fn import_retained_paths(legacy_paths: Vec<String>) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        cleandisk_ops::retained::import_legacy_paths(&default_db_path(), &legacy_paths)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn set_retained_path(path: String, retain: bool) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        cleandisk_ops::retained::set_retained_path(&default_db_path(), &path, retain)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn list_disabled_cleanup_rules() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let saved = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?;
        Ok(saved.disabled_rule_ids().map(str::to_owned).collect())
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn set_cleanup_rule_disabled(
    rule_id: String,
    disabled: bool,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        cleandisk_ops::retained::set_rule_disabled(&default_db_path(), &rule_id, disabled)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExecuteUiPlanRequest {
    #[serde(default)]
    pub confirmed_permanent: bool,
    pub plan: CleanPlan,
    pub approval_hash: String,
    pub track_mode: VaultMode,
    pub cross_vault_drive: Option<String>,
    pub cooling_hours: Option<i64>,
    pub dry_run: bool,
    pub expected_preflight: Option<String>,
}

#[tauri::command]
pub async fn discover_im_attachment_dirs() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(ops_discover_im_attachment_dirs)
        .await
        .map_err(|e| format!("IM 附件目录探测失败: {e}"))
}

#[tauri::command]
pub async fn inspect_im_storage_audit() -> Result<ImStorageAudit, String> {
    tauri::async_runtime::spawn_blocking(inspect_im_storage)
        .await
        .map_err(|e| format!("IM 存储空间审计失败: {e}"))
}

#[tauri::command]
pub async fn list_wsl_vhdx_disks() -> Result<Vec<VhdxDiskInfo>, String> {
    tauri::async_runtime::spawn_blocking(inspect_wsl_vhdx_disks)
        .await
        .map_err(|e| format!("WSL2 / Docker 虚拟磁盘探测失败: {e}"))
}

#[tauri::command]
pub async fn inspect_installed_app_storage(
) -> Result<Vec<cleandisk_safety::app_protector::InstalledAppStorage>, String> {
    tauri::async_runtime::spawn_blocking(cleandisk_safety::app_protector::installed_app_storage)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn list_installed_apps_detailed() -> Result<Vec<InstalledAppEntry>, String> {
    tauri::async_runtime::spawn_blocking(list_installed_apps)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn uninstall_registered_app(
    state: State<'_, AppState>,
    app_id: String,
) -> Result<UninstallLaunchResult, String> {
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        launch_app_uninstaller(&app_id, &graph)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn scan_app_uninstall_leftovers(
    state: State<'_, AppState>,
    app: InstalledAppEntry,
) -> Result<AppLeftoverReport, String> {
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        Ok(scan_app_leftovers(&app, &graph))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn clean_app_uninstall_leftovers(
    state: State<'_, AppState>,
    request: CleanAppLeftoversRequest,
) -> Result<AppLeftoverCleanResult, String> {
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        clean_app_leftovers(request, &graph)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn measure_registered_app_locations(
    paths: Vec<String>,
) -> Result<std::collections::HashMap<String, u64>, String> {
    tauri::async_runtime::spawn_blocking(move || ops_measure_registered_app_locations(paths))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn measure_registered_app_location(path: String) -> Result<Option<u64>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registered = list_installed_apps()
            .into_iter()
            .filter_map(|item| item.install_path)
            .any(|known| known.eq_ignore_ascii_case(&path));
        let root = Path::new(&path);
        if !registered || !cleandisk_ops::custom_cache::plain_local_path(root) || !root.is_dir() {
            return Err("app_location_unavailable".into());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        Ok(cleandisk_rules::measure_plain_subtree(
            root,
            &|_| std::time::Instant::now() >= deadline,
            &AtomicBool::new(false),
        )
        .map(|(size, _)| size))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn inspect_docker_usage() -> Result<Vec<cleandisk_ops::docker_usage::DockerUsage>, String>
{
    tauri::async_runtime::spawn_blocking(cleandisk_ops::docker_usage::inspect_local_docker_usage)
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn inspect_custom_cache_locations(
    portable_profile: Option<String>,
) -> Result<Vec<cleandisk_ops::custom_cache::CustomCache>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = portable_profile.as_deref().map(Path::new);
        if path.is_some_and(|p| !cleandisk_ops::custom_cache::plain_local_path(p) || !p.is_dir()) {
            return Err("invalid_profile_directory".into());
        }
        Ok(cleandisk_ops::custom_cache::inspect_custom_caches(
            path,
            None,
            &[],
            &AtomicBool::new(false),
        ))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn open_installed_apps_settings() -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("ms-settings:appsfeatures"),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        if result.0 as isize > 32 {
            return Ok(());
        }
    }
    Err("Cannot open Windows Installed apps".into())
}

#[tauri::command]
pub async fn compact_wsl_vhdx_disk(
    vhdx_path: String,
    allow_wsl_shutdown: bool,
    dry_run: bool,
) -> Result<VhdxCompactReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        compact_vhdx_disk(Path::new(&vhdx_path), allow_wsl_shutdown, dry_run)
    })
    .await
    .map_err(|e| format!("虚拟磁盘压缩任务异常: {e}"))?
}

#[tauri::command]
pub async fn clean_wsl_internal_dir(
    vhdx_path: String,
    action_kind: String,
    linux_path: Option<String>,
) -> Result<WslCleanupReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        clean_wsl_internal_target(Path::new(&vhdx_path), &action_kind, linux_path.as_deref())
    })
    .await
    .map_err(|e| format!("WSL 内部清理任务异常: {e}"))?
}

#[tauri::command]
pub async fn open_wsl_internal_dir(vhdx_path: String, linux_path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        open_wsl_internal_dir_in_explorer(Path::new(&vhdx_path), &linux_path)
    })
    .await
    .map_err(|e| format!("打开 WSL 目录失败: {e}"))?
}

#[tauri::command]
pub async fn scan_orphaned_leftovers(
    state: State<'_, AppState>,
    include_review: bool,
) -> Result<OrphanScanReport, String> {
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        Ok(ops_scan_orphaned_leftovers(&graph, include_review))
    })
    .await
    .map_err(|e| format!("孤儿残留扫描失败: {e}"))?
}

#[tauri::command]
pub async fn quarantine_orphaned_leftovers(
    state: State<'_, AppState>,
    request: QuarantineOrphansRequest,
) -> Result<OrphanOutcome, String> {
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        quarantine_orphan_candidates(&request, &graph, None, None)
    })
    .await
    .map_err(|e| format!("孤儿残留隔离任务异常: {e}"))?
}

fn resolve_explorer_target(raw: &str) -> Result<(PathBuf, bool), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| matches!(c, '\0' | '\r' | '\n' | '"'))
    {
        return Err("路径包含非法字符".into());
    }
    let clean = trimmed
        .strip_prefix(r"\\?\")
        .unwrap_or(trimmed)
        .replace('/', "\\");
    let path = PathBuf::from(&clean);
    let is_local_disk = path.is_absolute()
        && matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))
        );
    if !is_local_disk {
        return Err("仅支持打开本地磁盘绝对路径".into());
    }

    if let Ok(md) = std::fs::symlink_metadata(&path) {
        let is_drive_root = clean.len() <= 3 && clean.as_bytes().get(1) == Some(&b':');
        let is_dir_attr = {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                (md.file_attributes() & 0x0010) != 0
            }
            #[cfg(not(windows))]
            {
                md.is_dir()
            }
        };
        if is_drive_root {
            let root = format!(
                "{}:\\",
                clean.chars().next().unwrap_or('C').to_ascii_uppercase()
            );
            return Ok((PathBuf::from(root), false));
        }
        let normalized = PathBuf::from(clean.trim_end_matches('\\'));
        // Files and reparse points are revealed & selected in parent; directories open inside or select.
        return Ok((normalized, !is_dir_attr));
    }

    // Fallback when item was quarantined/moved: walk up to nearest existing ancestor directory.
    let mut cur = path.parent();
    while let Some(parent) = cur {
        if parent.is_dir() {
            return Ok((parent.to_path_buf(), false));
        }
        cur = parent.parent();
    }
    Err("目标路径及其上级目录均不存在".into())
}

/// Safely reveals a local file or directory in Windows File Explorer (`%WINDIR%\explorer.exe`).
/// Files are highlighted via `/select,"<path>"`; directories open directly (or selected if `select_item == Some(true)`).
#[tauri::command]
pub async fn open_in_explorer(path: String, select_item: Option<bool>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (target, default_select) = resolve_explorer_target(&path)?;
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let windir = std::env::var_os("WINDIR").ok_or("无法定位 Windows 系统目录")?;
            let explorer = PathBuf::from(windir).join("explorer.exe");
            let target_str = target.to_string_lossy();
            let is_drive_root =
                target_str.len() <= 3 && target_str.as_bytes().get(1) == Some(&b':');
            let should_select = !is_drive_root && select_item.unwrap_or(default_select);
            let mut cmd = std::process::Command::new(explorer);
            if should_select {
                let clean = target_str.trim_end_matches('\\');
                cmd.raw_arg(format!("/select,\"{clean}\""));
            } else {
                cmd.arg(&target);
            }
            cmd.spawn()
                .map_err(|e| format!("无法打开资源管理器: {e}"))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (target, default_select, select_item);
            Err("仅支持 Windows 平台".into())
        }
    })
    .await
    .map_err(|e| format!("打开文件位置失败: {e}"))?
}

fn action_required_processes(c: &CandidateMatch, path: &str) -> Vec<String> {
    if c.pack_id == "generic-discovery" || c.rule_id == cleandisk_ops::custom_cache::AUDIT_RULE_ID {
        infer_required_closed_processes(path)
    } else {
        merge_required_closed_processes(&c.required_closed_processes, path)
    }
}

fn cached_reparse_edges(state: &State<'_, AppState>) -> Vec<cleandisk_core::ReparseEdge> {
    state
        .snapshots_cache
        .lock()
        .unwrap()
        .values()
        .flat_map(|snapshot| snapshot.reparse_edges.iter().cloned())
        .collect()
}

fn cached_probed_reparse_edges() -> Vec<cleandisk_core::ReparseEdge> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type ProbedEdgesEntry = (Instant, Vec<cleandisk_core::ReparseEdge>);
    static PROBE_CACHE: OnceLock<Mutex<Option<ProbedEdgesEntry>>> = OnceLock::new();
    // Single-flight guard prevents concurrent commands from launching duplicate 60k-dir walks.
    static PROBE_INFLIGHT: OnceLock<Mutex<()>> = OnceLock::new();
    let cache = PROBE_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((at, ref edges)) = *guard {
            if at.elapsed() < Duration::from_secs(300) {
                return edges.clone();
            }
        }
    }
    let _flight = PROBE_INFLIGHT
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    if let Ok(guard) = cache.lock() {
        if let Some((at, ref edges)) = *guard {
            if at.elapsed() < Duration::from_secs(300) {
                return edges.clone();
            }
        }
    }
    let fresh = probe_user_and_programdata_reparse_edges();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

pub fn prewarm_reparse_probe_cache() {
    let _ = cached_probed_reparse_edges();
}

fn current_reparse_graph(
    mut edges: Vec<cleandisk_core::ReparseEdge>,
) -> Result<ReparseGraph, String> {
    let saved = SnapshotStore::open(&default_db_path())
        .and_then(|store| store.latest_drive_reparse_edges())
        .map_err(|e| format!("读取扫描记录的目录联接失败: {e}"))?;
    edges.extend(saved);
    edges.extend(cached_probed_reparse_edges());
    Ok(ReparseGraph::from_edges(edges))
}

/// Fast non-blocking startup overview: returns volumes & privilege immediately (< 10 ms)
/// without blocking the main UI thread on SQLite snapshot JSON deserialization.
#[tauri::command]
pub fn minimize_window(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    if state.minimize_to_tray.load(Ordering::Relaxed)
        && state.tray_available.load(Ordering::Relaxed)
    {
        window.hide().map_err(|e| e.to_string())?;
        Ok(true)
    } else {
        window.minimize().map_err(|e| e.to_string())?;
        Ok(false)
    }
}

#[tauri::command]
pub fn set_minimize_to_tray(enabled: bool, state: State<'_, AppState>) {
    state.minimize_to_tray.store(enabled, Ordering::Relaxed);
}

#[tauri::command]
pub fn set_tray_locale(app: AppHandle, locale: String) {
    use tauri::Manager;
    if let Some(handles) = app.try_state::<TrayMenuHandles>() {
        let is_zh = locale.eq_ignore_ascii_case("zh");
        let _ = handles.show_item.set_text(if is_zh {
            "显示主窗口"
        } else {
            "Show CleanDisk"
        });
        let _ = handles.quit_item.set_text(if is_zh {
            "退出 CleanDisk"
        } else {
            "Quit CleanDisk"
        });
    }
}

#[tauri::command]
pub async fn get_system_overview() -> Result<SystemOverview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let volumes = list_volumes();
        let db_path = default_db_path();
        Ok(SystemOverview {
            is_elevated: is_elevated(),
            volumes,
            db_path: db_path.to_string_lossy().to_string(),
            latest_snapshot: None,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Asynchronously loads the most recent disk snapshot (from memory cache or SQLite).
#[tauri::command]
pub async fn get_latest_snapshot(
    state: State<'_, AppState>,
) -> Result<Option<ScanSnapshot>, String> {
    let latest_id = state.latest_snapshot_id.lock().unwrap().clone();
    if let Some(id) = latest_id {
        if let Some(cached) = state.snapshots_cache.lock().unwrap().get(&id).cloned() {
            return Ok(Some(cached));
        }
    }

    let loaded = tauri::async_runtime::spawn_blocking(move || {
        let db_path = default_db_path();
        let Ok(store) = SnapshotStore::open(&db_path) else {
            return None;
        };
        let Ok(summaries) = store.list_summaries(24) else {
            return None;
        };
        let first = summaries.iter().find(|s| !is_network_path(&s.root_path))?;
        store.load_snapshot(&first.id).ok().flatten()
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(snap) = &loaded {
        state
            .snapshots_cache
            .lock()
            .unwrap()
            .insert(snap.id.clone(), snap.clone());
        *state.latest_snapshot_id.lock().unwrap() = Some(snap.id.clone());
    }

    Ok(loaded)
}

#[tauri::command]
pub async fn list_scan_subdirectories(root: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if is_network_path(&root) {
            return Err("仅支持浏览本地磁盘目录，不支持网络驱动器".into());
        }
        let root = Path::new(&root);
        if !root.is_absolute() || is_system_protected_path(&root.to_string_lossy()) {
            return Err("请选择可访问的绝对目录".into());
        }
        let entries = std::fs::read_dir(root).map_err(|e| e.to_string())?;
        let mut paths = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                continue;
            }
            let path = entry.path().to_string_lossy().into_owned();
            if !is_system_protected_path(&path) {
                paths.push(path);
                if paths.len() == 512 {
                    break;
                }
            }
        }
        paths.sort_by_cached_key(|path| path.to_lowercase());
        Ok(paths)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_drive_snapshot(
    state: State<'_, AppState>,
    root_path: String,
) -> Result<Option<ScanSnapshot>, String> {
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        let store = SnapshotStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        let ids = store
            .recent_ids_for_root(&root_path, 1)
            .map_err(|e| e.to_string())?;
        let Some(id) = ids.first() else {
            return Ok(None);
        };
        store.load_snapshot(id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Some(scan) = &snapshot {
        let mut allowed = state.preview_paths.lock().unwrap();
        if allowed.len() > 12_000 {
            allowed.clear();
        }
        allowed.extend(
            scan.top_large_files
                .iter()
                .filter(|file| !file.is_cloud_only)
                .take(12_000)
                .map(|file| file.path.clone()),
        );
    }
    Ok(snapshot)
}

#[tauri::command]
pub async fn get_drive_diff(root_path: String) -> Result<Option<SnapshotDiff>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = SnapshotStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        store.recent_diff(&root_path, 15).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn start_scan(
    app: AppHandle,
    state: State<'_, AppState>,
    request: StartScanRequest,
) -> Result<ScanSnapshot, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut active = state.active_cancel.lock().unwrap();
        if let Some(prev) = active.as_ref() {
            prev.store(true, Ordering::Relaxed);
        }
        *active = Some(cancel.clone());
    }

    let opts = ScanOptions {
        root_path: request.root_path,
        max_stored_depth: request.max_stored_depth.unwrap_or(5),
        low_priority: request.low_priority.unwrap_or(true),
        ..ScanOptions::default()
    };
    let save = request.save_snapshot.unwrap_or(true);
    let app_for_cb = app.clone();

    let token = cancel.clone();
    let cancel_before_save = cancel.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let cb = Arc::new(move |progress| {
            let _ = app_for_cb.emit("scan-progress", progress);
        });
        let snapshot = scan_path(opts, cancel, Some(cb)).map_err(|e| e.to_string())?;
        if cancel_before_save.load(Ordering::Acquire) {
            return Err("Scan cancelled by user".to_string());
        }
        if save {
            SnapshotStore::open(&default_db_path())
                .and_then(|store| store.save_snapshot(&snapshot))
                .map_err(|e| e.to_string())?;
        }
        if cancel_before_save.load(Ordering::Acquire) {
            return Err("Scan cancelled by user".to_string());
        }
        Ok::<_, String>(snapshot)
    })
    .await;
    {
        let mut active = state.active_cancel.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &token))
        {
            *active = None;
        }
    }
    let snapshot = result.map_err(|e| format!("Scan task failed: {e}"))??;

    {
        let mut cache = state.snapshots_cache.lock().unwrap();
        cache.clear();
        cache.insert(snapshot.id.clone(), snapshot.clone());
        *state.latest_snapshot_id.lock().unwrap() = Some(snapshot.id.clone());
        *state.latest_diff_cache.lock().unwrap() = None;
    }

    Ok(snapshot)
}

#[tauri::command]
pub async fn cancel_scan(state: State<'_, AppState>) -> Result<bool, String> {
    if let Some(token) = state.active_cancel.lock().unwrap().as_ref() {
        token.store(true, Ordering::SeqCst);
        Ok(true)
    } else {
        Ok(false)
    }
}

fn normalize_volume_key(v: &str) -> String {
    let trimmed = v.trim().trim_end_matches(['\\', '/']).to_ascii_uppercase();
    if trimmed.len() == 1 && trimmed.as_bytes()[0].is_ascii_alphabetic() {
        format!("{trimmed}:")
    } else if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        trimmed[..2].to_string()
    } else {
        trimmed
    }
}

#[tauri::command]
pub async fn cancel_cleanup_eval(
    state: State<'_, AppState>,
    volume_filter: Option<String>,
) -> Result<bool, String> {
    let guard = state.eval_cancels.lock().unwrap();
    if let Some(vol) = volume_filter {
        let key = normalize_volume_key(&vol);
        if let Some(tok) = guard.get(&key) {
            tok.store(true, Ordering::SeqCst);
            return Ok(true);
        }
        Ok(false)
    } else {
        let mut any = false;
        for tok in guard.values() {
            tok.store(true, Ordering::SeqCst);
            any = true;
        }
        Ok(any)
    }
}

#[tauri::command]
pub fn get_snapshot_children(
    state: State<'_, AppState>,
    snapshot_id: String,
    parent_path: String,
) -> Result<Vec<DirNode>, String> {
    let cache = state.snapshots_cache.lock().unwrap();
    let snap = cache
        .get(&snapshot_id)
        .ok_or_else(|| format!("Snapshot {snapshot_id} not loaded"))?;

    let target_norm = parent_path
        .trim()
        .trim_end_matches('\\')
        .to_ascii_lowercase();

    let mut children: Vec<DirNode> = snap
        .dirs
        .iter()
        .filter(|d| {
            d.parent_path
                .as_deref()
                .map(|p| p.trim().trim_end_matches('\\').to_ascii_lowercase() == target_norm)
                .unwrap_or(false)
        })
        .cloned()
        .collect();

    children.sort_by_key(|b| std::cmp::Reverse(b.ondisk_bytes));
    Ok(children)
}

#[tauri::command]
pub async fn list_snapshot_history(limit: Option<usize>) -> Result<Vec<SnapshotSummary>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let want = limit.unwrap_or(10);
        let store = SnapshotStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        let all = store
            .list_summaries(want.saturating_mul(3).max(want))
            .map_err(|e| e.to_string())?;
        Ok(all
            .into_iter()
            .filter(|s| !is_network_path(&s.root_path))
            .take(want)
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_latest_diff(state: State<'_, AppState>) -> Result<Option<SnapshotDiff>, String> {
    if let Some(cached) = state.latest_diff_cache.lock().unwrap().clone() {
        return Ok(cached);
    }
    let computed = tauri::async_runtime::spawn_blocking(move || {
        let store = SnapshotStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        let list = store.list_summaries(24).map_err(|e| e.to_string())?;
        let Some(latest) = list.iter().find(|s| !is_network_path(&s.root_path)) else {
            return Ok(None);
        };
        store
            .recent_diff(&latest.root_path, 15)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    *state.latest_diff_cache.lock().unwrap() = Some(computed.clone());
    Ok(computed)
}

#[derive(Clone, Serialize)]
struct CleanupProgressEvent {
    request_id: Option<u64>,
    #[serde(flatten)]
    progress: EvaluationProgress,
}

fn emit_cleanup_progress(app: &AppHandle, request_id: Option<u64>, progress: EvaluationProgress) {
    let _ = app.emit(
        "cleanup-eval-progress",
        CleanupProgressEvent {
            request_id,
            progress,
        },
    );
}

#[tauri::command]
pub async fn evaluate_cleanup_plan(
    app: AppHandle,
    state: State<'_, AppState>,
    volume_filter: Option<String>,
    quick_only: Option<bool>,
    request_id: Option<u64>,
    refresh_rule_ids: Option<Vec<String>>,
) -> Result<PlanEvaluationResponse, String> {
    let normalized_vol = volume_filter
        .as_deref()
        .map(normalize_volume_key)
        .filter(|s| !s.is_empty());
    if let Some(ref vp) = normalized_vol {
        if is_network_path(&format!("{vp}\\")) {
            return Err(format!("仅支持扫描本地磁盘，不支持网络驱动器: {vp}\\"));
        }
    }
    let cancel_key = normalized_vol.clone().unwrap_or_else(|| "ALL".to_string());
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut guard = state.eval_cancels.lock().unwrap();
        if let Some(prev) = guard.insert(cancel_key.clone(), cancel.clone()) {
            prev.store(true, Ordering::SeqCst);
        }
    }
    let token_for_cleanup = cancel.clone();
    let edges = cached_reparse_edges(&state);

    let join_res = tauri::async_runtime::spawn_blocking(move || {
        let mut packs = load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())?;
        if cancel.load(Ordering::Acquire) {
            return Err("Evaluation cancelled by user".to_string());
        }
        let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&prot_cfg, true);
        if cancel.load(Ordering::Acquire) {
            return Err("Evaluation cancelled by user".to_string());
        }
        let graph = current_reparse_graph(edges)?;
        if cancel.load(Ordering::Acquire) {
            return Err("Evaluation cancelled by user".to_string());
        }
        let retained = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?;
        for pack in &mut packs {
            pack.rules.retain(|rule| !retained.rule_disabled(&rule.id));
        }
        let quick_only = quick_only.unwrap_or(false);
        if quick_only {
            cleandisk_rules::retain_quick_rules(&mut packs);
        }
        if let Some(ref ids) = refresh_rule_ids {
            let ids: std::collections::HashSet<_> = ids.iter().map(String::as_str).collect();
            for pack in &mut packs {
                pack.rules.retain(|rule| ids.contains(rule.id.as_str()));
            }
        }

        let is_system_drive = normalized_vol
            .as_deref()
            .map(|vp| {
                let sys = std::env::var("SYSTEMDRIVE").unwrap_or_else(|_| "C:".to_string());
                vp.eq_ignore_ascii_case(sys.trim().trim_end_matches('\\'))
            })
            .unwrap_or(true);
        // Non-system data drives (D:, E:, ...) run bounded full-volume generic discovery even in
        // Quick Check; on the system drive (C:), Quick Check runs fast scoped user-profile generic
        // discovery (%LOCALAPPDATA% / %APPDATA% / %USERPROFILE%\.<dotdir>) so arbitrary third-party
        // software caches/logs/dumps are classified universally without scanning the entire C: drive.
        let run_full_generic = (!quick_only || !is_system_drive)
            && refresh_rule_ids.is_none()
            && normalized_vol
                .as_deref()
                .map(|vp| Path::new(&format!("{vp}\\")).is_dir())
                .unwrap_or(false);
        let run_quick_profile_generic = quick_only
            && is_system_drive
            && refresh_rule_ids.is_none()
            && normalized_vol
                .as_deref()
                .map(|vp| Path::new(&format!("{vp}\\")).is_dir())
                .unwrap_or(false);
        let run_generic = run_full_generic || run_quick_profile_generic;
        let generic_max_depth = if quick_only { 8 } else { 9 };
        let custom_rule = ((!quick_only || !is_system_drive) && refresh_rule_ids.is_none())
            .then(|| {
                packs
                    .iter()
                    .flat_map(|pack| pack.rules.iter().map(move |rule| (&pack.pack_id, rule)))
                    .find(|(_, rule)| rule.id == cleandisk_ops::custom_cache::AUDIT_RULE_ID)
            })
            .flatten();

        let path_rule_count = packs
            .iter()
            .flat_map(|p| p.rules.iter())
            .filter(|r| !r.paths.is_empty() && r.tier != RiskTier::L0)
            .count();
        let generic_weight = if run_generic { 8 } else { 0 };
        let custom_weight = usize::from(custom_rule.is_some());

        let app_cb = app.clone();
        let cancel_cb = cancel.clone();
        let progress_started = std::time::Instant::now();
        let last_emit_ms = std::sync::atomic::AtomicU64::new(0);
        let mut summary = evaluate_rules_readonly_with_graph(
            &packs,
            normalized_vol.as_deref(),
            &cancel,
            &graph,
            |path| {
                matches!(
                    protector.check_path(path),
                    ProtectionVerdict::Blocked { .. }
                )
            },
            Some(move |mut progress: EvaluationProgress| {
                if cancel_cb.load(Ordering::Acquire) {
                    return;
                }
                let is_edge =
                    progress.checked_rules <= 1 || progress.checked_rules >= progress.total_rules;
                let now_ms = progress_started.elapsed().as_millis() as u64;
                let prev = last_emit_ms.load(Ordering::Relaxed);
                if is_edge
                    || (now_ms.saturating_sub(prev) >= 80
                        && last_emit_ms
                            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                            .is_ok())
                {
                    progress.total_rules += generic_weight + custom_weight;
                    emit_cleanup_progress(&app_cb, request_id, progress);
                }
            }),
        );

        if cancel.load(Ordering::Acquire) {
            return Err("Evaluation cancelled by user".to_string());
        }

        if let Some((pack_id, rule)) = custom_rule {
            emit_cleanup_progress(
                &app,
                request_id,
                EvaluationProgress {
                    volume: normalized_vol.clone(),
                    checked_rules: path_rule_count,
                    total_rules: path_rule_count + custom_weight + generic_weight,
                    matched_rules: summary.candidates.len(),
                    found_bytes: summary
                        .candidates
                        .iter()
                        .map(|row| row.eligible_bytes)
                        .fold(0, u64::saturating_add),
                    current_rule_zh: rule.name_zh.clone(),
                    current_rule_en: rule.name_en.clone(),
                },
            );
            let known: Vec<_> = summary
                .candidates
                .iter()
                .flat_map(|candidate| candidate.matched_paths.iter().cloned())
                .collect();
            let rows = cleandisk_ops::custom_cache::inspect_custom_caches(
                None,
                normalized_vol.as_deref(),
                &known,
                &cancel,
            );
            let cleanable_rows: Vec<_> = rows
                .into_iter()
                .filter(|row| {
                    row.cleanable
                        && row.logical_bytes.is_some_and(|size| size > 0)
                        && matches!(protector.check_path(&row.path), ProtectionVerdict::Allowed)
                        && !graph.is_live_referenced(&row.path)
                        && !retained.overlaps(Path::new(&row.path))
                })
                .collect();
            let (paths, sizes): (Vec<_>, Vec<_>) = cleanable_rows
                .iter()
                .filter_map(|row| row.logical_bytes.map(|size| (row.path.clone(), size)))
                .unzip();
            if !paths.is_empty() {
                summary.candidates.push(CandidateMatch {
                    rule_id: rule.id.clone(),
                    exclude_patterns: Vec::new(),
                    pack_id: pack_id.clone(),
                    name_en: rule.name_en.clone(),
                    name_zh: rule.name_zh.clone(),
                    tier: rule.tier,
                    category: rule.category,
                    action: rule.action,
                    rebuild_cost: rule.rebuild_cost,
                    eligible_bytes: sizes.iter().copied().fold(0u64, u64::saturating_add),
                    eligible_files: cleanable_rows
                        .iter()
                        .filter_map(|row| row.files)
                        .fold(0u64, u64::saturating_add),
                    matched_paths: paths,
                    matched_path_sizes: sizes,
                    min_age_minutes: None,
                    min_age_days: None,
                    need_admin: false,
                    guard_eligible: false,
                    opt_in_only: rule.opt_in_only,
                    recommended: !rule.opt_in_only
                        && !rule.need_admin
                        && matches!(rule.action, RuleAction::Quarantine),
                    required_closed_processes: Vec::new(),
                    description_en: rule.description_en.clone(),
                    description_zh: rule.description_zh.clone(),
                });
                summary.refresh_totals();
            }
            if cancel.load(Ordering::Acquire) {
                return Err("Evaluation cancelled by user".to_string());
            }
        }
        let path_rule_count = path_rule_count + custom_weight;

        // Surface WSL2 / Docker .vhdx virtual disks residing on this volume in BOTH quick and
        // full scans (lightweight registry + size-only stat; skips wsl.exe & Restart Manager).
        if !cancel.load(Ordering::Acquire) {
            if let Some(ref vp) = normalized_vol {
                let vhdx_disks = cleandisk_ops::inspect_wsl_vhdx_sizes(Some(vp));
                let vol_prefix_slash = format!("{}\\", vp.to_ascii_lowercase());
                let matched_vhdx: Vec<_> = vhdx_disks
                    .into_iter()
                    .filter(|d| {
                        d.ondisk_bytes >= 256 * 1024 * 1024
                            && d.vhdx_path
                                .replace('/', "\\")
                                .to_ascii_lowercase()
                                .starts_with(&vol_prefix_slash)
                    })
                    .collect();
                if !matched_vhdx.is_empty() {
                    let existing_vhdx = summary
                        .candidates
                        .iter_mut()
                        .find(|c| c.rule_id == "dev-wsl2-docker-vhdx");
                    if let Some(cand) = existing_vhdx {
                        for d in matched_vhdx {
                            let dup = cand.matched_paths.iter().any(|p| {
                                p.eq_ignore_ascii_case(&d.vhdx_path)
                                    || d.vhdx_path
                                        .to_ascii_lowercase()
                                        .starts_with(&format!("{}\\", p.to_ascii_lowercase()))
                            });
                            if !dup {
                                cand.matched_paths.push(d.vhdx_path);
                                cand.matched_path_sizes.push(d.ondisk_bytes);
                                cand.eligible_bytes =
                                    cand.eligible_bytes.saturating_add(d.ondisk_bytes);
                                cand.eligible_files = cand.eligible_files.saturating_add(1);
                            }
                        }
                    } else {
                        let total_bytes: u64 = matched_vhdx
                            .iter()
                            .map(|d| d.ondisk_bytes)
                            .fold(0, u64::saturating_add);
                        let labels: Vec<&str> =
                            matched_vhdx.iter().map(|d| d.id.as_str()).collect();
                        let suffix = if labels.is_empty() {
                            String::new()
                        } else {
                            format!("（{}）", labels.join("、"))
                        };
                        let suffix_en = if labels.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", labels.join(", "))
                        };
                        summary.candidates.push(CandidateMatch {
                            rule_id: "dev-wsl2-docker-vhdx".into(),
                            exclude_patterns: Vec::new(),
                            pack_id: "dev-toolchains".into(),
                            name_en: format!("Virtual Disks{suffix_en}"),
                            name_zh: format!("虚拟磁盘{suffix}"),
                            tier: RiskTier::L3,
                            category: cleandisk_core::RuleCategory::DevToolchain,
                            action: RuleAction::InAppGuideOnly,
                            rebuild_cost: cleandisk_rules::RebuildCost::Irreversible,
                            matched_paths: matched_vhdx
                                .iter()
                                .map(|d| d.vhdx_path.clone())
                                .collect(),
                            matched_path_sizes: matched_vhdx
                                .iter()
                                .map(|d| d.ondisk_bytes)
                                .collect(),
                            eligible_bytes: total_bytes,
                            eligible_files: matched_vhdx.len() as u64,
                            min_age_minutes: None,
                            min_age_days: None,
                            need_admin: false,
                            guard_eligible: false,
                            recommended: false,
                            opt_in_only: true,
                            required_closed_processes: Vec::new(),
                            description_en: "Inspect & clean internal WSL caches/images, then compact .vhdx read-only to reclaim space.".into(),
                            description_zh: "支持直接清理 WSL 内部缓存/镜像并只读压缩 .vhdx 体积，切勿直接删除磁盘文件。".into(),
                        });
                    }
                    summary.candidates.sort_by(|a, b| {
                        b.eligible_bytes
                            .cmp(&a.eligible_bytes)
                            .then_with(|| a.rule_id.cmp(&b.rule_id))
                    });
                    summary.refresh_totals();
                }
            }
        }

        // Universal Windows 10/11 generic cache / log / dump / toolchain / build-artifact discovery
        if run_generic {
            if let Some(ref vp) = normalized_vol {
                let total_steps = path_rule_count + generic_weight;
                let existing_bytes: u64 = summary.candidates.iter().map(|c| c.eligible_bytes).sum();
                let existing_matched_count = summary.candidates.len();
                let existing_paths: Vec<String> = summary
                    .candidates
                    .iter()
                    .flat_map(|c| c.matched_paths.iter().cloned())
                    .collect();

                emit_cleanup_progress(
                    &app,
                    request_id,
                    EvaluationProgress {
                        volume: Some(vp.clone()),
                        checked_rules: path_rule_count + 1,
                        total_rules: total_steps,
                        matched_rules: existing_matched_count,
                        found_bytes: existing_bytes,
                        current_rule_zh: format!("通用扫描：{vp}\\ 缓存与构建目录…"),
                        current_rule_en: format!("Generic scan: {vp}\\ caches & builds…"),
                    },
                );

                {
                    let app_gen = app.clone();
                    let mut generic_hits = if run_quick_profile_generic {
                        discover_quick_profile_generic_candidates(
                            vp,
                            &existing_paths,
                            generic_max_depth,
                            &graph,
                            |p| matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }),
                            &cancel,
                            path_rule_count + 4,
                            total_steps,
                            existing_matched_count,
                            existing_bytes,
                            Some(move |progress: EvaluationProgress| {
                                emit_cleanup_progress(&app_gen, request_id, progress);
                            }),
                        )
                    } else {
                        discover_generic_candidates(
                            vp,
                            &existing_paths,
                            generic_max_depth,
                            &graph,
                            |p| matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }),
                            &cancel,
                            path_rule_count + 4,
                            total_steps,
                            existing_matched_count,
                            existing_bytes,
                            Some(move |progress: EvaluationProgress| {
                                emit_cleanup_progress(&app_gen, request_id, progress);
                            }),
                        )
                    };
                    if cancel.load(Ordering::Acquire) {
                        return Err("Evaluation cancelled by user".to_string());
                    }
                    generic_hits.retain(|c| !retained.rule_disabled(&c.rule_id));
                    if !generic_hits.is_empty() {
                        summary.candidates.extend(generic_hits);
                        summary.candidates.sort_by(|a, b| {
                            b.eligible_bytes
                                .cmp(&a.eligible_bytes)
                                .then_with(|| a.rule_id.cmp(&b.rule_id))
                        });
                        summary.refresh_totals();
                    }
                }

                let final_bytes: u64 = summary.candidates.iter().map(|c| c.eligible_bytes).sum();
                emit_cleanup_progress(
                    &app,
                    request_id,
                    EvaluationProgress {
                        volume: Some(vp.clone()),
                        checked_rules: total_steps,
                        total_rules: total_steps,
                        matched_rules: summary.candidates.len(),
                        found_bytes: final_bytes,
                        current_rule_zh: format!("{vp}\\ 分析完成"),
                        current_rule_en: format!("{vp}\\ complete"),
                    },
                );
            }
        }

        let mut history_notes = std::collections::BTreeMap::new();
        let db = default_db_path();
        if db.exists() {
            let history = VaultStore::open_read_only(&db).and_then(|s| s.previous_locations()).map_err(|e| e.to_string())?;
            let mut paths = CleanupHistory::default();
            for (path, session, restored) in history {
                paths.record(&path, session, restored);
            }
            for candidate in &mut summary.candidates {
                if let Some(note) = paths.note(&candidate.matched_paths) {
                    candidate.recommended = false;
                    history_notes.insert(candidate.rule_id.clone(), note.to_string());
                }
            }
        }
        let mut actions = Vec::new();
        for c in &summary.candidates {
            if c.recommended {
                let path_count = c.matched_paths.len().max(1);
                for (idx, p) in c.matched_paths.iter().enumerate() {
                    if matches!(protector.check_path(p), ProtectionVerdict::Allowed)
                        && !retained.overlaps(Path::new(p))
                    {
                        let est = c.matched_path_sizes.get(idx).copied().unwrap_or_else(|| {
                            if path_count == 1 {
                                c.eligible_bytes
                            } else {
                                c.eligible_bytes / path_count as u64
                            }
                        });
                        actions.push(CleanActionItem {
                            rule_id: c.rule_id.clone(),
                            path: p.clone(),
                            tier: c.tier,
                            action: c.action,
                            estimated_bytes: est,
                            estimated_files: if path_count == 1 { c.eligible_files } else { 0 },
                            need_admin: c.need_admin,
                            min_age_minutes: c.min_age_minutes,
                            min_age_days: c.min_age_days,
                            exclude_patterns: c.exclude_patterns.clone(),
                            required_closed_processes: action_required_processes(c, p),
                        });
                    }
                }
            }
        }
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
        let plan = CleanPlan::build(stamp, actions);

        Ok(PlanEvaluationResponse {
            history_notes,
            summary,
            plan,
            protected_installed_app_count: protector.installed_app_root_count(),
        })
    })
    .await;

    {
        let mut guard = state.eval_cancels.lock().unwrap();
        if guard
            .get(&cancel_key)
            .is_some_and(|cur| Arc::ptr_eq(cur, &token_for_cleanup))
        {
            guard.remove(&cancel_key);
        }
    }

    join_res.map_err(|e| format!("Evaluation join error: {e}"))?
}

#[tauri::command]
pub async fn scan_contextual_dev_artifacts(
    state: State<'_, AppState>,
    search_root: String,
    max_depth: Option<u32>,
) -> Result<Vec<CandidateMatch>, String> {
    if is_network_path(&search_root) {
        return Err(format!("仅支持扫描本地磁盘，不支持网络路径: {search_root}"));
    }
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        let packs = load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())?;
        let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&prot_cfg, true);
        Ok(scan_contextual_artifacts(
            Path::new(&search_root),
            &packs,
            max_depth.unwrap_or(9),
            &graph,
            |p| matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }),
        ))
    })
    .await
    .map_err(|e| format!("Contextual scan error: {e}"))?
}

#[tauri::command]
pub fn exclude_cleanup_paths(plan: CleanPlan, paths: Vec<String>) -> Result<CleanPlan, String> {
    let mut actions =
        cleandisk_safety::verify_plan(&plan, &plan.approval_hash).map_err(|err| err.to_string())?;
    let excluded: std::collections::HashSet<_> =
        paths.iter().map(|p| cleanup_path_key(p)).collect();
    let known: std::collections::HashSet<_> =
        actions.iter().map(|a| cleanup_path_key(&a.path)).collect();
    if excluded.is_empty() || !excluded.is_subset(&known) {
        return Err("清理清单已变更，请重新选择。".into());
    }
    // An overlapping parent could otherwise put an excluded file back in scope.
    actions.retain(|action| {
        let key = cleanup_path_key(&action.path);
        !excluded
            .iter()
            .any(|path| overlaps_retained_path(&key, path))
    });
    if actions.is_empty() {
        return Err("其余路径也与跳过项重叠，没有可处理的项目。".into());
    }
    Ok(CleanPlan::build(plan.scan_stamp, actions))
}

#[tauri::command]
pub async fn build_custom_plan(request: BuildCustomPlanRequest) -> Result<CleanPlan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let packs = load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())?;
        let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&prot_cfg, true);

        let retained: Vec<_> = request
            .retained_paths
            .iter()
            .map(|path| cleanup_path_key(path))
            .collect();
        let saved = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?;
        let mut actions = Vec::new();
        for c in &request.selected_candidates {
            if saved.rule_disabled(&c.rule_id)
                || !matches!(c.action, RuleAction::Quarantine | RuleAction::RecycleBin)
            {
                continue;
            }
            let path_count = c.matched_paths.len().max(1);
            for (idx, p) in c.matched_paths.iter().enumerate() {
                let path_key = cleanup_path_key(p);
                if saved.overlaps(Path::new(p))
                    || retained
                        .iter()
                        .any(|keep| overlaps_retained_path(&path_key, keep))
                {
                    continue;
                }
                if matches!(protector.check_path(p), ProtectionVerdict::Allowed) {
                    let est = c.matched_path_sizes.get(idx).copied().unwrap_or_else(|| {
                        if path_count == 1 {
                            c.eligible_bytes
                        } else {
                            c.eligible_bytes / path_count as u64
                        }
                    });
                    actions.push(CleanActionItem {
                        rule_id: c.rule_id.clone(),
                        path: p.clone(),
                        tier: c.tier,
                        action: c.action,
                        estimated_bytes: est,
                        estimated_files: if path_count == 1 { c.eligible_files } else { 0 },
                        need_admin: c.need_admin,
                        min_age_minutes: c.min_age_minutes,
                        min_age_days: c.min_age_days,
                        exclude_patterns: c.exclude_patterns.clone(),
                        required_closed_processes: action_required_processes(c, p),
                    });
                }
            }
        }
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
        Ok(CleanPlan::build(stamp, actions))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
pub struct ObservedFolderStat {
    pub path: String,
    pub exists: bool,
    pub ondisk_bytes: u64,
    pub file_count: u64,
}

#[tauri::command]
pub async fn verify_observed_folders(
    paths: Vec<String>,
) -> Result<Vec<ObservedFolderStat>, String> {
    let limited: Vec<String> = paths.into_iter().take(24).collect();
    tauri::async_runtime::spawn_blocking(move || {
        let never = AtomicBool::new(false);
        limited
            .into_iter()
            .map(|path| {
                let p = PathBuf::from(&path);
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    return ObservedFolderStat {
                        path,
                        exists: false,
                        ondisk_bytes: 0,
                        file_count: 0,
                    };
                };
                if !meta.is_dir() || cleandisk_core::reparse::is_cleanup_reparse(&meta) {
                    return ObservedFolderStat {
                        path,
                        exists: false,
                        ondisk_bytes: 0,
                        file_count: 0,
                    };
                }
                let (bytes, files) = measure_dir_fast_parallel(&p, 24, false, &never);
                ObservedFolderStat {
                    path,
                    exists: true,
                    ondisk_bytes: bytes,
                    file_count: files,
                }
            })
            .collect()
    })
    .await
    .map_err(|e| format!("Observed folder verify error: {e}"))
}

#[tauri::command]
pub fn cancel_cleanup_exec(state: State<'_, AppState>) -> bool {
    if let Some(cancel) = state.exec_cancel.lock().unwrap().as_ref() {
        cancel.store(true, Ordering::Release);
        return true;
    }
    false
}

#[tauri::command]
pub async fn execute_cleanup_plan(
    app: AppHandle,
    state: State<'_, AppState>,
    request: ExecuteUiPlanRequest,
) -> Result<PlanExecutionResult, String> {
    let edges = cached_reparse_edges(&state);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_for_cleanup = cancel.clone();
    {
        let mut guard = state.exec_cancel.lock().unwrap();
        *guard = Some(cancel.clone());
    }
    let join_res = tauri::async_runtime::spawn_blocking(move || {
        let graph = current_reparse_graph(edges)?;
        let app_cb = app.clone();
        let execute = if request.confirmed_permanent {
            cleandisk_ops::executor::execute_confirmed_permanent
        } else {
            execute_approved_plan_with_cancel_and_progress
        };
        execute(
            ExecutePlanRequest {
                expected_preflight: request.expected_preflight,
                plan: request.plan,
                approval_hash: request.approval_hash,
                track_mode: request.track_mode,
                cross_vault_drive: request.cross_vault_drive,
                cooling_hours: request.cooling_hours,
                dry_run: request.dry_run,
                run_post_health_check: !request.dry_run,
            },
            &graph,
            None,
            None,
            &cancel,
            Some(
                move |progress: cleandisk_ops::executor::ExecutionProgress| {
                    // The internal review is not a completed deletion.
                    if request.confirmed_permanent && progress.dry_run {
                        return;
                    }
                    let _ = app_cb.emit("cleanup-exec-progress", progress);
                },
            ),
        )
    })
    .await;

    {
        let mut guard = state.exec_cancel.lock().unwrap();
        if guard
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &cancel_for_cleanup))
        {
            *guard = None;
        }
    }

    join_res.map_err(|e| format!("Execute join error: {e}"))?
}

#[tauri::command]
pub async fn list_rule_packs() -> Result<Vec<RulePack>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn get_user_rules_dir() -> Result<String, String> {
    let dir = user_rules_dir_path();
    let _ = std::fs::create_dir_all(&dir);
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn run_app_health_check() -> Result<Vec<AsarAppReport>, String> {
    tauri::async_runtime::spawn_blocking(|| sweep_electron_apps(&[]))
        .await
        .map_err(|e| format!("Health check failed: {e}"))
}

#[tauri::command]
pub async fn inspect_accounts() -> Result<AccountsAuditReport, String> {
    tauri::async_runtime::spawn_blocking(inspect_ms365_and_profiles)
        .await
        .map_err(|e| format!("Account inspection failed: {e}"))
}

#[tauri::command]
pub async fn dehydrate_onedrive(
    path: String,
    min_age_days: u64,
    dry_run: bool,
) -> Result<DehydrationReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        dehydrate_onedrive_folder(Path::new(&path), min_age_days, dry_run)
    })
    .await
    .map_err(|e| format!("Dehydrate join error: {e}"))?
}

#[tauri::command]
pub async fn get_windows_upgrade_state() -> Result<WindowsUpgradeState, String> {
    tauri::async_runtime::spawn_blocking(inspect_windows_upgrade_state)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn run_dism_component_cleanup(
    reset_base: bool,
    dry_run: bool,
) -> Result<DismCleanupResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let res = run_dism_cleanup(reset_base, dry_run)?;
        if !dry_run {
            let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
            cleandisk_rules::invalidate_dir_stat_cache(&PathBuf::from(windir).join("WinSxS"));
        }
        Ok(res)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn open_windows_cleanmgr(drive: String) -> Result<String, String> {
    launch_windows_cleanmgr(&drive)
}

#[tauri::command]
pub async fn run_msi_audit() -> Result<MsiAuditReport, String> {
    tauri::async_runtime::spawn_blocking(audit_windows_installer_msi)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_windows_profile(
    sid: String,
    profile_path: String,
    dry_run: bool,
) -> Result<ProfileDeleteResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        delete_user_profile_safe(&sid, &profile_path, dry_run)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn validate_relocation(
    src_path: String,
    dst_path: String,
) -> Result<RelocationValidation, String> {
    tauri::async_runtime::spawn_blocking(move || {
        validate_relocation_request(Path::new(&src_path), Path::new(&dst_path))
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_relocation_jobs() -> Result<Vec<RelocationJob>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let store = RelocationStore::open(&default_db_path())?;
        store.list_jobs()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn create_relocation_job(
    src_path: String,
    dst_path: String,
) -> Result<RelocationJob, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = RelocationStore::open(&default_db_path())?;
        store.create_job(Path::new(&src_path), Path::new(&dst_path))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_relocation_stage(
    job_id: String,
    stage: String,
) -> Result<RelocationStepReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = RelocationStore::open(&default_db_path())?;
        store.run_stage(&job_id, &stage)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_vault_sessions(path_query: Option<String>) -> Result<Vec<VaultSession>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = VaultStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        if let Ok(_lock) =
            cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
        {
            reconcile_interrupted_moves(&store).map_err(|e| e.to_string())?;
        }
        store
            .search_sessions(path_query.as_deref().unwrap_or(""))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_vault_session_items(session_id: String) -> Result<Vec<VaultItem>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = VaultStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        store.get_items(&session_id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn rollback_vault_session(
    session_id: String,
    item_ids: Option<Vec<i64>>,
    alternate_item_id: Option<i64>,
) -> Result<RollbackReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
            .map_err(|e| e.to_string())?;
        let store = VaultStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        if let Some(id) = alternate_item_id {
            return cleandisk_vault::rollback_item_as_copy(&store, &session_id, id)
                .map_err(|err| err.to_string());
        }
        rollback_session_items(&store, &session_id, item_ids.as_deref()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn purge_vault_session(
    session_id: String,
    force_override_cooling: bool,
) -> Result<cleandisk_vault::quarantine::PurgeReceipt, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
            .map_err(|e| e.to_string())?;
        let store = VaultStore::open(&default_db_path()).map_err(|e| e.to_string())?;
        purge_session(&store, &session_id, force_override_cooling).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_recycle_bin_quota(drive: String) -> Result<RecycleBinQuotaInfo, String> {
    tauri::async_runtime::spawn_blocking(move || check_recycle_bin_quota(&drive))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_windows_recycle_bin() -> Result<(), String> {
    let windows = std::env::var_os("WINDIR").ok_or("Windows directory unavailable")?;
    std::process::Command::new(PathBuf::from(windows).join("explorer.exe"))
        .arg("shell:RecycleBinFolder")
        .spawn()
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn list_recycle_bin(drive: String) -> Result<Vec<RecycleBinEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || list_user_recycle_bin(&drive))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn purge_recycle_bin(index_paths: Vec<String>) -> Result<RecycleBinPurgeReport, String> {
    tauri::async_runtime::spawn_blocking(move || purge_recycle_bin_entries(&index_paths))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_guard_status() -> Result<GuardTaskStatus, String> {
    tauri::async_runtime::spawn_blocking(get_guard_task_status)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn install_guard_schedule(
    interval_hours: u32,
    low_space_only: Option<bool>,
    automatic_isolation: Option<bool>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cli_path = cleandisk_ops::packaged_guard_cli()
            .ok_or_else(|| "Could not locate the packaged CleanDisk CLI.".to_string())?;
        install_guard_task(
            &cli_path,
            interval_hours,
            low_space_only.unwrap_or(false),
            automatic_isolation.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_readonly_maintenance_check() -> Result<GuardRunReport, String> {
    tauri::async_runtime::spawn_blocking(|| cleandisk_ops::guard::run_readonly_check(false, false))
        .await
        .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn preview_maintenance_isolation() -> Result<GuardRunReport, String> {
    tauri::async_runtime::spawn_blocking(|| cleandisk_ops::run_guard_cycle(true))
        .await
        .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn export_and_pause_legacy_guard() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(cleandisk_ops::guard::export_and_pause_legacy_guard)
        .await
        .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn set_maintenance_pause(paused: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        cleandisk_ops::guard::set_maintenance_pause(paused)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn uninstall_guard_schedule() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(uninstall_guard_task)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn export_diagnostic_report(
    state: State<'_, AppState>,
    format: String,
) -> Result<String, String> {
    let latest_snap = state
        .latest_snapshot_id
        .lock()
        .unwrap()
        .clone()
        .and_then(|id| state.snapshots_cache.lock().unwrap().get(&id).cloned());

    tauri::async_runtime::spawn_blocking(move || {
        let db = default_db_path();
        let store = SnapshotStore::open(&db).map_err(|e| e.to_string())?;
        let summaries = store.list_summaries(2).map_err(|e| e.to_string())?;
        let diff = if summaries.len() >= 2 {
            store
                .recent_diff(&summaries[0].root_path, 15)
                .map_err(|e| e.to_string())?
        } else {
            None
        };
        let packs = load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())?;
        let eval = evaluate_rules_readonly(&packs, Some("C:"));
        let ac = inspect_ms365_and_profiles();
        let health = sweep_electron_apps(&[]);

        let out_dir = db.parent().unwrap_or(Path::new(".")).join("reports");
        let _ = std::fs::create_dir_all(&out_dir);
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let is_json = format.eq_ignore_ascii_case("json");
        let filename = format!(
            "CleanDisk-Report-{stamp}.{}",
            if is_json { "json" } else { "md" }
        );
        let out_path = out_dir.join(filename);

        let content = if is_json {
            serde_json::to_string_pretty(&serde_json::json!({
                "snapshot": latest_snap,
                "diff": diff,
                "evaluation": eval,
                "accounts": ac,
                "health": health,
            }))
            .map_err(|e| e.to_string())?
        } else {
            render_markdown_report(
                latest_snap.as_ref(),
                diff.as_ref(),
                Some(&eval),
                Some(&ac),
                &health,
            )
        };

        std::fs::write(&out_path, content).map_err(|e| e.to_string())?;
        Ok(out_path.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_user_quick_folders() -> Vec<QuickFolderItem> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut out = Vec::new();
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let base = PathBuf::from(profile);
            let presets = [
                ("downloads", "下载", "Downloads", "Downloads"),
                ("documents", "文档", "Documents", "Documents"),
                ("desktop", "桌面", "Desktop", "Desktop"),
                ("pictures", "图片", "Pictures", "Pictures"),
                ("videos", "视频", "Videos", "Videos"),
            ];
            for (id, zh, en, sub) in presets {
                let p = base.join(sub);
                if p.is_dir() {
                    out.push(QuickFolderItem {
                        id: id.to_string(),
                        label_zh: zh.to_string(),
                        label_en: en.to_string(),
                        path: p.to_string_lossy().to_string(),
                    });
                }
            }
        }
        for v in list_volumes() {
            let label = v.root.trim_end_matches('\\').to_string();
            out.push(QuickFolderItem {
                id: format!("drive_{}", label.trim_end_matches(':').to_ascii_lowercase()),
                label_zh: format!("{label} 整盘"),
                label_en: format!("{label} Drive"),
                path: v.root,
            });
        }
        out
    })
    .await
    .unwrap_or_default()
}

/// Runs a headless elevated read-only scan without restarting WebView2.
#[tauri::command]
pub async fn scan_path_elevated(
    app: AppHandle,
    state: State<'_, AppState>,
    target_path: String,
    low_priority: Option<bool>,
    save_snapshot: Option<bool>,
) -> Result<ScanSnapshot, String> {
    if is_network_path(&target_path) {
        return Err(format!("仅支持扫描本地磁盘，不支持网络路径: {target_path}"));
    }
    let low_prio = low_priority.unwrap_or(true);
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        let progress = Arc::new(move |progress| {
            let _ = app.emit("scan-progress", progress);
        });
        let snapshot = run_elevated_scan_with_progress(&target_path, low_prio, Some(progress))?;
        if save_snapshot.unwrap_or(false) {
            SnapshotStore::open(&default_db_path())
                .and_then(|store| store.save_snapshot(&snapshot))
                .map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(snapshot)
    })
    .await
    .map_err(|e| e.to_string())??;

    // Cache snapshot cleanly so Explorer drill-down works immediately
    {
        let mut cache = state.snapshots_cache.lock().unwrap();
        cache.clear();
        cache.insert(snapshot.id.clone(), snapshot.clone());
        *state.latest_snapshot_id.lock().unwrap() = Some(snapshot.id.clone());
        *state.latest_diff_cache.lock().unwrap() = None;
    }

    Ok(snapshot)
}

#[tauri::command]
pub async fn get_process_details(state: State<'_, AppState>) -> Result<Vec<ProcessRow>, String> {
    let sampler = state.process_sampler.clone();
    tauri::async_runtime::spawn_blocking(move || sampler.lock().unwrap().sample())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_startup_items() -> Result<Vec<StartupRow>, String> {
    tauri::async_runtime::spawn_blocking(system_diagnostics::startup_items)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn process_action(pid: u32, started_at: String, terminate: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        system_diagnostics::process_action(pid, &started_at, terminate)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn restart_process(pid: u32, started_at: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        system_diagnostics::restart_process(pid, &started_at)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_startup_enabled(
    source: String,
    name: String,
    command: String,
    expected: bool,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
            .map_err(|e| e.to_string())?;
        system_diagnostics::set_startup_enabled(&source, &name, &command, expected)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_hardware_report() -> Result<HardwareReport, String> {
    tauri::async_runtime::spawn_blocking(collect_hardware_report)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_hardware_live_metrics(
    state: State<'_, AppState>,
) -> Result<HardwareLiveMetrics, String> {
    let prev = *state.prev_cpu_sample.lock().unwrap();
    let (metrics, next) = tauri::async_runtime::spawn_blocking(move || collect_live_metrics(prev))
        .await
        .map_err(|e| e.to_string())?;
    *state.prev_cpu_sample.lock().unwrap() = next;
    Ok(metrics)
}

#[tauri::command]
pub async fn start_duplicate_scan(
    app: AppHandle,
    state: State<'_, AppState>,
    mut request: DuplicateScanOptions,
) -> Result<DuplicateScanReport, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut active = state.dup_cancel.lock().unwrap();
        if let Some(prev) = active.as_ref() {
            prev.store(true, Ordering::Relaxed);
        }
        *active = Some(cancel.clone());
    }

    let app_for_cb = app.clone();
    let cancel_for_clear = cancel.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        request.excluded_roots = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?
            .paths()
            .iter()
            .map(|s| s.replace('/', "\\").to_lowercase())
            .collect();
        let cb = Arc::new(move |progress| {
            let _ = app_for_cb.emit("duplicate-progress", progress);
        });
        scan_duplicates(request, cancel, Some(cb)).map_err(|err| err.to_string())
    })
    .await
    .map_err(|e| format!("重复文件扫描任务异常: {e}"))?
    .map_err(|e| e.to_string());

    if let Ok(report) = &res {
        let mut allowed = state.preview_paths.lock().unwrap();
        if allowed.len() > 12_000 {
            allowed.clear();
        }
        allowed.extend(
            report
                .groups
                .iter()
                .flat_map(|group| group.files.iter())
                .take(12_000)
                .map(|file| file.path.clone()),
        );
    }

    {
        let mut active = state.dup_cancel.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &cancel_for_clear))
        {
            *active = None;
        }
    }
    res
}

#[tauri::command]
pub async fn clear_analysis_history(state: State<'_, AppState>) -> Result<(), String> {
    if state.active_cancel.lock().unwrap().is_some() {
        return Err("请在扫描完成后再清除历史".into());
    }
    tauri::async_runtime::spawn_blocking(|| {
        SnapshotStore::open(&default_db_path())
            .and_then(|store| store.clear_analysis())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    state.snapshots_cache.lock().unwrap().clear();
    state.preview_paths.lock().unwrap().clear();
    *state.latest_snapshot_id.lock().unwrap() = None;
    *state.latest_diff_cache.lock().unwrap() = None;
    Ok(())
}

#[tauri::command]
pub fn cancel_duplicate_scan(state: State<'_, AppState>) -> bool {
    if let Some(token) = state.dup_cancel.lock().unwrap().as_ref() {
        token.store(true, Ordering::Relaxed);
        true
    } else {
        false
    }
}

#[tauri::command]
pub async fn quarantine_duplicate_files(
    state: State<'_, AppState>,
    request: QuarantineDuplicatesRequest,
) -> Result<PlanExecutionResult, String> {
    if request.pairs.is_empty() {
        return Err("请至少勾选一个重复副本".to_string());
    }

    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = (!request.dry_run)
            .then(|| cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock"))
            .transpose()
            .map_err(|e| e.to_string())?;
        let graph = current_reparse_graph(edges)?;
        let packs = load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())?;
        let prot_cfg = cleandisk_rules::loader::collect_protection_config(&packs);
        let protector = AppProtector::build(&prot_cfg, true);

        let action_kind = if request.track_mode == VaultMode::RecycleBin {
            RuleAction::RecycleBin
        } else {
            RuleAction::Quarantine
        };

        let mut actions = Vec::new();
        let selected: std::collections::HashSet<_> = request
            .pairs
            .iter()
            .map(|pair| pair.dup_path.replace('/', "\\").to_ascii_lowercase())
            .collect();
        if selected.len() != request.pairs.len() {
            return Err("同一路径不能重复提交。".into());
        }
        let retained = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?;
        for pair in &request.pairs {
            let p = &pair.dup_path;
            if retained.overlaps(Path::new(&pair.keep_path))
                || retained.overlaps(Path::new(p))
                || pair.reference_root.as_ref().is_some_and(|root| {
                    cleandisk_ops::retained::overlaps_key(
                        &cleanup_path_key(p),
                        &cleanup_path_key(root),
                    )
                })
            {
                return Err("保留位置或保护设置已变更，请重新扫描。".into());
            }
            if selected.contains(&pair.keep_path.replace('/', "\\").to_ascii_lowercase()) {
                return Err("每组重复文件至少需要保留一份。".into());
            }
            if matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }) {
                return Err(format!("命中安全保护规则，禁止清理: {p}"));
            }
            let (size, already_linked) = cleandisk_core::duplicates::verify_duplicate_pair(
                Path::new(&pair.keep_path),
                Path::new(p),
                &pair.expected_hash,
            )?;
            if already_linked {
                return Err("两条路径已指向同一文件，请重新扫描。".into());
            }
            actions.push(CleanActionItem {
                rule_id: "user.duplicate_files".to_string(),
                path: p.clone(),
                tier: RiskTier::L5,
                action: action_kind,
                estimated_bytes: size,
                estimated_files: 1,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: Vec::new(),
            });
        }

        // Bind both the removed and retained paths to the same two-step approval.
        let stamp = blake3::hash(&serde_json::to_vec(&request.pairs).map_err(|e| e.to_string())?)
            .to_hex()
            .to_string();
        let plan = CleanPlan::build(stamp, actions);
        let approval_hash = plan.approval_hash.clone();

        execute_approved_plan(
            ExecutePlanRequest {
                expected_preflight: request.expected_preflight,
                plan,
                approval_hash,
                track_mode: request.track_mode,
                cross_vault_drive: request.cross_vault_drive,
                cooling_hours: request.cooling_hours,
                dry_run: request.dry_run,
                run_post_health_check: false,
            },
            &graph,
            None,
            None,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn dedupe_duplicate_hardlink(
    state: State<'_, AppState>,
    pairs: Vec<HardlinkPair>,
) -> Result<HardlinkBatchReport, String> {
    if pairs.is_empty() {
        return Err("请至少勾选一个重复副本".to_string());
    }
    let edges = cached_reparse_edges(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = cleandisk_safety::MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
            .map_err(|e| e.to_string())?;
        let graph = current_reparse_graph(edges)?;
        let packs = load_all_packs(Some(&user_rules_dir_path())).map_err(|e| e.to_string())?;
        let protector = AppProtector::build(
            &cleandisk_rules::loader::collect_protection_config(&packs),
            true,
        );
        let mut linked_count = 0usize;
        let retained = cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?;
        let mut failed_count = 0usize;
        let mut freed_bytes = 0u64;
        let mut errors = Vec::new();
        for pair in pairs {
            if pair.reference_root.is_some()
                || [&pair.keep_path, &pair.dup_path].iter().any(|path| {
                    retained.overlaps(Path::new(path.as_str()))
                        || graph.is_live_referenced(path)
                        || matches!(
                            protector.check_path(path),
                            ProtectionVerdict::Blocked { .. }
                        )
                })
            {
                failed_count += 1;
                errors.push(format!("受保护的重复文件: {}", pair.dup_path));
                continue;
            }
            match dedupe_file_with_hardlink(&pair.keep_path, &pair.dup_path, &pair.expected_hash) {
                Ok(b) => {
                    linked_count += 1;
                    freed_bytes += b;
                }
                Err(e) => {
                    failed_count += 1;
                    errors.push(format!("{}: {e}", pair.dup_path));
                }
            }
        }
        Ok(HardlinkBatchReport {
            linked_count,
            failed_count,
            freed_bytes,
            errors,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_only_retains_non_overlapping_approved_paths() {
        let actions = [
            "C:/Cache",
            "C:/Cache/Busy",
            "C:/Cache/Busy/Sub",
            "C:/Cache2",
        ]
        .map(|path| CleanActionItem {
            rule_id: "fixture".into(),
            path: path.into(),
            tier: RiskTier::L4,
            action: RuleAction::Quarantine,
            estimated_bytes: 23,
            estimated_files: 1,
            need_admin: false,
            min_age_minutes: Some(30),
            min_age_days: None,
            exclude_patterns: vec![],
            required_closed_processes: vec![],
        });
        let mut plan = CleanPlan::build("retry".into(), actions.to_vec());
        plan.actions_preview[3].path = "C:/Unrelated".into();
        assert!(exclude_cleanup_paths(plan.clone(), vec!["C:/Unrelated".into()]).is_err());
        let remaining = exclude_cleanup_paths(plan.clone(), vec!["c:/cache/busy".into()]).unwrap();
        assert_ne!(plan.approval_hash, remaining.approval_hash);
        assert_eq!(remaining.total_bytes, 23);
        assert_eq!(remaining.actions_preview[0].path, "C:/Cache2");
        assert_eq!(remaining.actions_preview[0].min_age_minutes, Some(30));
        assert!(exclude_cleanup_paths(remaining, vec!["C:/Cache2".into()]).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn history_matches_whole_paths_and_distinct_batches() {
        let mut history = CleanupHistory::default();
        let folder = [r"C:\Meetings\Cache".to_owned()];
        history.record(r"C:\Meetings\Cache\a", "1".into(), false);
        history.record(r"C:\Meetings\Cache\b", "1".into(), false);
        assert_eq!(history.note(&folder), None);
        history.record(r"c:\meetings\cache\c", "2".into(), false);
        assert_eq!(history.note(&folder), Some("recurring"));
        history.record(r"C:\Meetings\Cache\saved", "3".into(), true);
        assert_eq!(history.note(&folder), Some("restored"));
        assert_eq!(
            history.note(&[r"C:\Meetings\Cache\saved\quote.xlsx".into()]),
            Some("restored")
        );
        assert_eq!(history.note(&[r"C:\Meetings\Cache2".into()]), None);
    }

    #[test]
    fn explorer_target_rejects_unc_and_invalid_chars_and_selects_files() {
        assert!(resolve_explorer_target("").is_err());
        assert!(resolve_explorer_target("\\\\server\\share\\file.txt").is_err());
        assert!(resolve_explorer_target("https://example.com").is_err());
        assert!(resolve_explorer_target("C:\\bad\"path\\a.txt").is_err());
        assert!(resolve_explorer_target("relative\\path.txt").is_err());

        let base = std::env::temp_dir().join(format!("cleandisk-exp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("demo.txt");
        std::fs::write(&file, b"ok").unwrap();

        let (resolved_file, select_file) =
            resolve_explorer_target(&file.to_string_lossy()).unwrap();
        assert_eq!(resolved_file, file);
        assert!(select_file);

        let (resolved_dir, select_dir) = resolve_explorer_target(&base.to_string_lossy()).unwrap();
        assert_eq!(resolved_dir, base);
        assert!(!select_dir);

        // Missing file inside existing folder falls back to nearest existing ancestor directory
        let missing = base.join("deleted_later.bin");
        let (fallback, select_fb) = resolve_explorer_target(&missing.to_string_lossy()).unwrap();
        assert_eq!(fallback, base);
        assert!(!select_fb);

        let _ = std::fs::remove_dir_all(&base);
    }
}
