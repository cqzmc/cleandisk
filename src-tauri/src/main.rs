#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

fn main() {
    // 1. Headless elevated read-only scan worker mode (runs BEFORE single-instance & WebView2!).
    //    Completely eliminates WebView2 cross-account EBWebView permission errors under UAC.
    if let Some(exit_code) = maybe_run_elevated_worker() {
        std::process::exit(exit_code);
    }

    // 2. Enforce single GUI instance: if CleanDisk is already running (even minimized to tray),
    //    signal it to restore & focus its window and exit cleanly before WebView2 initializes.
    let Some(single_instance_guard) = cleandisk_gui_lib::SingleInstanceGuard::acquire_default()
    else {
        std::process::exit(0);
    };

    // 3. If user manually launches CleanDisk.exe as Administrator, guarantee a writable
    //    WebView2 user data folder so Edge WebView2 never fails with "无法读取和写入其数据目录".
    ensure_writable_webview2_data_dir();

    cleandisk_gui_lib::run_with_single_instance(single_instance_guard)
}

#[cfg(windows)]
fn maybe_run_elevated_worker() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--elevated-scan") => {
            let (Some(target), Some(pipe)) = (args.next(), args.next()) else {
                return Some(2);
            };
            let low_priority = args.next().as_deref() != Some("--fast");
            Some(
                if cleandisk_core::write_elevated_scan(&target, &pipe, low_priority).is_ok() {
                    0
                } else {
                    3
                },
            )
        }
        Some("--elevated-compact-vhdx") => {
            let (Some(vhdx_path), Some(pipe)) = (args.next(), args.next()) else {
                return Some(2);
            };
            let allow_shutdown = args.next().as_deref() == Some("--shutdown-wsl");
            Some(
                if cleandisk_ops::write_elevated_vhdx_compact(&vhdx_path, &pipe, allow_shutdown)
                    .is_ok()
                {
                    0
                } else {
                    3
                },
            )
        }
        _ => None,
    }
}

#[cfg(not(windows))]
fn maybe_run_elevated_worker() -> Option<i32> {
    None
}

fn ensure_writable_webview2_data_dir() {
    if !cleandisk_core::is_elevated() || std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some() {
        return;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("CleanDisk")
                .join("WebView2-Admin"),
        );
    }
    candidates.push(std::env::temp_dir().join("CleanDisk-WebView2-Admin"));
    candidates.push(PathBuf::from(r"C:\ProgramData\CleanDisk\WebView2-Admin"));

    for dir in candidates {
        if std::fs::create_dir_all(&dir).is_ok() {
            let probe = dir.join(".probe");
            if std::fs::write(&probe, b"ok").is_ok() {
                let _ = std::fs::remove_file(&probe);
                std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &dir);
                return;
            }
        }
    }
}
