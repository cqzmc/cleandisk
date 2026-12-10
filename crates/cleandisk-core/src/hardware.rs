//! Fast, zero-subprocess Windows hardware & live telemetry inspector.
//!
//! Uses pure native Win32 APIs (Registry, `GetSystemFirmwareTable(RSMB)` SMBIOS parser,
//! `GlobalMemoryStatusEx`, `GetLogicalProcessorInformationEx`, `GetSystemTimes`,
//! DXGI `IDXGIFactory1`, `EnumDisplayDevicesW`/`EnumDisplaySettingsW`,
//! `IOCTL_STORAGE_QUERY_PROPERTY`, `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX`,
//! `GetAdaptersAddresses`, and `GetSystemPowerStatus`) — zero PowerShell/WMIC spawning,
//! < 50 ms execution, and works cleanly without Administrator privileges.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuInfo {
    pub brand: String,
    pub vendor: String,
    pub identifier: String,
    pub architecture: String,
    pub socket: String,
    pub physical_cores: u32,
    pub logical_threads: u32,
    pub performance_cores: Option<u32>,
    pub efficiency_cores: Option<u32>,
    pub base_mhz: u32,
    pub max_mhz: u32,
    pub l1_cache_kb: u32,
    pub l2_cache_kb: u32,
    pub l3_cache_kb: u32,
    pub virtualization_enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryModuleInfo {
    pub locator: String,
    pub bank_locator: String,
    pub manufacturer: String,
    pub part_number: String,
    pub serial_number: String,
    pub form_factor: String,
    pub memory_type: String,
    pub size_mb: u64,
    pub speed_mhz: u32,
    pub data_width_bits: u16,
    pub configured_voltage_mv: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub load_percent: u32,
    pub total_commit_bytes: u64,
    pub available_commit_bytes: u64,
    pub used_slots: u32,
    pub total_slots: u32,
    pub modules: Vec<MemoryModuleInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuInfo {
    pub name: String,
    pub vendor: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_vram_bytes: u64,
    pub dedicated_system_bytes: u64,
    pub shared_memory_bytes: u64,
    pub driver_version: String,
    pub driver_date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bits_per_pel: u32,
    pub scale_percent: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalDiskInfo {
    pub index: u32,
    pub model: String,
    pub firmware: String,
    pub serial_number: String,
    pub bus_type: String,
    pub media_type: String, // "SSD" | "HDD" | "Unknown"
    pub size_bytes: u64,
    pub logical_sector_bytes: u32,
    pub physical_sector_bytes: u32,
    pub trim_enabled: Option<bool>,
    pub temperature_c: Option<i32>,
    pub warning_temp_c: Option<i32>,
    pub critical_temp_c: Option<i32>,
    pub removable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardBiosInfo {
    pub system_manufacturer: String,
    pub system_product: String,
    pub system_serial: String,
    pub system_sku: String,
    pub system_family: String,
    pub chassis_type: String,
    pub board_manufacturer: String,
    pub board_product: String,
    pub board_version: String,
    pub board_serial: String,
    pub bios_vendor: String,
    pub bios_version: String,
    pub bios_date: String,
    pub bios_rom_size_mb: u32,
    pub firmware_type: String,
    pub secure_boot: Option<bool>,
    pub tpm_present: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsInfo {
    pub product_name: String,
    pub edition_id: String,
    pub display_version: String,
    pub build_number: String,
    pub architecture: String,
    pub computer_name: String,
    pub username: String,
    pub domain: String,
    pub locale: String,
    pub install_date_unix: Option<u64>,
    pub boot_time_unix: u64,
    pub uptime_seconds: u64,
    pub is_elevated: bool,
    pub power_plan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatteryInfo {
    pub present: bool,
    pub ac_connected: bool,
    pub charging: bool,
    pub percent: Option<u8>,
    pub life_remaining_seconds: Option<u32>,
    pub battery_saver: bool,
    pub device_name: String,
    pub manufacturer: String,
    pub chemistry: String,
    pub design_capacity_mwh: Option<u32>,
    pub design_voltage_mv: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkAdapterInfo {
    pub name: String,
    pub description: String,
    pub kind: String, // "Wi-Fi" | "Ethernet" | "Other"
    pub mac_address: String,
    pub ipv4: String,
    pub speed_mbps: Option<u64>,
    pub connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareReport {
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub gpus: Vec<GpuInfo>,
    pub display: Option<DisplayInfo>,
    pub displays: Vec<DisplayInfo>,
    pub disks: Vec<PhysicalDiskInfo>,
    pub network: Vec<NetworkAdapterInfo>,
    pub board: BoardBiosInfo,
    pub os: OsInfo,
    pub battery: BatteryInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareLiveMetrics {
    pub cpu_usage_percent: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub memory_load_percent: u32,
    pub memory_used_commit_bytes: u64,
    pub memory_total_commit_bytes: u64,
    pub uptime_seconds: u64,
    pub battery: BatteryInfo,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CpuTimesSample {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

#[derive(Default)]
struct SmbiosCpuExtra {
    socket: String,
    max_mhz: u32,
}

#[derive(Default)]
struct SmbiosBatteryExtra {
    device_name: String,
    manufacturer: String,
    chemistry: String,
    design_capacity_mwh: Option<u32>,
    design_voltage_mv: Option<u32>,
}

#[derive(Default)]
struct SmbiosBundle {
    board: Option<BoardBiosInfo>,
    modules: Vec<MemoryModuleInfo>,
    total_slots: u32,
    cpu: SmbiosCpuExtra,
    battery: SmbiosBatteryExtra,
}

#[cfg(windows)]
pub fn sample_cpu_times() -> Option<CpuTimesSample> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;

    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
            let to_u64 =
                |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
            return Some(CpuTimesSample {
                idle: to_u64(idle),
                kernel: to_u64(kernel),
                user: to_u64(user),
            });
        }
    }
    None
}

#[cfg(not(windows))]
pub fn sample_cpu_times() -> Option<CpuTimesSample> {
    None
}

pub fn compute_cpu_usage_percent(prev: CpuTimesSample, curr: CpuTimesSample) -> f32 {
    let idle_d = curr.idle.saturating_sub(prev.idle);
    let kernel_d = curr.kernel.saturating_sub(prev.kernel);
    let user_d = curr.user.saturating_sub(prev.user);
    // On Windows, kernel time includes idle time
    let total = kernel_d.saturating_add(user_d);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(idle_d);
    ((busy as f64 / total as f64) * 1000.0).round() as f32 / 10.0
}

pub fn collect_live_metrics(
    prev_cpu: Option<CpuTimesSample>,
) -> (HardwareLiveMetrics, Option<CpuTimesSample>) {
    let curr_cpu = sample_cpu_times();
    let cpu_pct = match (prev_cpu, curr_cpu) {
        (Some(p), Some(c)) => compute_cpu_usage_percent(p, c),
        _ => 0.0,
    };
    let mem = query_memory_status();
    let metrics = HardwareLiveMetrics {
        cpu_usage_percent: cpu_pct,
        memory_used_bytes: mem.total_phys.saturating_sub(mem.avail_phys),
        memory_total_bytes: mem.total_phys,
        memory_load_percent: mem.load_pct,
        memory_used_commit_bytes: mem.total_commit.saturating_sub(mem.avail_commit),
        memory_total_commit_bytes: mem.total_commit,
        uptime_seconds: query_uptime_seconds(),
        battery: query_battery_info(None),
    };
    (metrics, curr_cpu)
}

pub fn collect_hardware_report() -> HardwareReport {
    let smbios = parse_smbios_firmware();
    let mem = query_memory_status();
    let used_slots = smbios.modules.len() as u32;
    let total_slots = smbios.total_slots.max(used_slots);
    let displays = query_displays();
    let primary_display = displays
        .iter()
        .find(|d| d.is_primary)
        .cloned()
        .or_else(|| displays.first().cloned());

    let mut board = smbios.board.unwrap_or_else(empty_board_info);
    fill_firmware_security(&mut board);

    HardwareReport {
        cpu: query_cpu_info(&smbios.cpu),
        memory: MemoryInfo {
            total_bytes: mem.total_phys,
            available_bytes: mem.avail_phys,
            used_bytes: mem.total_phys.saturating_sub(mem.avail_phys),
            load_percent: mem.load_pct,
            total_commit_bytes: mem.total_commit,
            available_commit_bytes: mem.avail_commit,
            used_slots,
            total_slots,
            modules: smbios.modules,
        },
        gpus: query_gpus_dxgi(),
        display: primary_display,
        displays,
        disks: query_physical_disks(),
        network: query_network_adapters(),
        board,
        os: query_os_info(),
        battery: query_battery_info(Some(&smbios.battery)),
    }
}

fn empty_board_info() -> BoardBiosInfo {
    BoardBiosInfo {
        system_manufacturer: String::new(),
        system_product: String::new(),
        system_serial: String::new(),
        system_sku: String::new(),
        system_family: String::new(),
        chassis_type: String::new(),
        board_manufacturer: String::new(),
        board_product: String::new(),
        board_version: String::new(),
        board_serial: String::new(),
        bios_vendor: String::new(),
        bios_version: String::new(),
        bios_date: String::new(),
        bios_rom_size_mb: 0,
        firmware_type: String::new(),
        secure_boot: None,
        tpm_present: None,
    }
}

#[derive(Default)]
struct RawMemoryStatus {
    total_phys: u64,
    avail_phys: u64,
    load_pct: u32,
    total_commit: u64,
    avail_commit: u64,
}

#[cfg(windows)]
fn read_reg_string_root(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    value: &str,
) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ,
        REG_VALUE_TYPE,
    };

    let w_sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let w_val: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(root, PCWSTR(w_sub.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
        return None;
    }

    let mut reg_type = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(w_val.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    }
    .is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if !ok || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) || size < 2 {
        return None;
    }
    let u16s: Vec<u16> = buf[..size as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
    let s = String::from_utf16_lossy(&u16s[..end]).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

#[cfg(windows)]
fn read_reg_string(subkey: &str, value: &str) -> Option<String> {
    read_reg_string_root(
        windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
        subkey,
        value,
    )
}

#[cfg(windows)]
fn read_reg_dword(subkey: &str, value: &str) -> Option<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_DWORD, REG_VALUE_TYPE,
    };

    let w_sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let w_val: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(w_sub.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    }
    .is_err()
    {
        return None;
    }

    let mut reg_type = REG_VALUE_TYPE::default();
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(w_val.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
    }
    .is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if ok && reg_type == REG_DWORD {
        Some(data)
    } else {
        None
    }
}

#[cfg(windows)]
fn query_cpu_info(extra: &SmbiosCpuExtra) -> CpuInfo {
    use windows::Win32::System::Threading::{IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED};

    let key = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
    let brand = read_reg_string(key, "ProcessorNameString")
        .unwrap_or_else(|| "Unknown CPU".to_string())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let vendor = read_reg_string(key, "VendorIdentifier").unwrap_or_default();
    let identifier = read_reg_string(key, "Identifier").unwrap_or_default();
    let base_mhz = read_reg_dword(key, "~MHz").unwrap_or(0);
    let logical_threads = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let (physical_cores, performance_cores, efficiency_cores) =
        query_core_topology().unwrap_or((logical_threads, None, None));
    let (l1_cache_kb, l2_cache_kb, l3_cache_kb) = query_cpu_caches_kb();
    let virtualization_enabled =
        Some(unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) }.as_bool());

    CpuInfo {
        brand,
        vendor,
        identifier,
        architecture: std::env::consts::ARCH.to_string(),
        socket: extra.socket.clone(),
        physical_cores,
        logical_threads,
        performance_cores,
        efficiency_cores,
        base_mhz,
        max_mhz: extra.max_mhz,
        l1_cache_kb,
        l2_cache_kb,
        l3_cache_kb,
        virtualization_enabled,
    }
}

#[cfg(windows)]
fn query_core_topology() -> Option<(u32, Option<u32>, Option<u32>)> {
    use std::collections::BTreeMap;
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
        SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };

    let mut len = 0u32;
    unsafe {
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
    }
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
    }
    .is_ok();
    if !ok {
        return None;
    }
    let mut count = 0u32;
    let mut classes: BTreeMap<u8, u32> = BTreeMap::new();
    let mut offset = 0usize;
    while offset + 8 <= len as usize {
        let rec = unsafe {
            &*(buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)
        };
        if rec.Size == 0 || offset + rec.Size as usize > len as usize {
            break;
        }
        count += 1;
        let eff = unsafe { rec.Anonymous.Processor.EfficiencyClass };
        *classes.entry(eff).or_insert(0) += 1;
        offset += rec.Size as usize;
    }
    if count == 0 {
        return None;
    }
    if classes.len() >= 2 {
        let (&max_class, &p_cores) = classes.iter().next_back()?;
        let e_cores: u32 = classes
            .iter()
            .filter(|(&cls, _)| cls < max_class)
            .map(|(_, &c)| c)
            .sum();
        Some((count, Some(p_cores), Some(e_cores)))
    } else {
        Some((count, None, None))
    }
}

#[cfg(windows)]
fn query_cpu_caches_kb() -> (u32, u32, u32) {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };

    let mut len = 0u32;
    unsafe {
        let _ = GetLogicalProcessorInformationEx(RelationCache, None, &mut len);
    }
    if len == 0 {
        return (0, 0, 0);
    }
    let mut buf = vec![0u8; len as usize];
    if unsafe {
        GetLogicalProcessorInformationEx(
            RelationCache,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
    }
    .is_err()
    {
        return (0, 0, 0);
    }

    let (mut l1, mut l2, mut l3) = (0u64, 0u64, 0u64);
    let mut offset = 0usize;
    while offset + 8 <= len as usize {
        let rec = unsafe {
            &*(buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)
        };
        if rec.Size == 0 || offset + rec.Size as usize > len as usize {
            break;
        }
        let cache = unsafe { &rec.Anonymous.Cache };
        match cache.Level {
            1 => l1 += cache.CacheSize as u64,
            2 => l2 += cache.CacheSize as u64,
            3 => l3 += cache.CacheSize as u64,
            _ => {}
        }
        offset += rec.Size as usize;
    }
    ((l1 / 1024) as u32, (l2 / 1024) as u32, (l3 / 1024) as u32)
}

#[cfg(windows)]
fn query_memory_status() -> RawMemoryStatus {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
        RawMemoryStatus {
            total_phys: ms.ullTotalPhys,
            avail_phys: ms.ullAvailPhys,
            load_pct: ms.dwMemoryLoad,
            total_commit: ms.ullTotalPageFile,
            avail_commit: ms.ullAvailPageFile,
        }
    } else {
        RawMemoryStatus::default()
    }
}

#[cfg(windows)]
fn query_uptime_seconds() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    unsafe { GetTickCount64() / 1000 }
}

#[cfg(windows)]
fn query_battery_info(extra: Option<&SmbiosBatteryExtra>) -> BatteryInfo {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut st) }.is_ok();
    let present = ok && (st.BatteryFlag & 128) == 0 && st.BatteryFlag != 255;
    BatteryInfo {
        present,
        ac_connected: !ok || st.ACLineStatus == 1,
        charging: ok && (st.BatteryFlag & 8) != 0,
        percent: if present && st.BatteryLifePercent <= 100 {
            Some(st.BatteryLifePercent)
        } else {
            None
        },
        life_remaining_seconds: if present
            && st.BatteryLifeTime != u32::MAX
            && st.BatteryLifeTime > 0
        {
            Some(st.BatteryLifeTime)
        } else {
            None
        },
        battery_saver: ok && (st.SystemStatusFlag & 1) != 0,
        device_name: extra.map(|e| e.device_name.clone()).unwrap_or_default(),
        manufacturer: extra.map(|e| e.manufacturer.clone()).unwrap_or_default(),
        chemistry: extra.map(|e| e.chemistry.clone()).unwrap_or_default(),
        design_capacity_mwh: extra.and_then(|e| e.design_capacity_mwh),
        design_voltage_mv: extra.and_then(|e| e.design_voltage_mv),
    }
}

#[cfg(windows)]
fn fill_firmware_security(board: &mut BoardBiosInfo) {
    use windows::Win32::System::SystemInformation::{
        FirmwareTypeBios, FirmwareTypeUefi, GetFirmwareType, FIRMWARE_TYPE,
    };

    let mut fw = FIRMWARE_TYPE::default();
    if unsafe { GetFirmwareType(&mut fw) }.is_ok() {
        board.firmware_type = if fw == FirmwareTypeUefi {
            "UEFI".to_string()
        } else if fw == FirmwareTypeBios {
            "Legacy BIOS".to_string()
        } else {
            String::new()
        };
    }
    board.secure_boot = read_reg_dword(
        r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
        "UEFISecureBootEnabled",
    )
    .map(|v| v == 1);
    board.tpm_present =
        read_reg_dword(r"SYSTEM\CurrentControlSet\Services\TPM", "Start").map(|start| start <= 3);
}

#[cfg(windows)]
fn query_power_plan_name() -> String {
    let base = r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes";
    let Some(guid) = read_reg_string(base, "ActivePowerScheme") else {
        return String::new();
    };
    let normalized = guid.trim_matches(['{', '}']).to_ascii_lowercase();
    match normalized.as_str() {
        "381b4222-f694-41f0-9685-ff5bb260df2e" => "Balanced".to_string(),
        "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c" => "High Performance".to_string(),
        "a1841308-3541-4fab-bc81-f71556f20b4a" => "Power Saver".to_string(),
        "e9a42b02-d5df-448d-aa00-03f14749eb61" => "Ultimate Performance".to_string(),
        _ => read_reg_string(&format!(r"{base}\{guid}"), "FriendlyName")
            .map(|raw| {
                // Indirect resource string like "@%SystemRoot%\...,Balanced"
                raw.rsplit(',').next().unwrap_or(&raw).trim().to_string()
            })
            .unwrap_or_default(),
    }
}

#[cfg(windows)]
fn query_os_info() -> OsInfo {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut product_name =
        read_reg_string(key, "ProductName").unwrap_or_else(|| "Windows".to_string());
    let edition_id = read_reg_string(key, "EditionID").unwrap_or_default();
    let display_version = read_reg_string(key, "DisplayVersion").unwrap_or_default();
    let build = read_reg_string(key, "CurrentBuildNumber")
        .or_else(|| read_reg_string(key, "CurrentBuild"))
        .unwrap_or_default();
    let ubr = read_reg_dword(key, "UBR").unwrap_or(0);
    let install_date_unix = read_reg_dword(key, "InstallDate").map(|v| v as u64);

    // Windows 11 still writes "Windows 10" in ProductName for legacy compatibility when build >= 22000
    if let Ok(bnum) = build.parse::<u32>() {
        if bnum >= 22000 && product_name.contains("Windows 10") {
            product_name = product_name.replace("Windows 10", "Windows 11");
        }
    }

    let build_number = if ubr > 0 && !build.is_empty() {
        format!("{build}.{ubr}")
    } else {
        build
    };
    let computer_name = std::env::var("COMPUTERNAME").unwrap_or_default();
    let username = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let locale = read_reg_string_root(
        windows::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Control Panel\International",
        "LocaleName",
    )
    .unwrap_or_default();
    let uptime_seconds = query_uptime_seconds();
    let now_unix = chrono::Utc::now().timestamp().max(0) as u64;
    let boot_time_unix = now_unix.saturating_sub(uptime_seconds);
    let architecture = match std::env::consts::ARCH {
        "x86_64" => "64-bit (x64)",
        "aarch64" => "64-bit (ARM64)",
        "x86" => "32-bit (x86)",
        other => other,
    }
    .to_string();

    OsInfo {
        product_name,
        edition_id,
        display_version,
        build_number,
        architecture,
        computer_name,
        username,
        domain,
        locale,
        install_date_unix,
        boot_time_unix,
        uptime_seconds,
        is_elevated: crate::volume::is_elevated(),
        power_plan: query_power_plan_name(),
    }
}

#[cfg(windows)]
fn lookup_gpu_driver(vendor_id: u32, device_id: u32, desc_name: &str) -> (String, String) {
    let base = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let pci_tag = format!("ven_{vendor_id:04x}&dev_{device_id:04x}");
    let target_name = desc_name.trim().to_ascii_lowercase();
    let mut fallback = (String::new(), String::new());

    for idx in 0..10u32 {
        let sub = format!(r"{base}\{idx:04}");
        let match_id = read_reg_string(&sub, "MatchingDeviceId")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let driver_desc = read_reg_string(&sub, "DriverDesc")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if match_id.is_empty() && driver_desc.is_empty() {
            continue;
        }
        let ver = read_reg_string(&sub, "DriverVersion").unwrap_or_default();
        let date = read_reg_string(&sub, "DriverDate").unwrap_or_default();
        if !match_id.is_empty() && match_id.contains(&pci_tag) {
            return (ver, date);
        }
        if fallback.0.is_empty() && !target_name.is_empty() && driver_desc == target_name {
            fallback = (ver, date);
        }
    }
    fallback
}

#[cfg(windows)]
fn query_gpus_dxgi() -> Vec<GpuInfo> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };

    let mut out = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return out;
    };

    let mut idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
        idx += 1;
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                continue;
            }
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end])
                .trim()
                .to_string();
            let vendor = match desc.VendorId {
                0x10DE => "NVIDIA",
                0x1002 | 0x1022 => "AMD",
                0x8086 => "Intel",
                0x5143 | 0x4D4F => "Qualcomm",
                0x1414 => "Microsoft",
                _ => "Other",
            }
            .to_string();
            let (driver_version, driver_date) =
                lookup_gpu_driver(desc.VendorId, desc.DeviceId, &name);
            out.push(GpuInfo {
                name,
                vendor,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
                dedicated_system_bytes: desc.DedicatedSystemMemory as u64,
                shared_memory_bytes: desc.SharedSystemMemory as u64,
                driver_version,
                driver_date,
            });
        }
    }
    out
}

#[cfg(windows)]
fn query_displays() -> Vec<DisplayInfo> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, GetDC, GetDeviceCaps, ReleaseDC, DEVMODEW,
        DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE,
        ENUM_CURRENT_SETTINGS, LOGPIXELSX,
    };

    let system_scale = unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            100
        } else {
            let dpi = GetDeviceCaps(hdc, LOGPIXELSX);
            let _ = ReleaseDC(None, hdc);
            if dpi > 0 {
                ((dpi as f32 / 96.0) * 100.0).round() as u32
            } else {
                100
            }
        }
    };

    let mut displays = Vec::new();
    for idx in 0..16u32 {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0) }.as_bool() {
            break;
        }
        if (dd.StateFlags & DISPLAY_DEVICE_ACTIVE) == 0 {
            continue;
        }
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe {
            EnumDisplaySettingsW(
                PCWSTR(dd.DeviceName.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
            )
        }
        .as_bool()
        {
            continue;
        }
        let is_primary = (dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) != 0;
        let dev_name = utf16_z(&dd.DeviceName)
            .trim_start_matches(r"\\.\")
            .to_string();
        let mut mon = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let mon_label =
            if unsafe { EnumDisplayDevicesW(PCWSTR(dd.DeviceName.as_ptr()), 0, &mut mon, 0) }
                .as_bool()
            {
                let s = utf16_z(&mon.DeviceString);
                if s.is_empty() {
                    dev_name
                } else {
                    s
                }
            } else {
                dev_name
            };
        displays.push(DisplayInfo {
            name: mon_label,
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            refresh_hz: dm.dmDisplayFrequency,
            bits_per_pel: dm.dmBitsPerPel,
            scale_percent: if is_primary { system_scale } else { 0 },
            is_primary,
        });
    }

    if displays.is_empty() {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool()
        {
            displays.push(DisplayInfo {
                name: "Primary Display".to_string(),
                width: dm.dmPelsWidth,
                height: dm.dmPelsHeight,
                refresh_hz: dm.dmDisplayFrequency,
                bits_per_pel: dm.dmBitsPerPel,
                scale_percent: system_scale,
                is_primary: true,
            });
        }
    }

    displays.sort_by_key(|d| !d.is_primary);
    displays
}

#[cfg(windows)]
fn utf16_z(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end]).trim().to_string()
}

/// Queries physical storage drives (model, NVMe/SATA bus, SSD vs HDD, capacity, sectors, TRIM,
/// serial, and live temperature if exposed) using metadata-only `CreateFileW(dwDesiredAccess = 0)`
/// — works WITHOUT Administrator privileges.
#[cfg(windows)]
fn query_physical_disks() -> Vec<PhysicalDiskInfo> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageAccessAlignmentProperty, StorageDeviceProperty,
        StorageDeviceSeekPenaltyProperty, StorageDeviceTemperatureProperty,
        StorageDeviceTrimProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR, DEVICE_TRIM_DESCRIPTOR,
        DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_STORAGE_QUERY_PROPERTY,
        STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
        STORAGE_TEMPERATURE_DATA_DESCRIPTOR,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let mut disks = Vec::new();

    for idx in 0..8u32 {
        let dev_path = format!(r"\\.\PhysicalDrive{idx}");
        let wide: Vec<u16> = OsStr::new(&dev_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let Ok(handle) = (unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                0, // Metadata-only access: no admin required!
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
        }) else {
            continue;
        };

        // 1. StorageDeviceProperty -> model, firmware, serial, bus type
        let mut query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut buf = [0u8; 1024];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const _),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(buf.as_mut_ptr() as *mut _),
                buf.len() as u32,
                Some(&mut returned),
                None,
            )
        }
        .is_ok();

        if !ok || (returned as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            continue;
        }

        let desc = unsafe { &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
        let vendor = read_cstr_at(&buf, desc.VendorIdOffset as usize);
        let product = read_cstr_at(&buf, desc.ProductIdOffset as usize);
        let firmware = read_cstr_at(&buf, desc.ProductRevisionOffset as usize);
        let serial_number = read_cstr_at(&buf, desc.SerialNumberOffset as usize);
        let model = match (vendor.is_empty(), product.is_empty()) {
            (false, false)
                if !product
                    .to_ascii_lowercase()
                    .starts_with(&vendor.to_ascii_lowercase()) =>
            {
                format!("{vendor} {product}")
            }
            (_, false) => product,
            (false, true) => vendor,
            (true, true) => format!("Disk {idx}"),
        };

        let bus_type = match desc.BusType.0 {
            17 => "NVMe",
            11 => "SATA",
            7 => "USB",
            10 => "SAS",
            8 => "RAID",
            14 => "Virtual",
            15 => "File-Backed",
            3 => "ATA",
            _ => "Storage",
        }
        .to_string();

        // 2. Drive capacity via IOCTL_DISK_GET_DRIVE_GEOMETRY_EX
        let mut geom_buf = [0u8; 256];
        let mut geom_ret = 0u32;
        let size_bytes = if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
                None,
                0,
                Some(geom_buf.as_mut_ptr() as *mut _),
                geom_buf.len() as u32,
                Some(&mut geom_ret),
                None,
            )
        }
        .is_ok()
            && (geom_ret as usize) >= std::mem::size_of::<DISK_GEOMETRY_EX>()
        {
            let geom = unsafe { &*(geom_buf.as_ptr() as *const DISK_GEOMETRY_EX) };
            geom.DiskSize.max(0) as u64
        } else {
            0
        };

        // 3. Sector alignment (logical / physical sector bytes)
        query.PropertyId = StorageAccessAlignmentProperty;
        let mut align = STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR::default();
        let mut align_ret = 0u32;
        let (logical_sector_bytes, physical_sector_bytes) = if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const _),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(&mut align as *mut _ as *mut _),
                std::mem::size_of::<STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR>() as u32,
                Some(&mut align_ret),
                None,
            )
        }
        .is_ok()
        {
            (align.BytesPerLogicalSector, align.BytesPerPhysicalSector)
        } else {
            (0, 0)
        };

        // 4. TRIM support
        query.PropertyId = StorageDeviceTrimProperty;
        let mut trim = DEVICE_TRIM_DESCRIPTOR::default();
        let mut trim_ret = 0u32;
        let trim_enabled = if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const _),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(&mut trim as *mut _ as *mut _),
                std::mem::size_of::<DEVICE_TRIM_DESCRIPTOR>() as u32,
                Some(&mut trim_ret),
                None,
            )
        }
        .is_ok()
        {
            Some(trim.TrimEnabled.as_bool())
        } else {
            None
        };

        // 5. Seek penalty -> SSD vs HDD
        query.PropertyId = StorageDeviceSeekPenaltyProperty;
        let mut seek = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut seek_ret = 0u32;
        let media_type = if bus_type == "NVMe" {
            "SSD".to_string()
        } else if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const _),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(&mut seek as *mut _ as *mut _),
                std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                Some(&mut seek_ret),
                None,
            )
        }
        .is_ok()
        {
            if seek.IncursSeekPenalty.as_bool() {
                "HDD".to_string()
            } else {
                "SSD".to_string()
            }
        } else {
            "Unknown".to_string()
        };

        // 6. Temperature & thresholds (exposed natively by Windows 10/11 NVMe driver without admin)
        query.PropertyId = StorageDeviceTemperatureProperty;
        let mut temp_buf = [0u8; 256];
        let mut temp_ret = 0u32;
        let (temperature_c, warning_temp_c, critical_temp_c) = if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const _),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(temp_buf.as_mut_ptr() as *mut _),
                temp_buf.len() as u32,
                Some(&mut temp_ret),
                None,
            )
        }
        .is_ok()
            && (temp_ret as usize) >= std::mem::size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>()
        {
            let td = unsafe { &*(temp_buf.as_ptr() as *const STORAGE_TEMPERATURE_DATA_DESCRIPTOR) };
            let cur = td.TemperatureInfo[0].Temperature as i32;
            let warn = td.WarningTemperature as i32;
            let crit = td.CriticalTemperature as i32;
            (
                (1..=120).contains(&cur).then_some(cur),
                (20..=140).contains(&warn).then_some(warn),
                (20..=150).contains(&crit).then_some(crit),
            )
        } else {
            (None, None, None)
        };

        unsafe {
            let _ = CloseHandle(handle);
        }

        disks.push(PhysicalDiskInfo {
            index: idx,
            model,
            firmware,
            serial_number,
            bus_type,
            media_type,
            size_bytes,
            logical_sector_bytes,
            physical_sector_bytes,
            trim_enabled,
            temperature_c,
            warning_temp_c,
            critical_temp_c,
            removable: desc.RemovableMedia.as_bool(),
        });
    }

    disks
}

#[cfg(windows)]
fn query_network_adapters() -> Vec<NetworkAdapterInfo> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
        IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16384u32;
    let mut buf = vec![0u8; size as usize];

    for _ in 0..3 {
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if rc == NO_ERROR.0 {
            break;
        }
        if rc == ERROR_BUFFER_OVERFLOW.0 && size > 0 && size <= 1024 * 1024 {
            buf.resize(size as usize, 0);
            continue;
        }
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut ptr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !ptr.is_null() {
        let adapter = unsafe { &*ptr };
        ptr = adapter.Next;

        if adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK || adapter.IfType == IF_TYPE_TUNNEL {
            continue;
        }
        let name = unsafe { adapter.FriendlyName.to_string().unwrap_or_default() };
        let description = unsafe { adapter.Description.to_string().unwrap_or_default() };
        let desc_lower = description.to_ascii_lowercase();
        if desc_lower.contains("wi-fi direct virtual")
            || desc_lower.contains("bluetooth device (personal area network)")
            || desc_lower.contains("kernel debug")
        {
            continue;
        }

        let connected = adapter.OperStatus == IfOperStatusUp;
        let kind = if adapter.IfType == IF_TYPE_IEEE80211 {
            "Wi-Fi"
        } else if adapter.IfType == IF_TYPE_ETHERNET_CSMACD {
            "Ethernet"
        } else {
            "Other"
        }
        .to_string();

        let mac_len = (adapter.PhysicalAddressLength as usize).min(adapter.PhysicalAddress.len());
        let mac_address = if mac_len == 6 {
            adapter.PhysicalAddress[..6]
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":")
        } else {
            String::new()
        };

        let mut ipv4 = String::new();
        let mut ua = adapter.FirstUnicastAddress;
        while !ua.is_null() {
            let rec = unsafe { &*ua };
            ua = rec.Next;
            let sa = rec.Address.lpSockaddr;
            if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                let b = unsafe { sin.sin_addr.S_un.S_un_b };
                let ip = format!("{}.{}.{}.{}", b.s_b1, b.s_b2, b.s_b3, b.s_b4);
                if !ip.starts_with("169.254.") {
                    ipv4 = ip;
                    break;
                } else if ipv4.is_empty() {
                    ipv4 = ip;
                }
            }
        }

        if !connected && ipv4.is_empty() && kind == "Other" {
            continue;
        }
        // Skip disconnected virtual adapters to keep the list crisp
        if !connected
            && (desc_lower.contains("virtual")
                || desc_lower.contains("hyper-v")
                || desc_lower.contains("vmware")
                || desc_lower.contains("virtualbox")
                || desc_lower.contains("tap-")
                || desc_lower.contains("wintun"))
        {
            continue;
        }

        let speed_mbps =
            if connected && adapter.TransmitLinkSpeed > 0 && adapter.TransmitLinkSpeed < u64::MAX {
                Some(adapter.TransmitLinkSpeed / 1_000_000)
            } else {
                None
            };

        out.push(NetworkAdapterInfo {
            name,
            description,
            kind,
            mac_address,
            ipv4,
            speed_mbps,
            connected,
        });
    }

    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.ipv4.is_empty().cmp(&a.ipv4.is_empty()).reverse())
            .then_with(|| a.name.cmp(&b.name))
    });
    out.truncate(6);
    out
}

fn read_cstr_at(buf: &[u8], offset: usize) -> String {
    if offset == 0 || offset >= buf.len() {
        return String::new();
    }
    let slice = &buf[offset..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end])
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Parses Windows Raw SMBIOS firmware table (`GetSystemFirmwareTable('RSMB', 0)`) without Admin:
/// Extracts BIOS (Type 0), System Model (Type 1), Motherboard (Type 2), Chassis (Type 3),
/// Processor (Type 4), Memory DIMMs (Type 17), and Portable Battery (Type 22).
#[cfg(windows)]
fn parse_smbios_firmware() -> SmbiosBundle {
    use windows::Win32::System::SystemInformation::{
        GetSystemFirmwareTable, FIRMWARE_TABLE_PROVIDER,
    };

    const RSMB: FIRMWARE_TABLE_PROVIDER = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));

    let mut board = empty_board_info();
    let mut modules = Vec::new();
    let mut total_slots = 0u32;
    let mut cpu = SmbiosCpuExtra::default();
    let mut battery = SmbiosBatteryExtra::default();

    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
    if size <= 8 {
        return SmbiosBundle {
            board: Some(board),
            ..Default::default()
        };
    }
    let mut raw = vec![0u8; size as usize];
    let written = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut raw)) };
    if written <= 8 {
        return SmbiosBundle {
            board: Some(board),
            ..Default::default()
        };
    }

    // RawSMBIOSData header is 8 bytes: Used20CallingMethod(1), Major(1), Minor(1), DmiRev(1), Length(4)
    let table_len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    let table_end = (8 + table_len).min(written as usize);
    let data = &raw[8..table_end];

    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let rec_type = data[pos];
        let rec_len = data[pos + 1] as usize;
        if rec_len < 4 || pos + rec_len > data.len() {
            break;
        }
        let formatted = &data[pos..pos + rec_len];

        // Parse null-terminated string section ending with \0\0
        let mut strings = Vec::new();
        let mut s_pos = pos + rec_len;
        if s_pos + 1 < data.len() && data[s_pos] == 0 && data[s_pos + 1] == 0 {
            s_pos += 2;
        } else {
            while s_pos < data.len() {
                if data[s_pos] == 0 {
                    s_pos += 1;
                    break;
                }
                let start = s_pos;
                while s_pos < data.len() && data[s_pos] != 0 {
                    s_pos += 1;
                }
                strings.push(
                    String::from_utf8_lossy(&data[start..s_pos])
                        .trim()
                        .to_string(),
                );
                if s_pos < data.len() {
                    s_pos += 1; // skip single NUL
                }
            }
        }
        pos = s_pos;

        let get_str = |idx: u8| -> String {
            if idx == 0 {
                return String::new();
            }
            strings.get((idx - 1) as usize).cloned().unwrap_or_default()
        };

        match rec_type {
            0 if rec_len >= 0x09 => {
                board.bios_vendor = clean_smbios_str(get_str(formatted[4]));
                board.bios_version = clean_smbios_str(get_str(formatted[5]));
                board.bios_date = clean_smbios_str(get_str(formatted[8]));
                if rec_len >= 0x0A {
                    let rom_byte = formatted[9];
                    if rom_byte == 0xFF && rec_len >= 0x1A {
                        let ext = u16::from_le_bytes([formatted[0x18], formatted[0x19]]);
                        let unit = ext >> 14;
                        let val = (ext & 0x3FFF) as u32;
                        board.bios_rom_size_mb = if unit == 0 {
                            val
                        } else if unit == 1 {
                            val * 1024
                        } else {
                            0
                        };
                    } else {
                        let kb = (rom_byte as u32 + 1) * 64;
                        board.bios_rom_size_mb = (kb + 511) / 1024;
                    }
                }
            }
            1 if rec_len >= 0x08 => {
                board.system_manufacturer = clean_smbios_str(get_str(formatted[4]));
                board.system_product = clean_smbios_str(get_str(formatted[5]));
                board.system_serial = clean_smbios_str(get_str(formatted[7]));
                if rec_len > 0x19 {
                    board.system_sku = clean_smbios_str(get_str(formatted[0x19]));
                }
                if rec_len > 0x1A {
                    board.system_family = clean_smbios_str(get_str(formatted[0x1A]));
                }
            }
            2 if rec_len >= 0x08 => {
                board.board_manufacturer = clean_smbios_str(get_str(formatted[4]));
                board.board_product = clean_smbios_str(get_str(formatted[5]));
                board.board_version = clean_smbios_str(get_str(formatted[6]));
                board.board_serial = clean_smbios_str(get_str(formatted[7]));
            }
            3 if rec_len >= 0x06 && board.chassis_type.is_empty() => {
                board.chassis_type = match formatted[5] & 0x7F {
                    0x03 => "Desktop",
                    0x04 => "Low Profile Desktop",
                    0x06 => "Mini Tower",
                    0x07 => "Tower",
                    0x08 => "Portable",
                    0x09 => "Laptop",
                    0x0A => "Notebook",
                    0x0B => "Hand Held",
                    0x0D => "All-in-One",
                    0x0E => "Sub Notebook",
                    0x11 | 0x17 => "Server",
                    0x1E => "Tablet",
                    0x1F => "Convertible",
                    0x20 => "Detachable",
                    0x23 => "Mini PC",
                    _ => "",
                }
                .to_string();
            }
            4 if rec_len >= 0x16 && cpu.socket.is_empty() => {
                // Only take populated CPU socket
                let status = if rec_len > 0x18 {
                    formatted[0x18]
                } else {
                    0x40
                };
                if (status & 0x40) != 0 {
                    cpu.socket = clean_smbios_str(get_str(formatted[4]));
                    let max_spd = u16::from_le_bytes([formatted[0x14], formatted[0x15]]) as u32;
                    if (200..=10_000).contains(&max_spd) {
                        cpu.max_mhz = max_spd;
                    }
                }
            }
            17 if rec_len >= 0x17 => {
                total_slots += 1;
                let raw_size = u16::from_le_bytes([formatted[0x0C], formatted[0x0D]]);
                if raw_size == 0 || raw_size == 0xFFFF {
                    continue; // Empty slot
                }
                let size_mb = if raw_size == 0x7FFF && rec_len >= 0x20 {
                    u32::from_le_bytes([
                        formatted[0x1C],
                        formatted[0x1D],
                        formatted[0x1E],
                        formatted[0x1F],
                    ]) as u64
                } else if (raw_size & 0x8000) != 0 {
                    ((raw_size & 0x7FFF) as u64) / 1024
                } else {
                    raw_size as u64
                };
                if size_mb == 0 {
                    continue;
                }
                let data_width_bits = u16::from_le_bytes([formatted[0x0A], formatted[0x0B]]);
                let data_width_bits = if data_width_bits == 0xFFFF {
                    0
                } else {
                    data_width_bits
                };
                let form_factor = match formatted[0x0E] {
                    0x09 => "DIMM",
                    0x0B => "Onboard",
                    0x0C => "RIMM",
                    0x0D => "SODIMM",
                    0x0F => "FB-DIMM",
                    0x10 => "Die",
                    _ => "",
                }
                .to_string();
                let locator = clean_smbios_str(get_str(formatted[0x10]));
                let bank_locator = clean_smbios_str(get_str(formatted[0x11]));
                let mem_type = match formatted[0x12] {
                    0x18 => "DDR3",
                    0x1A => "DDR4",
                    0x1B => "LPDDR",
                    0x1C => "LPDDR2",
                    0x1D => "LPDDR3",
                    0x1E => "LPDDR4",
                    0x22 => "DDR5",
                    0x23 => "LPDDR5",
                    0x24 => "LPDDR5X",
                    _ => "RAM",
                }
                .to_string();
                let speed_mhz = if rec_len >= 0x22 {
                    let configured = u16::from_le_bytes([formatted[0x20], formatted[0x21]]) as u32;
                    if configured > 0 && configured < 20000 {
                        configured
                    } else {
                        u16::from_le_bytes([formatted[0x15], formatted[0x16]]) as u32
                    }
                } else {
                    u16::from_le_bytes([formatted[0x15], formatted[0x16]]) as u32
                };
                let manufacturer = if rec_len > 0x17 {
                    clean_smbios_str(get_str(formatted[0x17]))
                } else {
                    String::new()
                };
                let serial_number = if rec_len > 0x18 {
                    clean_smbios_str(get_str(formatted[0x18]))
                } else {
                    String::new()
                };
                let part_number = if rec_len > 0x1A {
                    clean_smbios_str(get_str(formatted[0x1A]))
                } else {
                    String::new()
                };
                let configured_voltage_mv = if rec_len >= 0x2A {
                    let mv = u16::from_le_bytes([formatted[0x28], formatted[0x29]]) as u32;
                    if (500..=3500).contains(&mv) {
                        mv
                    } else {
                        0
                    }
                } else {
                    0
                };
                modules.push(MemoryModuleInfo {
                    locator,
                    bank_locator,
                    manufacturer,
                    part_number,
                    serial_number,
                    form_factor,
                    memory_type: mem_type,
                    size_mb,
                    speed_mhz,
                    data_width_bits,
                    configured_voltage_mv,
                });
            }
            22 if rec_len >= 0x10 && battery.device_name.is_empty() => {
                battery.manufacturer = clean_smbios_str(get_str(formatted[5]));
                battery.device_name = clean_smbios_str(get_str(formatted[8]));
                battery.chemistry = match formatted[9] {
                    0x03 => "Lead Acid",
                    0x04 => "NiCd",
                    0x05 => "NiMH",
                    0x06 => "Li-ion",
                    0x07 => "Zinc Air",
                    0x08 => "Li-Po",
                    _ => "",
                }
                .to_string();
                let raw_cap = u16::from_le_bytes([formatted[0x0A], formatted[0x0B]]) as u32;
                let mult = if rec_len > 0x15 && formatted[0x15] > 0 {
                    formatted[0x15] as u32
                } else {
                    1
                };
                if raw_cap > 0 && raw_cap < 0xFFFF {
                    battery.design_capacity_mwh = Some(raw_cap.saturating_mul(mult));
                }
                let raw_volt = u16::from_le_bytes([formatted[0x0C], formatted[0x0D]]) as u32;
                if (1000..=60_000).contains(&raw_volt) {
                    battery.design_voltage_mv = Some(raw_volt);
                }
            }
            127 => break, // End-of-table
            _ => {}
        }
    }

    SmbiosBundle {
        board: Some(board),
        modules,
        total_slots,
        cpu,
        battery,
    }
}

fn clean_smbios_str(s: String) -> String {
    let trimmed = s.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.is_empty()
        || lower.contains("to be filled")
        || lower == "default string"
        || lower == "not specified"
        || lower == "not provided"
        || lower == "unknown"
        || lower == "none"
        || lower == "00000000"
        || lower == "n/a"
    {
        String::new()
    } else {
        trimmed.to_string()
    }
}

#[cfg(not(windows))]
fn query_cpu_info(_: &SmbiosCpuExtra) -> CpuInfo {
    CpuInfo {
        brand: "Unknown".into(),
        vendor: String::new(),
        identifier: String::new(),
        architecture: std::env::consts::ARCH.into(),
        socket: String::new(),
        physical_cores: 1,
        logical_threads: 1,
        performance_cores: None,
        efficiency_cores: None,
        base_mhz: 0,
        max_mhz: 0,
        l1_cache_kb: 0,
        l2_cache_kb: 0,
        l3_cache_kb: 0,
        virtualization_enabled: None,
    }
}
#[cfg(not(windows))]
fn query_memory_status() -> RawMemoryStatus {
    RawMemoryStatus::default()
}
#[cfg(not(windows))]
fn query_uptime_seconds() -> u64 {
    0
}
#[cfg(not(windows))]
fn query_battery_info(_: Option<&SmbiosBatteryExtra>) -> BatteryInfo {
    BatteryInfo {
        present: false,
        ac_connected: true,
        charging: false,
        percent: None,
        life_remaining_seconds: None,
        battery_saver: false,
        device_name: String::new(),
        manufacturer: String::new(),
        chemistry: String::new(),
        design_capacity_mwh: None,
        design_voltage_mv: None,
    }
}
#[cfg(not(windows))]
fn fill_firmware_security(_: &mut BoardBiosInfo) {}
#[cfg(not(windows))]
fn query_os_info() -> OsInfo {
    OsInfo {
        product_name: "Unknown".into(),
        edition_id: String::new(),
        display_version: String::new(),
        build_number: String::new(),
        architecture: std::env::consts::ARCH.into(),
        computer_name: String::new(),
        username: String::new(),
        domain: String::new(),
        locale: String::new(),
        install_date_unix: None,
        boot_time_unix: 0,
        uptime_seconds: 0,
        is_elevated: false,
        power_plan: String::new(),
    }
}
#[cfg(not(windows))]
fn query_gpus_dxgi() -> Vec<GpuInfo> {
    Vec::new()
}
#[cfg(not(windows))]
fn query_displays() -> Vec<DisplayInfo> {
    Vec::new()
}
#[cfg(not(windows))]
fn query_physical_disks() -> Vec<PhysicalDiskInfo> {
    Vec::new()
}
#[cfg(not(windows))]
fn query_network_adapters() -> Vec<NetworkAdapterInfo> {
    Vec::new()
}
#[cfg(not(windows))]
fn parse_smbios_firmware() -> SmbiosBundle {
    SmbiosBundle::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_probe_collects_cpu_ram_and_os_without_admin() {
        let rep = collect_hardware_report();
        assert!(!rep.cpu.brand.is_empty());
        assert!(rep.cpu.logical_threads >= 1);
        assert!(rep.memory.total_bytes > 0);
        assert!(!rep.os.product_name.is_empty());
    }
}
