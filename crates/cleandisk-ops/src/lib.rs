pub mod accounts;
pub mod chat_apps;
pub mod custom_cache;
pub mod docker_usage;
pub mod executor;
pub mod guard;
pub mod onedrive;
pub mod orphans;
pub mod relocate;
pub mod report;
pub mod retained;
pub mod system_api;
pub mod uninstaller;
pub mod vhdx;

pub use accounts::{
    inspect_ms365_and_profiles, is_profile_hive_loaded, AccountsAuditReport, OneDriveFolderAudit,
    OutlookStoreAudit, UserProfileAudit,
};
pub use chat_apps::{
    discover_im_attachment_dirs, discover_im_storage_roots, inspect_im_storage, ImAppSummary,
    ImStorageAudit, ImStorageRoot,
};
pub use executor::{
    execute_approved_plan, execute_approved_plan_with_cancel_and_progress,
    execute_approved_plan_with_progress, ActionExecutionDetail, ExecutePlanRequest,
    ExecutionProgress, PlanExecutionResult,
};
pub use guard::{
    get_guard_task_status, install_guard_task, packaged_guard_cli, run_guard_cycle,
    run_scheduled_check, uninstall_guard_task, GuardRunItem, GuardRunReport, GuardTaskStatus,
};
pub use onedrive::{dehydrate_onedrive_folder, DehydrationReport};
pub use orphans::{
    decode_local_file_uri, parse_jetbrains_version_dir, quarantine_orphan_candidates,
    scan_orphaned_leftovers, OrphanCandidate, OrphanConfidence, OrphanScanReport,
    QuarantineOrphanItem,
};
pub use relocate::{
    create_ntfs_junction, validate_relocation_request, RelocationJob, RelocationStage,
    RelocationStepReport, RelocationStore, RelocationValidation,
};
pub use report::render_markdown_report;
pub use system_api::{
    audit_windows_installer_msi, delete_user_profile_safe, inspect_windows_upgrade_state,
    launch_windows_cleanmgr, run_dism_cleanup, DismCleanupResult, MsiAuditReport,
    MsiProductCacheInfo, ProfileDeleteResult, WindowsUpgradeState,
};
pub use uninstaller::{
    clean_app_leftovers, launch_app_uninstaller, list_installed_apps,
    measure_registered_app_locations, prune_registry_backups, scan_app_leftovers,
    AppLeftoverCleanResult, AppLeftoverReport, CleanAppLeftoversRequest, InstalledAppEntry,
    LeftoverFileItem, LeftoverRegistryItem, UninstallLaunchResult,
};
pub use vhdx::{
    clean_wsl_internal_target, compact_vhdx_disk, inspect_wsl_vhdx_disks, inspect_wsl_vhdx_sizes,
    open_wsl_internal_dir_in_explorer, write_elevated_vhdx_compact, VhdxCompactReport,
    VhdxDiskInfo, WslCleanupReport,
};

#[cfg(test)]
pub(crate) fn test_mutation_guard() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    TEST_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
