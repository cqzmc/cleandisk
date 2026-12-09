mod ai_review;
mod commands;
mod updater;

use cleandisk_core::system_diagnostics::ProcessSampler;
use cleandisk_core::{CpuTimesSample, ScanSnapshot, SnapshotDiff};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

pub struct AppState {
    pub active_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub dup_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub eval_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub snapshots_cache: Mutex<HashMap<String, ScanSnapshot>>,
    pub latest_snapshot_id: Mutex<Option<String>>,
    pub latest_diff_cache: Mutex<Option<Option<SnapshotDiff>>>,
    pub prev_cpu_sample: Mutex<Option<CpuTimesSample>>,
    pub process_sampler: Arc<Mutex<ProcessSampler>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            active_cancel: Mutex::new(None),
            dup_cancel: Mutex::new(None),
            eval_cancels: Mutex::new(HashMap::new()),
            snapshots_cache: Mutex::new(HashMap::new()),
            latest_snapshot_id: Mutex::new(None),
            latest_diff_cache: Mutex::new(None),
            prev_cpu_sample: Mutex::new(cleandisk_core::sample_cpu_times()),
            process_sampler: Arc::new(Mutex::new(ProcessSampler::default())),
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            commands::get_system_overview,
            commands::get_latest_snapshot,
            commands::get_drive_snapshot,
            commands::get_drive_diff,
            commands::get_user_quick_folders,
            commands::list_scan_subdirectories,
            commands::open_in_explorer,
            commands::scan_path_elevated,
            commands::get_hardware_report,
            commands::get_hardware_live_metrics,
            commands::get_process_details,
            commands::get_startup_items,
            commands::process_action,
            commands::set_startup_enabled,
            commands::start_scan,
            commands::cancel_scan,
            commands::start_duplicate_scan,
            commands::cancel_duplicate_scan,
            commands::quarantine_duplicate_files,
            commands::dedupe_duplicate_hardlink,
            commands::discover_im_attachment_dirs,
            commands::inspect_im_storage_audit,
            commands::list_wsl_vhdx_disks,
            commands::compact_wsl_vhdx_disk,
            commands::scan_orphaned_leftovers,
            commands::quarantine_orphaned_leftovers,
            commands::get_snapshot_children,
            commands::list_snapshot_history,
            commands::get_latest_diff,
            commands::evaluate_cleanup_plan,
            commands::cancel_cleanup_eval,
            ai_review::fetch_ai_models,
            ai_review::get_model_thinking_capability,
            ai_review::probe_model_thinking,
            ai_review::review_cleanup_folders,
            ai_review::analyze_workspace_context,
            commands::scan_contextual_dev_artifacts,
            commands::build_custom_plan,
            commands::execute_cleanup_plan,
            commands::list_rule_packs,
            commands::get_user_rules_dir,
            commands::run_app_health_check,
            commands::inspect_accounts,
            commands::dehydrate_onedrive,
            commands::get_windows_upgrade_state,
            commands::run_dism_component_cleanup,
            commands::open_windows_cleanmgr,
            commands::run_msi_audit,
            commands::delete_windows_profile,
            commands::validate_relocation,
            commands::list_relocation_jobs,
            commands::create_relocation_job,
            commands::run_relocation_stage,
            commands::list_vault_sessions,
            commands::get_vault_session_items,
            commands::rollback_vault_session,
            commands::purge_vault_session,
            commands::get_recycle_bin_quota,
            commands::list_recycle_bin,
            commands::purge_recycle_bin,
            commands::get_guard_status,
            commands::trigger_guard_now,
            commands::install_guard_schedule,
            commands::uninstall_guard_schedule,
            commands::export_diagnostic_report,
            updater::get_app_metadata,
            updater::check_for_updates,
            updater::open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running CleanDisk Tauri application");
}
