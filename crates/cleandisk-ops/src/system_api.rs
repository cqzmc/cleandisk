use chrono::{DateTime, Utc};
use cleandisk_core::is_elevated;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsUpgradeState {
    pub windows_old_exists: bool,
    pub windows_old_bytes: u64,
    pub windows_old_age_days: Option<i64>,
    pub within_10_day_rollback_window: bool,
    pub upgrade_staging_bytes: u64,
    pub update_download_bytes: u64,
    pub is_elevated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DismCleanupResult {
    pub dry_run: bool,
    pub reset_base: bool,
    pub exit_code: i32,
    pub command_line: String,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub succeeded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MsiProductCacheInfo {
    pub display_name: String,
    pub package_path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MsiAuditReport {
    pub installer_dir: String,
    pub total_msi_msp_files: usize,
    pub total_bytes: u64,
    pub referenced_files: usize,
    pub referenced_bytes: u64,
    pub orphan_files: usize,
    pub orphan_bytes: u64,
    pub top_products: Vec<MsiProductCacheInfo>,
    pub sample_orphans: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileDeleteResult {
    pub sid: String,
    pub profile_path: String,
    pub dry_run: bool,
    pub succeeded: bool,
    pub message: String,
}

/// Inspects Windows upgrade leftovers (`Windows.old`, `$WINDOWS.~BT`, `SoftwareDistribution\Download`)
/// and warns if `Windows.old` is still inside Microsoft's 10-day OS rollback window.
pub fn inspect_windows_upgrade_state() -> WindowsUpgradeState {
    let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| format!(r"{sys_drive}\Windows"));

    let win_old = PathBuf::from(format!(r"{sys_drive}\Windows.old"));
    let windows_old_exists = win_old.is_dir();
    let windows_old_age_days = if windows_old_exists {
        std::fs::metadata(&win_old)
            .ok()
            .and_then(|m| m.created().or_else(|_| m.modified()).ok())
            .map(|st| {
                let dt: DateTime<Utc> = st.into();
                (Utc::now() - dt).num_days()
            })
    } else {
        None
    };
    let within_window = windows_old_age_days.map(|d| d < 10).unwrap_or(false);
    let windows_old_bytes = if windows_old_exists {
        sum_dir_fast(&win_old)
    } else {
        0
    };

    let staging = sum_dir_fast(Path::new(&format!(r"{sys_drive}\$WINDOWS.~BT")))
        + sum_dir_fast(Path::new(&format!(r"{sys_drive}\$Windows.~WS")));
    let update_dl = sum_dir_fast(Path::new(&format!(
        r"{win_dir}\SoftwareDistribution\Download"
    )));

    WindowsUpgradeState {
        windows_old_exists,
        windows_old_bytes,
        windows_old_age_days,
        within_10_day_rollback_window: within_window,
        upgrade_staging_bytes: staging,
        update_download_bytes: update_dl,
        is_elevated: is_elevated(),
    }
}

/// Delegates WinSxS cleanup strictly to Microsoft's official `DISM.exe` API.
pub fn run_dism_cleanup(reset_base: bool, dry_run: bool) -> Result<DismCleanupResult, String> {
    let mut args = vec!["/Online", "/Cleanup-Image", "/StartComponentCleanup"];
    if reset_base {
        args.push("/ResetBase");
    }
    let cmd_str = format!("DISM.exe {}", args.join(" "));

    if dry_run {
        return Ok(DismCleanupResult {
            dry_run: true,
            reset_base,
            exit_code: 0,
            command_line: cmd_str,
            stdout_tail: "Dry-run: official DISM component cleanup not executed.".into(),
            stderr_tail: String::new(),
            succeeded: true,
        });
    }

    if !is_elevated() {
        #[cfg(windows)]
        {
            return run_dism_elevated(&args, reset_base, cmd_str);
        }
        #[cfg(not(windows))]
        {
            return Err(
                "DISM /StartComponentCleanup requires Administrator privileges. Re-launch CleanDisk as Administrator."
                    .into(),
            );
        }
    }

    let dism_exe = std::env::var_os("WINDIR")
        .map(|w| PathBuf::from(w).join("System32").join("dism.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("DISM.exe"));

    let output = Command::new(dism_exe)
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to invoke DISM.exe: {e}"))?;

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    Ok(DismCleanupResult {
        dry_run: false,
        reset_base,
        exit_code: code,
        command_line: cmd_str,
        stdout_tail: tail_lines(&stdout, 20),
        stderr_tail: tail_lines(&stderr, 10),
        succeeded: output.status.success(),
    })
}

#[cfg(windows)]
fn run_dism_elevated(
    args: &[&str],
    reset_base: bool,
    cmd_str: String,
) -> Result<DismCleanupResult, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::os::windows::io::OwnedHandle;
    use windows::core::{w, Error, PCWSTR};
    use windows::Win32::Foundation::{ERROR_CANCELLED, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let dism_path = std::env::var_os("WINDIR")
        .map(|w| PathBuf::from(w).join("System32").join("dism.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("DISM.exe"));
    let file_wide: Vec<u16> = dism_path.as_os_str().encode_wide().chain([0]).collect();
    let params_wide: Vec<u16> = args.join(" ").encode_utf16().chain([0]).collect();

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        if com.is_err() && com != RPC_E_CHANGED_MODE {
            return Err(format!(
                "无法初始化 Windows 提权组件: {}",
                Error::from_hresult(com)
            ));
        }
        let launch = ShellExecuteExW(&mut info);
        if com.is_ok() {
            CoUninitialize();
        }
        launch.map_err(|e| {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                "已取消管理员授权".into()
            } else {
                format!("无法以管理员身份启动 DISM.exe: {e}")
            }
        })?;
        if info.hProcess.is_invalid() {
            return Err("系统未返回 DISM 进程句柄".into());
        }
        let _handle = OwnedHandle::from_raw_handle(info.hProcess.0);
        let wait = WaitForSingleObject(info.hProcess, INFINITE);
        if wait != WAIT_OBJECT_0 {
            return Err(format!("等待 DISM 执行失败: {}", Error::from_win32()));
        }
        let mut code = 1u32;
        GetExitCodeProcess(info.hProcess, &mut code)
            .map_err(|e| format!("无法获取 DISM 退出码: {e}"))?;
        let succeeded = code == 0;
        Ok(DismCleanupResult {
            dry_run: false,
            reset_base,
            exit_code: code as i32,
            command_line: cmd_str,
            stdout_tail: if succeeded {
                "DISM 组件存储清理已完成（管理员模式）。".into()
            } else {
                String::new()
            },
            stderr_tail: if succeeded {
                String::new()
            } else {
                format!("DISM 退出码 {code}")
            },
            succeeded,
        })
    }
}

/// Launches Windows' built-in Disk Cleanup (`cleanmgr.exe`) for official system files cleanup.
pub fn launch_windows_cleanmgr(drive: &str) -> Result<String, String> {
    let letter = drive
        .trim()
        .chars()
        .next()
        .unwrap_or('C')
        .to_ascii_uppercase();
    Command::new("cleanmgr.exe")
        .args(["/d", &format!("{letter}:")])
        .spawn()
        .map_err(|e| format!("Failed to launch cleanmgr.exe: {e}"))?;
    Ok(format!("Launched Windows Disk Cleanup for {letter}:"))
}

/// Strictly read-only audit of `C:\Windows\Installer` (never deletes files!).
/// Cross-references `.msi`/`.msp` packages on disk against Registry Installer UserData
/// to identify registered product sizes vs unreferenced orphaned installer packages.
pub fn audit_windows_installer_msi() -> MsiAuditReport {
    let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let inst_dir = PathBuf::from(format!(r"{win_dir}\Installer"));

    let (registered_map, referenced_set) = collect_registered_msi_packages();

    let mut total_files = 0usize;
    let mut total_bytes = 0u64;
    let mut ref_files = 0usize;
    let mut ref_bytes = 0u64;
    let mut orphan_files = 0usize;
    let mut orphan_bytes = 0u64;
    let mut products: Vec<MsiProductCacheInfo> = Vec::new();
    let mut sample_orphans = Vec::new();

    if let Ok(rd) = std::fs::read_dir(&inst_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext != "msi" && ext != "msp" {
                continue;
            }
            let sz = p.metadata().map(|m| m.len()).unwrap_or(0);
            total_files += 1;
            total_bytes += sz;

            let key = p.to_string_lossy().to_ascii_lowercase();
            if referenced_set.contains(&key) {
                ref_files += 1;
                ref_bytes += sz;
                if let Some(name) = registered_map.get(&key) {
                    products.push(MsiProductCacheInfo {
                        display_name: name.clone(),
                        package_path: p.to_string_lossy().to_string(),
                        bytes: sz,
                    });
                }
            } else {
                orphan_files += 1;
                orphan_bytes += sz;
                if sample_orphans.len() < 25 {
                    sample_orphans.push(format!(
                        "{} ({:.1} MiB)",
                        p.file_name().unwrap_or_default().to_string_lossy(),
                        sz as f64 / (1024.0 * 1024.0)
                    ));
                }
            }
        }
    }

    products.sort_by_key(|product| std::cmp::Reverse(product.bytes));
    products.truncate(20);

    MsiAuditReport {
        installer_dir: inst_dir.to_string_lossy().to_string(),
        total_msi_msp_files: total_files,
        total_bytes,
        referenced_files: ref_files,
        referenced_bytes: ref_bytes,
        orphan_files,
        orphan_bytes,
        top_products: products,
        sample_orphans,
        note: "Read-only audit. Never delete C:\\Windows\\Installer directly; reclaim space by uninstalling unused suites or using Microsoft's official troubleshooter."
            .into(),
    }
}

/// Safely removes an unloaded, non-system local Windows user profile via official `DeleteProfileW`
/// (from `userenv.dll`). Strictly refuses current user, system/service SIDs, or loaded hives (`HKU\<SID>`).
pub fn delete_user_profile_safe(
    sid: &str,
    profile_path: &str,
    dry_run: bool,
) -> Result<ProfileDeleteResult, String> {
    let current_profile = std::env::var("USERPROFILE")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if profile_path.to_ascii_lowercase() == current_profile {
        return Err("Refused: cannot delete the currently active user profile.".into());
    }
    if sid.len() < 16
        || sid.starts_with("S-1-5-80-")
        || sid.starts_with("S-1-5-82-")
        || sid.starts_with("S-1-5-90-")
        || profile_path
            .to_ascii_lowercase()
            .contains(r"\serviceprofiles\")
    {
        return Err("Refused: cannot delete a built-in system or Windows Service profile.".into());
    }
    if crate::accounts::is_profile_hive_loaded(sid) {
        return Err(format!(
            "Refused: profile {sid} is currently LOADED in Windows (HKU\\{sid} mounted). Sign out or stop background processes running under that account first."
        ));
    }

    if dry_run {
        return Ok(ProfileDeleteResult {
            sid: sid.to_string(),
            profile_path: profile_path.to_string(),
            dry_run: true,
            succeeded: true,
            message: format!("Dry-run OK: profile {sid} ({profile_path}) is unloaded and eligible for official DeleteProfileW."),
        });
    }

    if !is_elevated() {
        return Err("DeleteProfileW requires Administrator privileges.".into());
    }

    #[cfg(windows)]
    {
        call_delete_profile_w(sid, profile_path)?;
        Ok(ProfileDeleteResult {
            sid: sid.to_string(),
            profile_path: profile_path.to_string(),
            dry_run: false,
            succeeded: true,
            message: format!(
                "Successfully removed local profile {sid} via Windows DeleteProfileW."
            ),
        })
    }
    #[cfg(not(windows))]
    {
        Err("DeleteProfileW is only available on Windows".into())
    }
}

#[cfg(windows)]
fn call_delete_profile_w(sid: &str, profile_path: &str) -> Result<(), String> {
    #[link(name = "userenv")]
    extern "system" {
        fn DeleteProfileW(
            lp_sid_string: *const u16,
            lp_profile_path: *const u16,
            lp_computer_name: *const u16,
        ) -> i32;
    }

    let w_sid: Vec<u16> = sid.encode_utf16().chain(std::iter::once(0)).collect();
    let w_path: Vec<u16> = profile_path
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe { DeleteProfileW(w_sid.as_ptr(), w_path.as_ptr(), std::ptr::null()) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("DeleteProfileW failed: {err}"));
    }
    Ok(())
}

#[cfg(windows)]
fn collect_registered_msi_packages() -> (HashMap<String, String>, HashSet<String>) {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    let mut prod_map = HashMap::new();
    let mut ref_set = HashSet::new();

    let enum_keys = |base: &str| -> Vec<String> {
        let w: Vec<u16> = base.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hk = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(w.as_ptr()), 0, KEY_READ, &mut hk) }
            .is_err()
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut idx = 0u32;
        let mut buf = [0u16; 256];
        loop {
            let mut len = buf.len() as u32;
            if unsafe {
                RegEnumKeyExW(
                    hk,
                    idx,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            }
            .is_err()
            {
                break;
            }
            idx += 1;
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        unsafe {
            let _ = RegCloseKey(hk);
        }
        out
    };

    let read_sz = |sub: &str, name: &str| -> Option<String> {
        let ws: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hk = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(ws.as_ptr()),
                0,
                KEY_READ,
                &mut hk,
            )
        }
        .is_err()
        {
            return None;
        }
        let wv: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut vt = REG_VALUE_TYPE::default();
        let mut buf = [0u8; 2048];
        let mut len = buf.len() as u32;
        let r = unsafe {
            RegQueryValueExW(
                hk,
                PCWSTR(wv.as_ptr()),
                None,
                Some(&mut vt),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        unsafe {
            let _ = RegCloseKey(hk);
        }
        if r.is_err() || (vt != REG_SZ && vt != REG_EXPAND_SZ) || len < 2 {
            return None;
        }
        let u16s: Vec<u16> = buf[..len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..end]))
    };

    let root = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Installer\UserData";
    for user_sid in enum_keys(root) {
        let prod_root = format!(r"{root}\{user_sid}\Products");
        for prod_id in enum_keys(&prod_root) {
            let props = format!(r"{prod_root}\{prod_id}\InstallProperties");
            if let Some(local_pkg) = read_sz(&props, "LocalPackage") {
                let norm = local_pkg.to_ascii_lowercase();
                let name = read_sz(&props, "DisplayName").unwrap_or_else(|| prod_id.clone());
                ref_set.insert(norm.clone());
                prod_map.insert(norm, name);
            }
        }
        let patch_root = format!(r"{root}\{user_sid}\Patches");
        for patch_id in enum_keys(&patch_root) {
            let pkey = format!(r"{patch_root}\{patch_id}");
            if let Some(local_pkg) = read_sz(&pkey, "LocalPackage") {
                ref_set.insert(local_pkg.to_ascii_lowercase());
            }
        }
    }

    (prod_map, ref_set)
}

#[cfg(not(windows))]
fn collect_registered_msi_packages() -> (HashMap<String, String>, HashSet<String>) {
    (HashMap::new(), HashSet::new())
}

fn sum_dir_fast(dir: &Path) -> u64 {
    if !dir.is_dir() {
        return 0;
    }
    let mut sum = 0u64;
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    while let Some((d, depth)) = stack.pop() {
        if depth > 12 {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(md) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if md.file_type().is_symlink() {
                continue;
            }
            if md.is_dir() {
                stack.push((e.path(), depth + 1));
            } else if md.is_file() {
                sum += md.len();
            }
        }
    }
    sum
}

fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}
