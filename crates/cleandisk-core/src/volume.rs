use crate::model::VolumeInfo;

#[cfg(windows)]
pub fn query_windows_file_id(file: &std::fs::File) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info).ok()? };
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((info.dwVolumeSerialNumber, index))
}

#[cfg(not(windows))]
pub fn query_windows_file_id(_file: &std::fs::File) -> Option<(u32, u64)> {
    None
}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows::Win32::UI::Shell::IsUserAnAdmin;
    unsafe { IsUserAnAdmin().as_bool() }
}

#[cfg(windows)]
pub fn volume_guid(root: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    let wide: Vec<_> = root.encode_utf16().chain(std::iter::once(0)).collect();
    let mut guid = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide.as_ptr()), &mut guid) }.ok()?;
    Some(utf16_nul_to_string(&guid).to_ascii_lowercase())
}

#[cfg(not(windows))]
pub fn volume_guid(_root: &str) -> Option<String> {
    None
}

#[cfg(windows)]
pub(crate) fn volume_incurs_seek_penalty(path: &str) -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
        IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let Some(root) = normalize_drive_root(path) else {
        return false;
    };
    let device = HSTRING::from(format!(r"\\.\{}", root.trim_end_matches('\\')));
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut response = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut response_bytes = 0;
    unsafe {
        let Ok(handle) = CreateFileW(
            &device,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        ) else {
            return false;
        };
        let result = DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(std::ptr::from_ref(&query).cast()),
            std::mem::size_of_val(&query) as u32,
            Some(std::ptr::from_mut(&mut response).cast()),
            std::mem::size_of_val(&response) as u32,
            Some(&mut response_bytes),
            None,
        );
        let _ = CloseHandle(handle);
        result.is_ok()
            && response_bytes >= std::mem::size_of_val(&response) as u32
            && response.IncursSeekPenalty.as_bool()
    }
}

#[cfg(not(windows))]
pub(crate) fn volume_incurs_seek_penalty(_path: &str) -> bool {
    false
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
fn query_dos_device_target(letter: char) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::QueryDosDeviceW;

    let dev = format!("{}:", letter.to_ascii_uppercase());
    let wide: Vec<u16> = dev.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = [0u16; 512];
    let len = unsafe { QueryDosDeviceW(PCWSTR(wide.as_ptr()), Some(&mut buf)) };
    if len == 0 {
        return None;
    }
    Some(utf16_nul_to_string(&buf[..len as usize]))
}

#[cfg(windows)]
fn is_dos_network_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with(r"\device\lanmanredirector")
        || lower.starts_with(r"\device\mup")
        || lower.starts_with(r"\device\webdavredirector")
        || lower.starts_with(r"\device\rdpdr")
        || lower.starts_with(r"\device\hgfs")
        || lower.starts_with(r"\device\vboxminirdr")
        || lower.starts_with(r"\device\prlfs")
        || lower.starts_with(r"\device\tsclient")
        || lower.starts_with(r"\??\unc\")
        || lower.contains("redirector")
}

#[cfg(windows)]
fn is_dos_non_disk_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with(r"\device\cdrom") || lower.starts_with(r"\device\floppy")
}

#[cfg(windows)]
pub fn list_volumes() -> Vec<VolumeInfo> {
    use rayon::prelude::*;
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;

    let mask = unsafe { GetLogicalDrives() };
    let mut candidate_roots = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) != 0 {
            let letter = (b'A' + bit as u8) as char;
            // QueryDosDeviceW is a pure kernel object-manager lookup (< 0.1 ms) and never
            // triggers SMB timeouts on disconnected mapped network drives.
            if let Some(target) = query_dos_device_target(letter) {
                if is_dos_network_target(&target) || is_dos_non_disk_target(&target) {
                    continue;
                }
            }
            candidate_roots.push(format!("{letter}:\\"));
        }
    }

    let mut out: Vec<VolumeInfo> = candidate_roots
        .into_par_iter()
        .filter_map(|root| probe_volume_info(&root))
        .filter(|info| info.total_bytes > 0)
        .collect();
    out.sort_by(|a, b| a.root.cmp(&b.root));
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
    if let Some(letter) = normalized.chars().next() {
        if let Some(target) = query_dos_device_target(letter) {
            if is_dos_network_target(&target) || is_dos_non_disk_target(&target) {
                return None;
            }
        }
    }
    let wide: Vec<u16> = OsStr::new(&normalized)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let dtype_raw = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
    // Local volumes only: skip invalid/no-root (0, 1), mapped network drives (4 / DRIVE_REMOTE),
    // and optical drives (5 / DRIVE_CDROM).
    if dtype_raw <= 1 || dtype_raw == 4 || dtype_raw == 5 {
        return None;
    }
    let drive_type = match dtype_raw {
        2 => "Removable",
        3 => "Fixed",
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
    let trimmed = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\\.\"))
        .unwrap_or(trimmed);
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        return Some(format!("{letter}:\\"));
    }
    None
}

/// Returns true if `path` uses UNC network syntax (e.g. `\\server\share`, `//server/share`,
/// or `\\?\UNC\server\share`) rather than a local drive path.
pub fn is_unc_network_path(path: &str) -> bool {
    let norm = path.trim().replace('/', "\\");
    if norm.len() >= 8 && norm[..8].eq_ignore_ascii_case(r"\\?\unc\") {
        return true;
    }
    if norm.starts_with(r"\\?\") || norm.starts_with(r"\\.\") {
        return false;
    }
    norm.starts_with(r"\\")
}

/// Returns true if `path` points to a network share (UNC path) or a mapped network drive
/// (`DRIVE_REMOTE` / type 4 on Windows).
pub fn is_network_path(path: &str) -> bool {
    if is_unc_network_path(path) {
        return true;
    }
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;

        if let Some(root) = normalize_drive_root(path) {
            if let Some(letter) = root.chars().next() {
                if let Some(target) = query_dos_device_target(letter) {
                    if is_dos_network_target(&target) {
                        return true;
                    }
                    if target.to_ascii_lowercase().starts_with(r"\device\harddisk") {
                        return false;
                    }
                }
            }
            let wide: Vec<u16> = OsStr::new(&root)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let dtype_raw = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
            return dtype_raw == 4;
        }
    }
    false
}

#[cfg(windows)]
fn utf16_nul_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unc_network_paths_without_blocking_local_extended_paths() {
        assert!(is_unc_network_path(r"\\fileserver\Department\docs"));
        assert!(is_unc_network_path("//fileserver/Common"));
        assert!(is_unc_network_path(r"\\?\UNC\fileserver\Share\a.txt"));
        assert!(is_network_path(r"\\fileserver\Share"));

        assert!(!is_unc_network_path(r"C:\Users\alice"));
        assert!(!is_unc_network_path(r"\\?\C:\Users\alice"));
        assert!(!is_unc_network_path(r"D:/Data"));
        assert_eq!(normalize_drive_root(r"\\?\C:\Users"), Some("C:\\".into()));
    }

    #[cfg(windows)]
    #[test]
    fn list_volumes_excludes_network_drives() {
        let started = std::time::Instant::now();
        let vols = list_volumes();
        assert!(
            started.elapsed().as_secs() < 2,
            "list_volumes must not stall on disconnected mapped network drives"
        );
        assert!(vols
            .iter()
            .all(|v| !v.drive_type.eq_ignore_ascii_case("Network")));
        assert!(vols.iter().all(|v| !is_network_path(&v.root)));
        assert!(is_dos_network_target(
            r"\Device\LanmanRedirector\;U:00000000\server\share"
        ));
        assert!(is_dos_network_target(r"\Device\Mup\;Z:0\fileserver\common"));
        assert!(is_dos_network_target(r"\??\UNC\server\share"));
        assert!(!is_dos_network_target(r"\Device\HarddiskVolume4"));
    }
}
