use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("IO error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("SQLite error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("Scan cancelled by user")]
    Cancelled,
    #[error("Invalid path: {0}")]
    InvalidPath(String),
}

pub type CoreResult<T> = Result<T, CoreError>;

/// Six-tier risk model used uniformly across scanning, rules, UI, and rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RiskTier {
    /// Immutable OS core, installed app bundles, credentials, .pst archives.
    L0,
    /// OS-API-only managed stores (WinSxS, Windows.old, Installer, UserProfiles).
    L1,
    /// Account & cloud sync governance (OneDrive dehydration, Outlook OST, WAM).
    L2,
    /// Developer & AI Agent artifacts (caches, snapshots, relocate candidates).
    L3,
    /// High-confidence regenerable temp/cache/logs.
    L4,
    /// Unknown large files / user decision items.
    L5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleCategory {
    SystemCore,
    WindowsUpdate,
    SystemTemp,
    Ms365Accounts,
    CloudSync,
    AiAgent,
    DevToolchain,
    BrowserCache,
    DesktopApp,
    UnknownLarge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub root: String,
    pub label: String,
    pub filesystem: String,
    pub drive_type: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub free_percent: f64,
    pub is_system_drive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeAccounting {
    pub volume_used_bytes: u64,
    pub measured_ondisk_bytes: u64,
    pub measured_apparent_bytes: u64,
    pub cloud_only_apparent_bytes: u64,
    pub ntfs_gap_bytes: i64,
    pub inaccessible_dirs: u64,
    #[serde(default)]
    pub elevatable_denied_dirs: u64,
    pub is_elevated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReparseEdge {
    pub source_path: String,
    pub target_path: String,
    pub kind: ReparseKind,
    pub target_exists: bool,
    pub cross_volume: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReparseKind {
    Junction,
    Symlink,
    Cloud,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudRootSummary {
    pub path: String,
    pub apparent_bytes: u64,
    pub ondisk_bytes: u64,
    pub cloud_only_files: u64,
    pub local_hydrated_files: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirNode {
    pub path: String,
    pub name: String,
    pub parent_path: Option<String>,
    pub depth: u32,
    pub apparent_bytes: u64,
    pub ondisk_bytes: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub cloud_only_files: u64,
    pub cloud_only_apparent_bytes: u64,
    pub is_reparse_point: bool,
    pub reparse_target: Option<String>,
    pub risk_hint: RiskTier,
    pub category_hint: RuleCategory,
    pub access_denied: bool,
    #[serde(default)]
    pub can_elevate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargeFileEntry {
    pub path: String,
    pub name: String,
    pub apparent_bytes: u64,
    pub ondisk_bytes: u64,
    pub modified_at: Option<DateTime<Utc>>,
    pub is_cloud_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryBreakdown {
    pub category: RuleCategory,
    pub ondisk_bytes: u64,
    pub apparent_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanOptions {
    pub root_path: String,
    /// Maximum directory depth retained in the aggregated node index (full tree is always summed).
    pub max_stored_depth: u32,
    /// Minimum directory size (bytes) stored beyond depth 2 to keep SQLite & IPC lean.
    pub min_stored_bytes: u64,
    /// Number of largest files tracked across the scan.
    pub top_large_files: usize,
    /// Maximum recursion depth inside OneDrive cloud roots (prevents cyclic cloud reparse loops).
    pub max_cloud_depth: u32,
    /// Optional worker thread cap ("balanced" low-resource vs "fast").
    #[serde(default)]
    pub max_threads: Option<usize>,
    /// Lower thread priority to keep the desktop responsive while scanning.
    #[serde(default = "default_true")]
    pub low_priority: bool,
}

fn default_true() -> bool {
    true
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            root_path: "C:\\".to_string(),
            max_stored_depth: 5,
            min_stored_bytes: 10 * 1024 * 1024, // 10 MiB for deep nodes
            top_large_files: 50,
            max_cloud_depth: 14,
            max_threads: None,
            low_priority: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgress {
    pub root_path: String,
    pub scanned_files: u64,
    pub scanned_dirs: u64,
    pub ondisk_bytes: u64,
    pub apparent_bytes: u64,
    pub current_path: String,
    pub elapsed_ms: u64,
    pub preview: ScanPreview,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanPreview {
    pub folders: Vec<ScanPreviewEntry>,
    pub files: Vec<ScanPreviewEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanPreviewEntry {
    pub path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanSnapshot {
    /// Only complete scans with a verified local volume can establish a baseline.
    #[serde(default)]
    pub comparison_scope: Option<String>,
    pub id: String,
    pub root_path: String,
    pub scanned_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub scan_mode: String,
    pub volume: Option<VolumeInfo>,
    pub accounting: VolumeAccounting,
    pub total_files: u64,
    pub total_dirs: u64,
    pub dirs: Vec<DirNode>,
    pub cloud_roots: Vec<CloudRootSummary>,
    pub reparse_edges: Vec<ReparseEdge>,
    pub top_large_files: Vec<LargeFileEntry>,
    pub categories: Vec<CategoryBreakdown>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub id: String,
    pub root_path: String,
    pub scanned_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub volume_free_bytes: u64,
    pub volume_used_bytes: u64,
    pub measured_ondisk_bytes: u64,
    pub total_files: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirGrowthItem {
    pub path: String,
    pub previous_bytes: u64,
    pub current_bytes: u64,
    pub delta_bytes: i64,
    pub category_hint: RuleCategory,
    pub risk_hint: RiskTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub base_snapshot_id: String,
    pub current_snapshot_id: String,
    pub base_scanned_at: DateTime<Utc>,
    pub current_scanned_at: DateTime<Utc>,
    /// Positive means more free space (freed); negative means net consumption (growth).
    pub free_space_delta_bytes: i64,
    /// Positive means directory tree grew.
    pub measured_ondisk_delta_bytes: i64,
    pub inaccessible_dirs: u64,
    pub unattributed_bytes: i64,
    pub top_growers: Vec<DirGrowthItem>,
    pub top_shrinkers: Vec<DirGrowthItem>,
}

/// Returns true if a path belongs to immutable Windows OS core regions that MUST NEVER
/// be elevated into for deep modification or deleted.
pub fn is_system_protected_path(path: &str) -> bool {
    let mut norm = path.trim().replace('/', "\\").to_ascii_lowercase();
    if let Some(stripped) = norm.strip_prefix(r"\\?\") {
        norm = stripped.to_string();
    }
    while norm.ends_with('\\') && norm.len() > 3 {
        norm.pop();
    }
    // Strip drive prefix like "c:" so checks apply regardless of system drive letter
    let tail = if norm.len() >= 2 && norm.as_bytes()[1] == b':' {
        &norm[2..]
    } else {
        norm.as_str()
    };

    const SYSTEM_ROOTS: &[&str] = &[
        "\\windows",
        "\\system volume information",
        "\\recovery",
        "\\$recycle.bin",
        "\\boot",
        "\\efi",
        "\\perflogs",
        "\\msocache",
        "\\program files\\windowsapps",
        "\\program files\\windows defender",
        "\\program files\\windows security",
        "\\programdata\\microsoft\\windows defender",
        "\\documents and settings",
    ];

    for root in SYSTEM_ROOTS {
        if tail == *root
            || tail
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('\\'))
        {
            return true;
        }
    }

    norm.contains("\\resources\\app") || norm.contains(".asar.unpacked")
}

/// Heuristic risk + category classification for directory explorer visualization.
pub fn classify_path_hint(path: &str) -> (RiskTier, RuleCategory) {
    let lower = if path.contains('/') {
        path.to_ascii_lowercase().replace('/', "\\")
    } else {
        path.to_ascii_lowercase()
    };

    if lower.contains("\\windows\\system32")
        || lower.contains("\\windows\\syswow64")
        || lower.ends_with("\\windows\\boot")
        || lower.contains("\\system volume information")
        || lower.contains("\\resources\\app")
        || lower.contains(".asar.unpacked")
    {
        return (RiskTier::L0, RuleCategory::SystemCore);
    }
    if lower.contains("\\windows\\winsxs")
        || lower.contains("\\windows.old")
        || lower.contains("\\$windows.~bt")
        || lower.contains("\\$windows.~ws")
        || lower.contains("\\windows\\installer")
        || lower.contains("\\softwaredistribution")
    {
        return (RiskTier::L1, RuleCategory::WindowsUpdate);
    }
    if lower.contains("\\program files") || lower.contains("\\appdata\\local\\programs") {
        return (RiskTier::L0, RuleCategory::SystemCore);
    }
    if lower.contains("\\onedrive") {
        return (RiskTier::L2, RuleCategory::CloudSync);
    }
    if lower.contains("\\microsoft\\outlook")
        || lower.contains("\\microsoft\\olk")
        || lower.contains("\\microsoft\\oneauth")
        || lower.contains("\\microsoft\\identitycache")
        || lower.contains("\\microsoft\\tokenbroker")
    {
        return (RiskTier::L2, RuleCategory::Ms365Accounts);
    }
    if lower.contains("\\temp\\diagoutputdir")
        || lower.contains("\\appdata\\local\\temp")
        || lower.contains("\\windows\\temp")
        || lower.contains("\\crashdumps")
        || lower.contains("\\d3dscache")
        || lower.ends_with("\\swsetup")
    {
        return (RiskTier::L4, RuleCategory::SystemTemp);
    }
    if lower.contains("\\.codex")
        || lower.contains("\\.claude")
        || lower.contains("\\.gemini")
        || lower.contains("\\.workbuddy")
        || lower.contains("\\.ollama")
        || lower.contains("\\huggingface")
        || lower.contains("\\cursor")
        || lower.contains("\\windsurf")
        || lower.contains("\\antigravity")
        || lower.contains("\\trae")
        || lower.contains("\\ms-playwright")
        || lower.contains("\\appdata\\roaming\\code")
        || lower.contains("-updater")
    {
        return (RiskTier::L3, RuleCategory::AiAgent);
    }
    if lower.contains("\\google\\chrome") || lower.contains("\\microsoft\\edge") {
        let is_cache = lower.split('\\').any(|part| {
            matches!(
                part,
                "cache" | "cache_data" | "code cache" | "gpucache" | "shadercache"
            )
        });
        return if is_cache {
            (RiskTier::L3, RuleCategory::BrowserCache)
        } else {
            (RiskTier::L5, RuleCategory::DesktopApp)
        };
    }
    if lower.contains("\\.cargo")
        || lower.contains("\\.rustup")
        || lower.contains("\\.android")
        || lower.contains("\\.gradle")
        || lower.contains("\\.nuget")
        || lower.contains("\\uv\\cache")
        || lower.contains("\\pip\\cache")
        || lower.contains("\\npm-cache")
        || lower.contains("\\pnpm")
        || lower.contains("\\docker")
    {
        return (RiskTier::L3, RuleCategory::DevToolchain);
    }
    if lower.contains("\\tencent\\")
        || lower.contains("\\larkshell")
        || lower.contains("\\jianyingpro")
        || lower.contains("\\doubao")
    {
        return (RiskTier::L5, RuleCategory::DesktopApp);
    }
    if lower.ends_with("\\windows") || lower.contains("\\windows\\") {
        return (RiskTier::L1, RuleCategory::SystemCore);
    }
    if lower.contains("\\appdata\\local\\")
        || lower.contains("\\appdata\\roaming\\")
        || lower.contains("\\appdata\\locallow\\")
        || lower.contains("\\programdata\\")
    {
        return (RiskTier::L5, RuleCategory::DesktopApp);
    }

    (RiskTier::L5, RuleCategory::UnknownLarge)
}
