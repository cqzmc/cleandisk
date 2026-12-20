mod ai_review;
#[cfg(windows)]
mod android;
mod commands;
mod preview;
mod single_instance;
mod updater;

pub use single_instance::SingleInstanceGuard;

use cleandisk_core::system_diagnostics::ProcessSampler;
use cleandisk_core::{CpuTimesSample, ScanSnapshot, SnapshotDiff};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WindowEvent};

pub struct TrayMenuHandles {
    pub show_item: MenuItem<tauri::Wry>,
    pub quit_item: MenuItem<tauri::Wry>,
}

pub struct AppState {
    pub active_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub dup_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub preview_paths: Mutex<std::collections::HashSet<String>>,
    pub exec_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub eval_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub snapshots_cache: Mutex<HashMap<String, ScanSnapshot>>,
    pub latest_snapshot_id: Mutex<Option<String>>,
    pub latest_diff_cache: Mutex<Option<Option<SnapshotDiff>>>,
    pub prev_cpu_sample: Mutex<Option<CpuTimesSample>>,
    pub process_sampler: Arc<Mutex<ProcessSampler>>,
    pub minimize_to_tray: AtomicBool,
    pub tray_available: AtomicBool,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            active_cancel: Mutex::new(None),
            dup_cancel: Mutex::new(None),
            preview_paths: Mutex::new(Default::default()),
            exec_cancel: Mutex::new(None),
            eval_cancels: Mutex::new(HashMap::new()),
            snapshots_cache: Mutex::new(HashMap::new()),
            latest_snapshot_id: Mutex::new(None),
            latest_diff_cache: Mutex::new(None),
            prev_cpu_sample: Mutex::new(cleandisk_core::sample_cpu_times()),
            process_sampler: Arc::new(Mutex::new(ProcessSampler::default())),
            minimize_to_tray: AtomicBool::new(true),
            tray_available: AtomicBool::new(false),
        }
    }
}

pub fn restore_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn setup_system_tray(app: &mut tauri::App) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "tray_show", "显示主窗口", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出 CleanDisk", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id("cleandisk-tray")
        .tooltip("CleanDisk")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray_show" => restore_main_window(app),
            "tray_quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => restore_main_window(tray.app_handle()),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    app.state::<AppState>()
        .tray_available
        .store(true, Ordering::SeqCst);
    app.manage(TrayMenuHandles {
        show_item,
        quit_item,
    });
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let Some(guard) = SingleInstanceGuard::acquire_default() else {
        return;
    };
    run_with_single_instance(guard);
}

pub fn run_with_single_instance(guard: SingleInstanceGuard) {
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.manage(android::AndroidState::default());
    builder
        .manage(AppState::default())
        .manage(guard)
        .setup(|app| {
            app.state::<SingleInstanceGuard>()
                .start_activation_listener(app.handle().clone());
            std::thread::spawn(|| {
                let _ = cleandisk_ops::prune_registry_backups();
                commands::prewarm_reparse_probe_cache();
            });
            if let Err(err) = setup_system_tray(app) {
                eprintln!("[CleanDisk] system tray init skipped: {err}");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::Resized(size) = event {
                if size.width == 0 && size.height == 0 {
                    let state = window.state::<AppState>();
                    if state.minimize_to_tray.load(Ordering::Relaxed)
                        && state.tray_available.load(Ordering::Relaxed)
                        && window.is_minimized().unwrap_or(false)
                    {
                        let _ = window.hide();
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::minimize_window,
            commands::set_minimize_to_tray,
            commands::set_tray_locale,
            commands::get_system_overview,
            commands::get_latest_snapshot,
            commands::get_drive_snapshot,
            commands::get_drive_diff,
            commands::clear_analysis_history,
            commands::get_user_quick_folders,
            commands::list_scan_subdirectories,
            commands::open_in_explorer,
            commands::scan_path_elevated,
            commands::get_hardware_report,
            commands::get_hardware_live_metrics,
            commands::get_process_details,
            commands::get_startup_items,
            commands::process_action,
            commands::restart_process,
            commands::set_startup_enabled,
            commands::start_scan,
            commands::cancel_scan,
            commands::start_duplicate_scan,
            preview::preview_office_file,
            preview::choose_comparison_file,
            commands::cancel_duplicate_scan,
            commands::quarantine_duplicate_files,
            commands::dedupe_duplicate_hardlink,
            commands::discover_im_attachment_dirs,
            commands::inspect_im_storage_audit,
            commands::list_wsl_vhdx_disks,
            commands::inspect_installed_app_storage,
            commands::list_installed_apps_detailed,
            commands::uninstall_registered_app,
            commands::scan_app_uninstall_leftovers,
            commands::clean_app_uninstall_leftovers,
            commands::measure_registered_app_locations,
            commands::measure_registered_app_location,
            commands::open_installed_apps_settings,
            commands::inspect_docker_usage,
            commands::inspect_custom_cache_locations,
            commands::compact_wsl_vhdx_disk,
            commands::clean_wsl_internal_dir,
            commands::open_wsl_internal_dir,
            commands::scan_orphaned_leftovers,
            commands::quarantine_orphaned_leftovers,
            commands::get_snapshot_children,
            commands::list_snapshot_history,
            commands::get_latest_diff,
            commands::evaluate_cleanup_plan,
            commands::cancel_cleanup_eval,
            ai_review::fetch_ai_models,
            ai_review::load_saved_ai_api_key,
            ai_review::save_ai_api_key,
            ai_review::get_model_thinking_capability,
            ai_review::probe_model_thinking,
            ai_review::inspect_observed_folders_metadata,
            ai_review::review_cleanup_folders,
            ai_review::assess_cleanup_candidates,
            ai_review::analyze_workspace_context,
            ai_review::cancel_ai_analysis,
            commands::scan_contextual_dev_artifacts,
            commands::build_custom_plan,
            commands::exclude_cleanup_paths,
            commands::import_retained_paths,
            commands::set_retained_path,
            commands::list_disabled_cleanup_rules,
            commands::set_cleanup_rule_disabled,
            commands::execute_cleanup_plan,
            commands::cancel_cleanup_exec,
            commands::verify_observed_folders,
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
            commands::open_windows_recycle_bin,
            commands::list_recycle_bin,
            commands::purge_recycle_bin,
            commands::get_guard_status,
            commands::run_readonly_maintenance_check,
            commands::preview_maintenance_isolation,
            commands::export_and_pause_legacy_guard,
            commands::set_maintenance_pause,
            commands::install_guard_schedule,
            commands::uninstall_guard_schedule,
            commands::export_diagnostic_report,
            #[cfg(windows)]
            android::android_list_phones,
            #[cfg(windows)]
            android::android_scan,
            #[cfg(windows)]
            android::android_find_duplicates,
            #[cfg(windows)]
            android::android_files,
            #[cfg(windows)]
            android::android_filter_keys,
            #[cfg(windows)]
            android::android_cancel_scan,
            #[cfg(windows)]
            android::android_thumbnail,
            #[cfg(windows)]
            android::android_preview_image,
            #[cfg(windows)]
            android::android_thumbnails,
            #[cfg(windows)]
            android::android_read_audio,
            #[cfg(windows)]
            android::android_open_media,
            #[cfg(windows)]
            android::android_open_location,
            #[cfg(windows)]
            android::android_find_similar,
            #[cfg(windows)]
            android::android_find_quality_issues,
            #[cfg(windows)]
            android::android_cleanup,
            #[cfg(windows)]
            android::android_archive,
            #[cfg(windows)]
            android::android_list_backups,
            #[cfg(windows)]
            android::android_show_backup,
            updater::get_app_metadata,
            updater::check_for_updates,
            updater::download_update_installer,
            updater::launch_downloaded_update,
            updater::open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running CleanDisk Tauri application");
}
