use crate::model::VolumeInfo;

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows::Win32::UI::Shell::IsUserAnAdmin;
    unsafe { IsUserAnAdmin().as_bool() }
}

#[cfg(not(windows))]
pub fn run_elevated_scan_worker(
    _target_path: &str,
    _low_priority: bool,
) -> Result<crate::model::ScanSnapshot, String> {
    Err("UAC elevation is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

#[cfg(windows)]
pub fn list_volumes() -> Vec<VolumeInfo> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;

    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) != 0 {
            let letter = (b'A' + bit as u8) as char;
            let root = format!("{letter}:\\");
            if let Some(info) = probe_volume_info(&root) {
                if info.total_bytes > 0 {
                    out.push(info);
                }
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn list_volumes() -> Vec<VolumeInfo> {
    Vec::new()
}

#[cfg(windows)]
pub fn probe_volume_info(root: &str) -> Option<VolumeInfo> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    };

    let normalized = normalize_drive_root(root)?;
    let wide: Vec<u16> = OsStr::new(&normalized)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let dtype_raw = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
    // Skip invalid/no-root/CD-ROM drives
    if dtype_raw <= 1 || dtype_raw == 5 {
        return None;
    }
    let drive_type = match dtype_raw {
        2 => "Removable",
        3 => "Fixed",
        4 => "Network",
        6 => "RAMDisk",
        _ => "Unknown",
    }
    .to_string();

    let mut free_avail = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_avail),
            Some(&mut total_bytes),
            Some(&mut total_free),
        )
    };
    if ok.is_err() || total_bytes == 0 {
        return None;
    }

    let mut label_buf = [0u16; 261];
    let mut fs_buf = [0u16; 64];
    let _ = unsafe {
        GetVolumeInformationW(
            PCWSTR(wide.as_ptr()),
            Some(&mut label_buf),
            None,
            None,
            None,
            Some(&mut fs_buf),
        )
    };
    let label = utf16_nul_to_string(&label_buf);
    let filesystem = utf16_nul_to_string(&fs_buf);

    let used_bytes = total_bytes.saturating_sub(total_free);
    let free_percent = ((total_free as f64 / total_bytes as f64) * 1000.0).round() / 10.0;
    let sys_drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .to_ascii_uppercase();
    let is_system_drive = normalized.to_ascii_uppercase().starts_with(&sys_drive);

    Some(VolumeInfo {
        root: normalized,
        label,
        filesystem,
        drive_type,
        total_bytes,
        free_bytes: total_free,
        used_bytes,
        free_percent,
        is_system_drive,
    })
}

#[cfg(not(windows))]
pub fn probe_volume_info(_root: &str) -> Option<VolumeInfo> {
    None
}

pub fn normalize_drive_root(path: &str) -> Option<String> {
    let trimmed = path.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        return Some(format!("{letter}:\\"));
    }
    None
}

#[cfg(windows)]
fn utf16_nul_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}
