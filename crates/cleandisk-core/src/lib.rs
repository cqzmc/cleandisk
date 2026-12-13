pub mod duplicates;
#[cfg(windows)]
mod elevated;
pub mod hardware;
pub mod model;
pub mod reparse;
pub mod scanner;
pub mod snapshot;
pub mod system_diagnostics;
pub mod volume;
#[cfg(windows)]
pub use elevated::{
    run_elevated_scan_with_progress, run_elevated_scan_worker, write_elevated_scan,
};

pub use duplicates::{
    dedupe_file_with_hardlink, scan_duplicates, DuplicateFileCategory, DuplicateFileItem,
    DuplicateGroup, DuplicateProgressCallback, DuplicateScanOptions, DuplicateScanProgress,
    DuplicateScanReport,
};
pub use hardware::{
    collect_hardware_report, collect_live_metrics, sample_cpu_times, BatteryInfo, BoardBiosInfo,
    CpuInfo, CpuTimesSample, DisplayInfo, GpuInfo, HardwareLiveMetrics, HardwareReport, MemoryInfo,
    MemoryModuleInfo, NetworkAdapterInfo, OsInfo, PhysicalDiskInfo,
};
pub use model::*;
pub use reparse::{
    is_cloud_reparse_tag, is_internal_self_junction, probe_reparse_edges_under,
    probe_user_and_programdata_reparse_edges, read_reparse_target, ReparseGraph,
};
pub use scanner::{measure_dir_fast_parallel, scan_path, ScanCancelToken, ScanProgressCallback};
pub use snapshot::{default_db_path, SnapshotStore};
#[cfg(not(windows))]
pub use volume::run_elevated_scan_worker;
#[cfg(not(windows))]
pub fn run_elevated_scan_with_progress(
    target: &str,
    low_priority: bool,
    _: Option<ScanProgressCallback>,
) -> Result<ScanSnapshot, String> {
    run_elevated_scan_worker(target, low_priority)
}
pub use volume::{is_elevated, is_network_path, list_volumes, probe_volume_info};

/// Returns the effective freshness timestamp for age-gated cleanup (`max(modified, created, parent_created)`).
/// Prevents deleting freshly unpacked files (e.g. archive preview or PyInstaller `_MEI*`) whose
/// `modified()` retains an old archive timestamp while `created()` or its unpacked folder's `created()` is recent.
pub fn effective_item_timestamp(
    md: &std::fs::Metadata,
    parent_created: Option<std::time::SystemTime>,
) -> Option<std::time::SystemTime> {
    [md.modified().ok(), md.created().ok(), parent_created]
        .into_iter()
        .flatten()
        .max()
}
