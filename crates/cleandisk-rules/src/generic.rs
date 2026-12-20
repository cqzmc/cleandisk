use crate::evaluator::{
    measure_path_readonly_cancelable, normalize_vol_prefix, path_starts_with_volume,
    strip_verbatim_prefix, CandidateMatch, EvaluationProgress,
};
use crate::schema::{RebuildCost, RuleAction};
use chrono::{Duration, Utc};
use cleandisk_core::{ReparseGraph, RiskTier, RuleCategory};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GenericGroup {
    AppCaches,
    AmbiguousCaches,
    RecentAppCaches,
    TempAndUpdaters,
    CrashDumps,
    OldLogs,
    RecentAppLogs,
    PackageCaches,
    PythonCaches,
    WebBuildCaches,
    RustIncrementalCache,
    BuildArtifacts,
    NodeModules,
    PythonVenvs,
    ProjectTempDirs,
    InstallerArchives,
    AiAndAppDataAudit,
    LocalAiModelsAudit,
    GitWorktrees,
}

impl GenericGroup {
    const ALL: &'static [GenericGroup] = &[
        GenericGroup::AppCaches,
        GenericGroup::AmbiguousCaches,
        GenericGroup::RecentAppCaches,
        GenericGroup::TempAndUpdaters,
        GenericGroup::CrashDumps,
        GenericGroup::OldLogs,
        GenericGroup::RecentAppLogs,
        GenericGroup::PackageCaches,
        GenericGroup::PythonCaches,
        GenericGroup::WebBuildCaches,
        GenericGroup::RustIncrementalCache,
        GenericGroup::BuildArtifacts,
        GenericGroup::NodeModules,
        GenericGroup::PythonVenvs,
        GenericGroup::ProjectTempDirs,
        GenericGroup::InstallerArchives,
        GenericGroup::AiAndAppDataAudit,
        GenericGroup::LocalAiModelsAudit,
        GenericGroup::GitWorktrees,
    ];

    fn meta(self) -> GroupMeta {
        match self {
            Self::AppCaches => GroupMeta {
                rule_id: "generic-app-caches",
                name_zh: "应用与浏览器缓存",
                name_en: "App & browser caches",
                desc_zh: "明确命名的渲染、着色器与字体缓存目录，可安全重建。",
                desc_en: "Unambiguous renderer, shader, and font caches; safely rebuildable.",
                tier: RiskTier::L4,
                category: RuleCategory::BrowserCache,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: false,
                recommended: true,
                min_age_days: None,
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::AmbiguousCaches => GroupMeta {
                rule_id: "generic-ambiguous-caches",
                name_zh: "通用模糊缓存目录（7 天前 · 需复核）",
                name_en: "General cache folders (>7d · review)",
                desc_zh: "名为 cache / caches / thumbnails 的目录（7 天前），默认不勾选。",
                desc_en: "Generic cache / caches / thumbnails folders (>7d); opt-in review.",
                tier: RiskTier::L3,
                category: RuleCategory::DesktopApp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: Some(7),
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::RecentAppCaches => GroupMeta {
                rule_id: "generic-recent-caches",
                name_zh: "近期应用缓存目录（需复核）",
                name_en: "Recent app caches (review)",
                desc_zh: "应用数据与工具配置目录中近期写入的通用缓存（≥10 MB），清理后可能需重建或重下，默认不勾选。",
                desc_en: "Recent generic caches (≥10 MB) in AppData or user dot-dirs; may rebuild or redownload, opt-in only.",
                tier: RiskTier::L3,
                category: RuleCategory::DesktopApp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 10 * MIB,
                min_group_bytes: 10 * MIB,
            },
            Self::TempAndUpdaters => GroupMeta {
                rule_id: "generic-temp-updates",
                name_zh: "临时文件与更新残留",
                name_en: "Temp & updater leftovers",
                desc_zh: "3 天前临时文件及自动更新安装包。",
                desc_en: "Temp files and updater packages (>3d).",
                tier: RiskTier::L3,
                category: RuleCategory::SystemTemp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: false,
                recommended: true,
                min_age_days: Some(3),
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::CrashDumps => GroupMeta {
                rule_id: "generic-crash-dumps",
                name_zh: "崩溃转储与错误报告",
                name_en: "Crash dumps & reports",
                desc_zh: "程序崩溃生成的转储与诊断报告，无需排障可直接清理。",
                desc_en: "Crash dumps and diagnostic reports; safe to clear.",
                tier: RiskTier::L3,
                category: RuleCategory::SystemTemp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::None,
                opt_in_only: false,
                recommended: true,
                min_age_days: Some(3),
                min_entry_bytes: MIB,
                min_group_bytes: MIB,
            },
            Self::OldLogs => GroupMeta {
                rule_id: "generic-old-logs",
                name_zh: "历史运行日志（7 天前）",
                name_en: "Old app logs (>7d)",
                desc_zh: "超过 7 天的应用运行与诊断日志。",
                desc_en: "Application logs older than 7 days.",
                tier: RiskTier::L3,
                category: RuleCategory::SystemTemp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::None,
                opt_in_only: false,
                recommended: true,
                min_age_days: Some(7),
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::RecentAppLogs => GroupMeta {
                rule_id: "generic-recent-logs",
                name_zh: "近期应用日志与崩溃报告（需复核）",
                name_en: "Recent app logs & crash dumps (review)",
                desc_zh: "近期写入的应用日志或崩溃转储（≥10 MB），如无排障需求建议先关闭对应软件后按需清理。",
                desc_en: "Recent app logs or crash dumps (≥10 MB); close the app or verify no debugging is needed before cleaning.",
                tier: RiskTier::L3,
                category: RuleCategory::SystemTemp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::None,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 10 * MIB,
                min_group_bytes: 10 * MIB,
            },
            Self::PackageCaches => GroupMeta {
                rule_id: "generic-pkg-caches",
                name_zh: "包管理器与工具链缓存",
                name_en: "Package & toolchain caches",
                desc_zh: "通过环境变量与通用目录识别的依赖包缓存，清理后下次编译或安装需重新联网下载，默认不勾选。",
                desc_en: "Downloaded package caches discovered via env & conventions; requires redownloading on next build (opt-in).",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 5 * MIB,
                min_group_bytes: 5 * MIB,
            },
            Self::PythonCaches => GroupMeta {
                rule_id: "generic-python-cache",
                name_zh: "Python 字节码与测试缓存",
                name_en: "Python bytecode & test caches",
                desc_zh: "__pycache__、pytest、mypy、ruff 等可重建缓存。",
                desc_en: "__pycache__, pytest, mypy, and ruff caches.",
                tier: RiskTier::L4,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: false,
                recommended: true,
                min_age_days: None,
                min_entry_bytes: 64 * KIB,
                min_group_bytes: 2 * MIB,
            },
            Self::WebBuildCaches => GroupMeta {
                rule_id: "generic-web-build-cache",
                name_zh: "前端构建与打包缓存",
                name_en: "Web build & bundler caches",
                desc_zh: "同级含项目标记的 .next / .vite / .turbo 等缓存。",
                desc_en: "Context-verified .next, .vite, .turbo caches.",
                tier: RiskTier::L4,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: false,
                recommended: true,
                min_age_days: None,
                min_entry_bytes: 5 * MIB,
                min_group_bytes: 5 * MIB,
            },
            Self::RustIncrementalCache => GroupMeta {
                rule_id: "generic-rust-incremental",
                name_zh: "Rust 增量与编译依赖缓存 (target/*/incremental, deps)",
                name_en: "Rust incremental & deps build caches",
                desc_zh: "活跃 Rust 项目中持续膨胀的增量编译与依赖中间产物，可随时重编译且不删除最终可执行文件。",
                desc_en: "Fast-growing incremental & deps caches inside active Rust target/ folders; rebuildable without removing final binaries.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: false,
                recommended: true,
                min_age_days: None,
                min_entry_bytes: 50 * MIB,
                min_group_bytes: 50 * MIB,
            },
            Self::BuildArtifacts => GroupMeta {
                rule_id: "generic-build-artifacts",
                name_zh: "项目编译产物 (target / build / unpackage / dist)",
                name_en: "Project build outputs",
                desc_zh: "同级含项目配置标记的编译输出目录，可重编译。",
                desc_en: "Context-verified build outputs; rebuildable.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 10 * MIB,
                min_group_bytes: 10 * MIB,
            },
            Self::NodeModules => GroupMeta {
                rule_id: "generic-node-modules",
                name_zh: "项目依赖目录 (node_modules)",
                name_en: "Project node_modules",
                desc_zh: "同级含 package.json，可重新安装依赖恢复。",
                desc_en: "Verified by package.json; reinstallable.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 20 * MIB,
                min_group_bytes: 20 * MIB,
            },
            Self::PythonVenvs => GroupMeta {
                rule_id: "generic-python-venvs",
                name_zh: "Python 虚拟环境 (.venv / venv)",
                name_en: "Python virtual environments (.venv)",
                desc_zh: "经 pyvenv.cfg 核验的虚拟环境目录，闲置项目可删除后按依赖清单重建。",
                desc_en: "Verified via pyvenv.cfg; rebuildable from project requirements.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 50 * MIB,
                min_group_bytes: 50 * MIB,
            },
            Self::ProjectTempDirs => GroupMeta {
                rule_id: "generic-project-temp",
                name_zh: "开发临时与测试产出目录 (test-tmp / _tmp)",
                name_en: "Dev temp & test scratch folders",
                desc_zh: "开发目录中的临时解压、测试输出与暂存目录，请确认无需保留后勾选。",
                desc_en: "Temporary scratch, extraction, and test output folders in workspaces; verify before cleaning.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Lossy,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 20 * MIB,
                min_group_bytes: 20 * MIB,
            },
            Self::InstallerArchives => GroupMeta {
                rule_id: "generic-installer-archives",
                name_zh: "历史安装包与系统镜像 (≥100 MB)",
                name_en: "Installers & disk images (≥100 MB)",
                desc_zh: "体积较大的安装程序、离线部署包或系统镜像，确认可重下后可按需清理。",
                desc_en: "Large standalone installers, offline deployment packages, or OS images; review before cleaning.",
                tier: RiskTier::L3,
                category: RuleCategory::DesktopApp,
                action: RuleAction::Quarantine,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 100 * MIB,
                min_group_bytes: 100 * MIB,
            },
            Self::AiAndAppDataAudit => GroupMeta {
                rule_id: "generic-ai-appdata-audit",
                name_zh: "大型 AI / 虚拟机与索引数据（建议迁移）",
                name_en: "Large AI, VM & index stores (relocate)",
                desc_zh: "位于应用数据目录的大型模型、虚拟机镜像或索引库，建议通过目录迁移至数据盘或手动核实。",
                desc_en: "Large VM bundles, local models, embeddings, or search indexes in AppData; relocate or review manually.",
                tier: RiskTier::L3,
                category: RuleCategory::AiAgent,
                action: RuleAction::RelocateRecommend,
                rebuild_cost: RebuildCost::Lossy,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 256 * MIB,
                min_group_bytes: 256 * MIB,
            },
            Self::LocalAiModelsAudit => GroupMeta {
                rule_id: "generic-local-ai-models",
                name_zh: "本地 AI 模型权重文件 (≥500 MB · 只读审计)",
                name_en: "Local AI model weights (≥500 MB · audit)",
                desc_zh: "扫描到的大型本地模型权重（.gguf / .rkllm / .rknn / .safetensors / .onnx 等），仅只读展示，请按需手动归档或迁移。",
                desc_en: "Large local AI model weights (.gguf, .rkllm, .rknn, .safetensors, .onnx); read-only audit for manual review or archiving.",
                tier: RiskTier::L2,
                category: RuleCategory::AiAgent,
                action: RuleAction::InAppGuideOnly,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 500 * MIB,
                min_group_bytes: 500 * MIB,
            },
            Self::GitWorktrees => GroupMeta {
                rule_id: "generic-git-worktrees",
                name_zh: "Git 多工作树副本 (.worktrees · 只读审计)",
                name_en: "Git worktrees (.worktrees · audit)",
                desc_zh: "只读统计并发分支工作树占用；请确认分支已合并后通过 git worktree remove 安全清理，切勿直接强删。",
                desc_en: "Read-only audit of Git worktrees; remove merged branches via `git worktree remove` instead of deleting directly.",
                tier: RiskTier::L2,
                category: RuleCategory::DevToolchain,
                action: RuleAction::InAppGuideOnly,
                rebuild_cost: RebuildCost::Lossy,
                opt_in_only: true,
                recommended: false,
                min_age_days: None,
                min_entry_bytes: 50 * MIB,
                min_group_bytes: 50 * MIB,
            },
        }
    }
}

struct GroupMeta {
    rule_id: &'static str,
    name_zh: &'static str,
    name_en: &'static str,
    desc_zh: &'static str,
    desc_en: &'static str,
    tier: RiskTier,
    category: RuleCategory,
    action: RuleAction,
    rebuild_cost: RebuildCost,
    opt_in_only: bool,
    recommended: bool,
    min_age_days: Option<u64>,
    min_entry_bytes: u64,
    min_group_bytes: u64,
}

#[derive(Debug, Clone)]
struct DiscoveredHit {
    path: String,
    norm: String,
    bytes: u64,
    files: u64,
}

const HARD_SKIP_DIRS: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "windows",
    "winsxs",
    "system32",
    "syswow64",
    "servicing",
    "program files",
    "program files (x86)",
    "windowsapps",
    "recovery",
    "boot",
    "config.msi",
    ".cleandiskvault",
    ".git",
    ".hg",
    ".svn",
    ".ssh",
    ".gnupg",
    ".rustup",
    "windows kits",
    "androidndk",
    "site-packages",
    "dist-packages",
    "onedrive",
    "cyvera",
    "palo alto networks",
    "crowdstrike",
    "sentinelone",
    "sophos",
    "carbon black",
    "trellix",
    "windows defender",
    "windows security",
];

const UNAMBIGUOUS_APP_CACHES: &[&str] = &[
    "cache_data",
    "cacheddata",
    "code cache",
    "gpucache",
    "grshadercache",
    "graphitedawncache",
    "shadercache",
    "shader cache",
    "dawncache",
    "dawnwebgpucache",
    "dawngraphitecache",
    "cachestorage",
    "webcache",
    "inetcache",
    "httpcache",
    "http_cache",
    "media cache",
    "media cache files",
    "thumbcache",
    "d3dscache",
    "dxcache",
    "glcache",
    "blob_storage",
    "cachedextensionvsixs",
    "cachedprofilesdata",
    "imagecache",
    "image_cache",
    "imgcache",
    "fontcache",
    "networkcache",
    "diskcache",
    "disk_cache",
];

const AMBIGUOUS_APP_CACHES: &[&str] = &["cache", "caches", "thumbnails"];

const LOG_DIR_NAMES: &[&str] = &[
    "logs",
    "log",
    "diagnosticlogs",
    "debuglogs",
    "telemetrylogs",
    "traces",
];

const CRASH_DIR_NAMES: &[&str] = &[
    "crashdumps",
    "crashreports",
    "crashreport",
    "crash_reports",
    "minidump",
    "minidumps",
];

const UPDATER_CACHE_NAMES: &[&str] = &[
    "squirreltemp",
    "pending-update",
    "updatecache",
    "update_cache",
    "update-cache",
    "installer_cache",
    "installercache",
    "downloadcache",
    "download_cache",
];

const PKG_CACHE_EXACT: &[&str] = &[
    "_cacache",
    "pnpm-store",
    ".pnpm-store",
    "npm-cache",
    ".npm-cache",
    "yarn-cache",
    "pip-cache",
    "uv-cache",
    "poetry-cache",
    "pnpm-cache",
    "bun-cache",
    "go-cache",
    "go-build",
    "build-cache",
    "gradle-cache",
    "maven-cache",
    "nuget-cache",
    "composer-cache",
    "pub-cache",
    "cargo-cache",
    "conda-pkgs",
    "wheel-cache",
    "cypress-cache",
    "electron-cache",
    "turbo-cache",
    "bazel-cache",
    "ccache",
    "sccache",
    "vcpkg-downloads",
    "vcpkg-cache",
    "ms-playwright",
    "ms-playwright-go",
    "dart-cache",
    "flutter-cache",
    "rust-cache",
    "conda-cache",
    "playwright-cache",
    "pip-download",
    "pip-downloads",
    "vscode-cpptools",
];

const PYTHON_CACHE_NAMES: &[&str] = &[
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".hypothesis",
    ".tox",
    ".nox",
    ".ipynb_checkpoints",
    ".cython",
];

const WEB_BUILD_CACHE_NAMES: &[&str] = &[
    ".next",
    ".nuxt",
    ".turbo",
    ".parcel-cache",
    ".vite",
    ".angular",
    ".svelte-kit",
    ".webpack",
    ".docusaurus",
    "storybook-static",
    "coverage",
];

const SOURCE_OR_CODE_PARENTS: &[&str] = &[
    "src",
    "lib",
    "app",
    "pkg",
    "internal",
    "include",
    "components",
    "modules",
    "services",
    "utils",
    "core",
    "api",
    "routes",
    "pages",
    "controllers",
    "models",
    "views",
    "assets",
    "public",
    "resources",
];

const DB_OR_SYSTEM_LOG_PARENTS: &[&str] = &[
    ".git",
    "mysql",
    "postgres",
    "postgresql",
    "mariadb",
    "mongodb",
    "redis",
    "etcd",
    "kafka",
    "cassandra",
    "sqlite",
    "sqlserver",
    "mssql",
    "eventlog",
    "winevt",
    "pgdata",
    "innodb",
];

/// Folders inside `.cache` that commonly store large AI model weights or active tool runtimes
/// rather than throwaway download caches; we descend past `.cache` instead of wiping them blindly.
const KEEP_INSIDE_DOT_CACHE: &[&str] = &[
    "huggingface",
    "ollama",
    "lm-studio",
    "torch",
    "whisper",
    "modelscope",
    "models",
    "codex-runtimes",
    "clip",
    "diffusers",
    "sentence_transformers",
    "keras",
    "nltk_data",
];

const DIRECT_ENV_PKG_CACHES: &[&str] = &[
    "NPM_CONFIG_CACHE",
    "npm_config_cache",
    "YARN_CACHE_FOLDER",
    "PIP_CACHE_DIR",
    "UV_CACHE_DIR",
    "POETRY_CACHE_DIR",
    "CONDA_PKGS_DIRS",
    "NUGET_PACKAGES",
    "GOCACHE",
    "GOMODCACHE",
    "VCPKG_DOWNLOADS",
    "PLAYWRIGHT_BROWSERS_PATH",
    "CYPRESS_CACHE_FOLDER",
    "ELECTRON_CACHE",
    "PUB_CACHE",
    "COMPOSER_CACHE_DIR",
    "BUN_INSTALL_CACHE_DIR",
];

const COMPOSITE_ENV_PKG_CACHES: &[(&str, &[&str])] = &[
    ("CARGO_HOME", &["registry\\cache", "registry\\src"]),
    ("GRADLE_USER_HOME", &["caches"]),
    ("GOPATH", &["pkg\\mod\\cache"]),
    ("PNPM_HOME", &["store"]),
    ("SBT_IVY_HOME", &["cache"]),
    ("DOTNET_CLI_HOME", &[".nuget\\packages"]),
];

fn normalize_key(path: &str) -> String {
    path.trim()
        .strip_prefix(r"\\?\")
        .unwrap_or(path.trim())
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn paths_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|r| r.starts_with('\\'))
        || b.strip_prefix(a).is_some_and(|r| r.starts_with('\\'))
}

fn btreeset_overlaps(set: &BTreeSet<String>, norm: &str) -> bool {
    if set.is_empty() || norm.is_empty() {
        return false;
    }
    // 1. Exact or ancestor match: O(depth * log N), zero allocs
    let mut cur = norm;
    loop {
        if set.contains(cur) {
            return true;
        }
        let Some(slash) = cur.rfind('\\') else {
            break;
        };
        if slash < 2 {
            break;
        }
        cur = &cur[..slash];
    }
    // 2. Descendant match: O(log N)
    let desc_prefix = format!("{norm}\\");
    set.range(desc_prefix.clone()..)
        .next()
        .is_some_and(|next| next.starts_with(&desc_prefix))
}

fn is_reparse_or_symlink(md: &std::fs::Metadata) -> bool {
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (md.file_attributes() & 0x0400) != 0 {
            return true;
        }
    }
    false
}

fn dir_entry_metadata(entry: &std::fs::DirEntry) -> std::io::Result<std::fs::Metadata> {
    #[cfg(windows)]
    {
        // On Windows, DirEntry::metadata() reads cached WIN32_FIND_DATAW directly
        // (0 extra kernel syscalls) and does NOT follow symlinks/junctions.
        entry.metadata()
    }
    #[cfg(not(windows))]
    {
        std::fs::symlink_metadata(entry.path())
    }
}

/// Shallowly probes (<= 64 direct children) whether a non-AppData / non-`.cache` directory
/// looks like a portable application or game installation root (contains `.exe` alongside
/// runtime markers such as `.dll`, `.pak`, `app.asar`, `UnityPlayer.dll`, `steam_appid.txt`,
/// `unins000.exe`, or `uninstall.exe`). Used in tests; `walk_dir` fuses the exact same check
/// into its own single `read_dir` pass to avoid double directory scans.
#[cfg(test)]
fn looks_like_app_binary_root(dir: &Path, path_lower: &str) -> bool {
    if path_lower.contains("\\appdata\\")
        || path_lower.ends_with("\\appdata")
        || path_lower.contains("\\.cache\\")
        || path_lower.ends_with("\\.cache")
    {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut exe_count = 0usize;
    let mut has_runtime_marker = false;
    let mut has_uninstaller = false;

    for (idx, entry) in rd.flatten().enumerate() {
        if idx >= 64 {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if ft.is_file() {
            if name_lower.ends_with(".exe") {
                exe_count += 1;
                if name_lower == "unins000.exe" || name_lower == "uninstall.exe" {
                    has_uninstaller = true;
                }
            } else if name_lower.ends_with(".dll")
                || name_lower.ends_with(".pak")
                || name_lower == "app.asar"
                || name_lower == "unityplayer.dll"
                || name_lower == "steam_appid.txt"
            {
                has_runtime_marker = true;
            }
        } else if ft.is_dir()
            && name_lower == "resources"
            && entry.path().join("app.asar").is_file()
        {
            has_runtime_marker = true;
        }
        if exe_count > 0 && (has_runtime_marker || (has_uninstaller && exe_count >= 2)) {
            return true;
        }
    }
    false
}

/// Checks if a directory directly holds source code or personal document files (shallow probe, <= 48 entries).
fn looks_like_source_or_user_docs(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    const GUARD_EXTS: &[&str] = &[
        "rs", "py", "ts", "tsx", "js", "jsx", "mjs", "cjs", "go", "java", "kt", "cs", "fs", "vb",
        "cpp", "cc", "cxx", "c", "h", "hpp", "vue", "svelte", "swift", "rb", "php", "scala",
        "docx", "doc", "xlsx", "xls", "pptx", "ppt", "pdf", "psd", "ai", "dwg", "fig", "sketch",
        "sql", "db", "sqlite", "sqlite3", "pst", "ost", "kdbx", "key", "pem", "pfx",
    ];
    for (idx, entry) in rd.flatten().enumerate() {
        if idx >= 48 {
            break;
        }
        let name = entry.file_name();
        let Some(ext) = Path::new(&name).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let ext_lower = ext.to_ascii_lowercase();
        if GUARD_EXTS.contains(&ext_lower.as_str()) {
            return true;
        }
    }
    false
}

fn has_any_sibling_file(parent: &Path, exact_names: &[&str], extensions: &[&str]) -> bool {
    for name in exact_names {
        if parent.join(name).is_file() {
            return true;
        }
    }
    if extensions.is_empty() {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(parent) else {
        return false;
    };
    for (idx, entry) in rd.flatten().enumerate() {
        if idx >= 128 {
            break;
        }
        let name = entry.file_name();
        let p = Path::new(&name);
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if extensions.iter().any(|want| ext.eq_ignore_ascii_case(want))
                && entry.file_type().is_ok_and(|ft| ft.is_file())
            {
                return true;
            }
        }
    }
    false
}

fn has_web_project_marker(parent: &Path) -> bool {
    has_any_sibling_file(
        parent,
        &[
            "package.json",
            "tsconfig.json",
            "turbo.json",
            "angular.json",
            "vite.config.ts",
            "vite.config.js",
            "vite.config.mjs",
            "next.config.js",
            "next.config.mjs",
            "next.config.ts",
            "nuxt.config.ts",
            "nuxt.config.js",
            "svelte.config.js",
            "webpack.config.js",
        ],
        &[],
    )
}

fn has_protected_immediate_child<F>(
    dir: &Path,
    is_protected: &F,
    check_dot_cache_keep: bool,
) -> bool
where
    F: Fn(&str) -> bool,
{
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if is_protected(&p.to_string_lossy()) {
            return true;
        }
        if check_dot_cache_keep {
            let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if KEEP_INSIDE_DOT_CACHE.contains(&lower.as_str()) {
                return true;
            }
        }
    }
    false
}

fn is_safe_updater_dir(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut has_installer = false;
    for (idx, entry) in rd.flatten().enumerate() {
        if idx >= 48 {
            break;
        }
        let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if lower == "pending" && entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            return true;
        }
        if lower.ends_with(".exe")
            || lower.ends_with(".msi")
            || lower.ends_with(".nupkg")
            || lower.ends_with(".blockmap")
            || lower.ends_with(".7z")
            || lower.ends_with(".zip")
            || lower == "installer.exe"
        {
            has_installer = true;
        }
        if lower.ends_with(".dll") {
            return false;
        }
    }
    has_installer
}

/// Classifies a single directory strictly via universal Windows/developer conventions.
/// Returns `Some(group)` when the directory itself is a terminal cleanup candidate (do not descend inside).
fn in_user_dot_dir(path_lower: &str) -> bool {
    let Some(after_users) = path_lower.split_once("\\users\\").map(|(_, rest)| rest) else {
        return false;
    };
    let mut parts = after_users.split('\\');
    let _user = parts.next();
    matches!(parts.next(), Some(seg) if seg.starts_with('.') && seg.len() > 1)
}

fn is_universal_recent_cache_scope(path_lower: &str) -> bool {
    if path_lower.contains("\\programs\\")
        || path_lower.contains("\\packages\\")
        || path_lower.contains("\\plugins\\")
        || path_lower.contains("\\extensions\\")
        || path_lower.contains("\\skills\\")
        || path_lower.contains("\\binaries\\")
        || path_lower.contains("\\resources\\app\\")
    {
        return false;
    }
    path_lower.contains("\\appdata\\")
        || path_lower.contains("\\programdata\\")
        || in_user_dot_dir(path_lower)
}

fn is_universal_recent_log_scope(path_lower: &str) -> bool {
    !(path_lower.contains("\\programs\\")
        || path_lower.contains("\\packages\\")
        || path_lower.contains("\\plugins\\")
        || path_lower.contains("\\resources\\app\\")
        || path_lower.contains("\\.system_generated\\"))
}

fn has_unambiguous_child_cache(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for (idx, entry) in rd.flatten().enumerate() {
        if idx >= 64 {
            break;
        }
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if UNAMBIGUOUS_APP_CACHES.contains(&lower.as_str())
            || matches!(lower.as_str(), "http-v2" | "wheels" | "_cacache")
        {
            return true;
        }
    }
    false
}

fn classify_directory<F>(
    path: &Path,
    parent: &Path,
    name_lower: &str,
    parent_lower: &str,
    path_lower: &str,
    depth: u32,
    is_protected: &F,
) -> Option<GenericGroup>
where
    F: Fn(&str) -> bool,
{
    // Never touch ProgramData\Package Cache (Windows MSI repair cache)
    if name_lower == "package cache" && parent_lower == "programdata" {
        return None;
    }

    // Never touch Microsoft\Protect / Crypto / Credentials / Vault
    if path_lower.contains("\\microsoft\\protect\\")
        || path_lower.contains("\\microsoft\\crypto\\")
        || path_lower.contains("\\credentials\\")
        || path_lower.contains("\\windows\\")
    {
        return None;
    }

    // 1. Package & toolchain caches (exact universal names or standard 2-segment pairs)
    if PKG_CACHE_EXACT.contains(&name_lower) {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == "packages" && parent_lower == ".nuget" {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == "pkgs"
        && (parent_lower == "miniconda3"
            || parent_lower == "anaconda3"
            || parent_lower == "conda"
            || parent_lower == "mambaforge")
    {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == "componentmanager" && parent_lower == "espressif" {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == "nuitka" && path_lower.contains("\\appdata\\local\\") {
        return Some(GenericGroup::PackageCaches);
    }
    if (name_lower == "hyperframes"
        || name_lower == "chrome-devtools-mcp"
        || name_lower == "chroma")
        && parent_lower == ".cache"
    {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == "backup" && parent_lower == "update" && path_lower.contains("\\hbuilderx\\") {
        return Some(GenericGroup::TempAndUpdaters);
    }
    if name_lower == "dist" && parent_lower == "tools" && path_lower.contains("\\esp\\") {
        return Some(GenericGroup::InstallerArchives);
    }
    if name_lower == "caches" && (parent_lower == ".gradle" || parent_lower == "gradle") {
        return Some(GenericGroup::PackageCaches);
    }
    if (name_lower == "cache" || name_lower == "src")
        && parent_lower == "registry"
        && path_lower.contains("\\.cargo\\registry\\")
    {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == "cache"
        && (parent_lower == "pip"
            || parent_lower == "uv"
            || parent_lower == "poetry"
            || parent_lower == "pypoetry"
            || parent_lower == "yarn"
            || parent_lower == "cypress"
            || parent_lower == ".ivy2"
            || (parent_lower == "mod" && path_lower.contains("\\pkg\\mod\\"))
            || (parent_lower == "install" && path_lower.contains("\\.bun\\install\\")))
    {
        return Some(GenericGroup::PackageCaches);
    }
    if (name_lower == "http-v2" || name_lower == "http" || name_lower == "wheels")
        && (parent_lower == "pip" || parent_lower == "pip-cache" || parent_lower == "uv-cache")
    {
        return Some(GenericGroup::PackageCaches);
    }
    if name_lower == ".npm" && path.join("_cacache").is_dir() {
        return None; // Let walker match exact _cacache child
    }
    if name_lower == ".cache" {
        // A shared cache root can contain persistent state and models alongside caches.
        // Descend and recognize supported child caches individually.
        return None;
    }

    // 2. Python bytecode / test / lint caches & verified virtual environments
    if PYTHON_CACHE_NAMES.contains(&name_lower) {
        return Some(GenericGroup::PythonCaches);
    }
    if (name_lower == ".venv"
        || name_lower == "venv"
        || name_lower.starts_with(".venv-")
        || name_lower.starts_with(".venv_")
        || name_lower.starts_with(".venv3")
        || name_lower.ends_with("_env"))
        && !path_lower.contains("\\appdata\\")
        && !path_lower.contains("\\programdata\\")
        && !parent_lower.starts_with('.')
        && path.join("pyvenv.cfg").is_file()
    {
        return Some(GenericGroup::PythonVenvs);
    }

    // 3. Context-verified node_modules (dev workspaces only, never installed app/extension runtimes)
    if name_lower == "node_modules" {
        if !path_lower.contains("\\appdata\\")
            && !path_lower.contains("\\programdata\\")
            && !path_lower.contains("\\.config\\")
            && !path_lower.contains("\\extensions\\")
            && !path_lower.contains("\\plugins\\")
            && parent.join("package.json").is_file()
        {
            return Some(GenericGroup::NodeModules);
        }
        return None;
    }

    // 4. Context-verified web build caches
    if WEB_BUILD_CACHE_NAMES.contains(&name_lower) && has_web_project_marker(parent) {
        return Some(GenericGroup::WebBuildCaches);
    }

    // 5. Context-verified compiled project build artifacts
    if name_lower == "target"
        && has_any_sibling_file(parent, &["Cargo.toml", "pom.xml", "build.sbt"], &[])
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == "obj"
        && has_any_sibling_file(parent, &[], &["csproj", "fsproj", "vbproj", "vcxproj"])
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if (name_lower == "build" || name_lower == "build-verify" || name_lower == "build-dist")
        && has_any_sibling_file(
            parent,
            &[
                "build.gradle",
                "build.gradle.kts",
                "CMakeLists.txt",
                "pubspec.yaml",
                "meson.build",
                "idf_component.yml",
                "sdkconfig",
                "Makefile",
                "package.json",
                "Cargo.toml",
                "pyproject.toml",
            ],
            &[],
        )
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == "managed_components"
        && has_any_sibling_file(
            parent,
            &["CMakeLists.txt", "sdkconfig", "idf_component.yml"],
            &[],
        )
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == "unpackage"
        && has_any_sibling_file(
            parent,
            &["manifest.json", "pages.json", "package.json"],
            &[],
        )
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == ".delivery"
        && has_any_sibling_file(parent, &["project.config.json", "package.json"], &[])
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == "dist"
        && has_any_sibling_file(
            parent,
            &[
                "package.json",
                "Cargo.toml",
                "pyproject.toml",
                "vite.config.ts",
                "vite.config.js",
                "tsconfig.json",
            ],
            &[],
        )
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == ".gradle"
        && has_any_sibling_file(
            parent,
            &[
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
            ],
            &[],
        )
    {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == "cmakefiles" && parent.join("CMakeCache.txt").is_file() {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == ".vs" && has_any_sibling_file(parent, &[], &["sln"]) {
        return Some(GenericGroup::BuildArtifacts);
    }
    if name_lower == ".dart_tool" && parent.join("pubspec.yaml").is_file() {
        return Some(GenericGroup::BuildArtifacts);
    }
    if (name_lower == "test-results"
        || name_lower == "testresults"
        || name_lower == "playwright-report")
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::BuildArtifacts);
    }

    // 5b. Git worktrees read-only audit (never directly quarantined)
    if name_lower == ".worktrees"
        || (name_lower == "worktrees"
            && (parent.join(".git").exists() || parent_lower.starts_with('.')))
    {
        return Some(GenericGroup::GitWorktrees);
    }

    // 5c. Large AI / VM / local index stores inside AppData or tool dot-dirs (relocate recommendation)
    if (name_lower == "vm_bundles"
        || name_lower == "embeddings"
        || name_lower == "search-index"
        || name_lower == "models")
        && (path_lower.contains("\\appdata\\")
            || parent_lower.starts_with('.')
            || path_lower.contains("\\.cache\\"))
    {
        return Some(GenericGroup::AiAndAppDataAudit);
    }
    if name_lower == "officedeploy" && path.join("Office").join("Data").is_dir() {
        return Some(GenericGroup::InstallerArchives);
    }

    // 5d. Dev workspace temporary / scratch / test output folders
    if (name_lower == "test-tmp"
        || name_lower == "tmp-git-bundles"
        || name_lower.starts_with("_tmp_"))
        && parent_lower != "src"
        && parent_lower != "lib"
        && parent_lower != "include"
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::ProjectTempDirs);
    }
    if (name_lower == ".tmp"
        || name_lower.starts_with(".tmp-")
        || name_lower.starts_with("tmp-")
        || (name_lower == ".history" && parent.join(".git").exists()))
        && !SOURCE_OR_CODE_PARENTS.contains(&parent_lower)
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::ProjectTempDirs);
    }
    if name_lower == "tmp"
        && depth >= 2
        && !path_lower.contains("\\appdata\\")
        && !path_lower.contains("\\programdata\\")
        && !SOURCE_OR_CODE_PARENTS.contains(&parent_lower)
        && !looks_like_source_or_user_docs(path)
    {
        return Some(GenericGroup::ProjectTempDirs);
    }

    // 6. Crash dumps & error reports
    if CRASH_DIR_NAMES.contains(&name_lower) {
        return Some(GenericGroup::CrashDumps);
    }
    if name_lower == "reportarchive" && parent_lower == "wer" {
        return Some(GenericGroup::CrashDumps);
    }
    if name_lower == "reports" && (parent_lower == "crashpad" || parent_lower == "sentry") {
        return Some(GenericGroup::CrashDumps);
    }

    // 7. Unambiguous Chromium / Electron / WebView2 / desktop app caches
    if UNAMBIGUOUS_APP_CACHES.contains(&name_lower) {
        return Some(GenericGroup::AppCaches);
    }
    if name_lower == "cache" && path.join("Cache_Data").is_dir() {
        return Some(GenericGroup::AppCaches);
    }
    if AMBIGUOUS_APP_CACHES.contains(&name_lower) {
        // Inside `.cache` parent we still skip kept AI model families
        if SOURCE_OR_CODE_PARENTS.contains(&parent_lower) {
            return None;
        }
        if has_protected_immediate_child(path, is_protected, true) {
            return None;
        }
        if !looks_like_source_or_user_docs(path) {
            return Some(GenericGroup::AmbiguousCaches);
        }
        return None;
    }

    // 8. Temp & updater leftovers
    if UPDATER_CACHE_NAMES.contains(&name_lower) {
        return Some(GenericGroup::TempAndUpdaters);
    }
    if name_lower.ends_with("-updater") && is_safe_updater_dir(path) {
        return Some(GenericGroup::TempAndUpdaters);
    }
    if (name_lower == "temp" || name_lower == "tmp")
        && depth >= 2
        && !SOURCE_OR_CODE_PARENTS.contains(&parent_lower)
    {
        let in_app_or_dot = path_lower.contains("\\appdata\\")
            || parent_lower.starts_with('.')
            || path_lower.contains("\\programdata\\");
        if in_app_or_dot && !looks_like_source_or_user_docs(path) {
            return Some(GenericGroup::TempAndUpdaters);
        }
    }

    // 9. Stale app logs (> 7 days)
    if LOG_DIR_NAMES.contains(&name_lower) && depth >= 2 {
        if SOURCE_OR_CODE_PARENTS.contains(&parent_lower)
            || DB_OR_SYSTEM_LOG_PARENTS.contains(&parent_lower)
            || parent_lower == ".system_generated"
            || path_lower.contains("\\.system_generated\\")
        {
            return None;
        }
        let in_safe_context = path_lower.contains("\\appdata\\")
            || path_lower.contains("\\programdata\\")
            || parent_lower.starts_with('.')
            || in_user_dot_dir(path_lower)
            || name_lower != "log";
        if in_safe_context && !looks_like_source_or_user_docs(path) {
            return Some(GenericGroup::OldLogs);
        }
    }

    None
}

fn should_prune_descent(name_lower: &str, parent_lower: &str, path_lower: &str) -> bool {
    if HARD_SKIP_DIRS.contains(&name_lower) {
        return true;
    }
    if name_lower.starts_with("onedrive - ") {
        return true;
    }
    if name_lower == "node_modules" {
        return true;
    }
    if name_lower == "androidsdk" || name_lower == "system-images" || name_lower == "avd" {
        return true;
    }
    if name_lower == "registry" && parent_lower == ".cargo" {
        return false; // Let walker match cache/src children, then stop
    }
    if parent_lower == ".cache" && KEEP_INSIDE_DOT_CACHE.contains(&name_lower) {
        return true;
    }
    if name_lower == "package cache" && parent_lower == "programdata" {
        return true;
    }
    if name_lower == "app.asar.unpacked"
        || path_lower.ends_with("\\resources\\app")
        || path_lower.ends_with("\\appdata\\local\\programs")
        || name_lower.ends_with(".cleandisk")
    {
        return true;
    }
    false
}

/// Identifies large (>= 100 MiB) standalone installer binaries or disk images outside OS/SDK/app-runtime trees.
fn is_standalone_installer_or_image(name_lower: &str, path_lower: &str) -> bool {
    if path_lower.contains("\\windows\\")
        || path_lower.contains("\\program files\\")
        || path_lower.contains("\\program files (x86)\\")
        || path_lower.contains("\\programdata\\package cache\\")
        || path_lower.contains("\\.android\\")
        || path_lower.contains("\\androidsdk\\")
        || path_lower.contains("\\system-images\\")
        || path_lower.contains("\\.rustup\\")
        || path_lower.contains("\\.cargo\\")
        || path_lower.contains("\\node_modules\\")
        || path_lower.contains("\\target\\")
        || path_lower.contains("\\appdata\\")
    {
        return false;
    }
    if name_lower.ends_with(".iso")
        || name_lower.ends_with(".gho")
        || name_lower.ends_with(".msi")
        || name_lower.ends_with(".msu")
        || name_lower.ends_with(".img")
    {
        return true;
    }
    if name_lower.ends_with(".exe") {
        return name_lower.contains("setup")
            || name_lower.contains("installer")
            || name_lower.contains("install")
            || name_lower.contains("offline")
            || name_lower.contains("-x64")
            || name_lower.contains("_x64")
            || name_lower.contains("amd64");
    }
    false
}

/// Identifies large (>= 500 MiB) standalone local AI model weight files for read-only audit.
fn is_local_ai_model_file(name_lower: &str, path_lower: &str) -> bool {
    if path_lower.contains("\\windows\\")
        || path_lower.contains("\\program files\\")
        || path_lower.contains("\\program files (x86)\\")
        || path_lower.contains("\\node_modules\\")
        || path_lower.contains("\\target\\")
        || path_lower.contains("\\.git\\")
    {
        return false;
    }
    name_lower.ends_with(".gguf")
        || name_lower.ends_with(".ggml")
        || name_lower.ends_with(".rkllm")
        || name_lower.ends_with(".rknn")
        || name_lower.ends_with(".safetensors")
        || name_lower.ends_with(".onnx")
        || name_lower.ends_with(".ckpt")
}

/// Collects package-manager cache paths from standard Windows/cross-platform environment variables
/// residing on `vol_prefix` (including via NTFS junction canonicalization).
fn collect_env_pkg_caches(vol_prefix: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut try_add = |candidate: PathBuf| {
        if !candidate.is_dir() {
            return;
        }
        let raw_s = candidate.to_string_lossy().to_string();
        let resolved = if path_starts_with_volume(&raw_s, vol_prefix) {
            candidate
        } else if let Ok(canon) = std::fs::canonicalize(&candidate) {
            let cs = strip_verbatim_prefix(&canon);
            if path_starts_with_volume(&cs, vol_prefix) {
                PathBuf::from(cs)
            } else {
                return;
            }
        } else {
            return;
        };
        let key = normalize_key(&resolved.to_string_lossy());
        if seen.insert(key) {
            out.push(resolved);
        }
    };

    for var in DIRECT_ENV_PKG_CACHES {
        if let Ok(val) = std::env::var(var) {
            for segment in val.split(';') {
                let s = segment.trim();
                if !s.is_empty() {
                    try_add(PathBuf::from(s));
                }
            }
        }
    }

    for (var, subpaths) in COMPOSITE_ENV_PKG_CACHES {
        if let Ok(val) = std::env::var(var) {
            let base = PathBuf::from(val.trim());
            for sub in *subpaths {
                try_add(base.join(sub));
            }
        }
    }

    out
}

struct WalkCtx<'a, F, P> {
    vol_prefix: String,
    base_checked: usize,
    total_rules: usize,
    base_matched: usize,
    base_bytes: u64,
    max_depth: u32,
    existing_norms: BTreeSet<String>,
    reparse_graph: &'a ReparseGraph,
    is_protected: &'a F,
    cancel: &'a AtomicBool,
    on_progress: Option<&'a P>,
    started: Instant,
    last_emit_ms: AtomicU64,
    found_bytes: AtomicU64,
    found_hits: AtomicUsize,
    hits: Mutex<HashMap<GenericGroup, Vec<DiscoveredHit>>>,
    seen_norms: Mutex<BTreeSet<String>>,
}

impl<'a, F, P> WalkCtx<'a, F, P>
where
    F: Fn(&str) -> bool + Send + Sync,
    P: Fn(EvaluationProgress) + Send + Sync,
{
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn emit_folder(&self, label: &str) {
        if self.is_cancelled() {
            return;
        }
        let Some(cb) = self.on_progress else {
            return;
        };
        let now_ms = self.started.elapsed().as_millis() as u64;
        let last = self.last_emit_ms.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last) >= 150
            && self
                .last_emit_ms
                .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            cb(EvaluationProgress {
                volume: Some(self.vol_prefix.clone()),
                checked_rules: self.base_checked,
                total_rules: self.total_rules,
                matched_rules: self.base_matched + self.found_hits.load(Ordering::Relaxed),
                found_bytes: self.base_bytes + self.found_bytes.load(Ordering::Relaxed),
                current_rule_zh: format!("通用扫描：{label}"),
                current_rule_en: format!("Scanning: {label}"),
            });
        }
    }

    fn already_covered(&self, norm: &str) -> bool {
        btreeset_overlaps(&self.existing_norms, norm)
    }

    fn record_candidate(&self, group: GenericGroup, path: &Path) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let path_str = path.to_string_lossy().to_string();
        if (self.is_protected)(&path_str) || self.reparse_graph.is_live_referenced(&path_str) {
            return false;
        }
        let norm = normalize_key(&path_str);
        if self.already_covered(&norm) {
            return false;
        }
        {
            let mut seen = self.seen_norms.lock().unwrap();
            if btreeset_overlaps(&seen, &norm) {
                return false;
            }
            seen.insert(norm.clone());
        }

        let meta = group.meta();
        let cutoff = meta
            .min_age_days
            .map(|days| SystemTime::from(Utc::now() - Duration::days(days as i64)));

        self.emit_folder(&path_str);
        let (bytes, files) = measure_path_readonly_cancelable(
            path,
            cutoff,
            &[],
            meta.action,
            self.cancel,
            &|path| (self.is_protected)(path) || self.reparse_graph.is_live_referenced(path),
        );

        if self.is_cancelled() || bytes < meta.min_entry_bytes || files == 0 {
            let mut seen = self.seen_norms.lock().unwrap();
            seen.remove(&norm);
            return false;
        }

        self.found_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.found_hits.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.hits.lock().unwrap();
        guard.entry(group).or_default().push(DiscoveredHit {
            path: path_str,
            norm,
            bytes,
            files,
        });
        true
    }

    fn record_file_candidate(&self, group: GenericGroup, path: &Path, bytes: u64) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let meta = group.meta();
        if bytes < meta.min_entry_bytes {
            return false;
        }
        let path_str = path.to_string_lossy().to_string();
        if (self.is_protected)(&path_str) || self.reparse_graph.is_live_referenced(&path_str) {
            return false;
        }
        let norm = normalize_key(&path_str);
        if self.already_covered(&norm) {
            return false;
        }
        {
            let mut seen = self.seen_norms.lock().unwrap();
            if btreeset_overlaps(&seen, &norm) {
                return false;
            }
            seen.insert(norm.clone());
        }
        self.found_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.found_hits.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.hits.lock().unwrap();
        guard.entry(group).or_default().push(DiscoveredHit {
            path: path_str,
            norm,
            bytes,
            files: 1,
        });
        true
    }

    /// Handles a verified Rust `target/` directory (sibling `Cargo.toml`):
    /// - If recently active (<= 7d) and contains `debug/` or `release/` incremental/deps caches,
    ///   splits out the fast-growing regenerable sub-caches (`incremental`, oversized `deps`/`build`)
    ///   so active builds can be slimmed safely without removing running binaries.
    /// - Otherwise (idle > 7d or small target) records the whole `target/` directory under `BuildArtifacts`.
    fn record_rust_target(&self, target_dir: &Path) {
        let cutoff = SystemTime::from(Utc::now() - Duration::days(7));
        let recently_active = [
            target_dir.join("debug").join(".cargo-lock"),
            target_dir.join("debug").join("incremental"),
            target_dir.join("debug"),
            target_dir.join("release").join("incremental"),
            target_dir.join("release"),
            target_dir.to_path_buf(),
        ]
        .iter()
        .filter_map(|p| std::fs::symlink_metadata(p).ok())
        .filter_map(|m| m.modified().ok())
        .any(|t| t >= cutoff);

        if recently_active {
            let mut recorded_any = false;
            for profile in ["debug", "release"] {
                let pdir = target_dir.join(profile);
                if !pdir.is_dir() {
                    continue;
                }
                let inc = pdir.join("incremental");
                if inc.is_dir() && self.record_candidate(GenericGroup::RustIncrementalCache, &inc) {
                    recorded_any = true;
                }
                for heavy_sub in ["deps", "build"] {
                    let sub = pdir.join(heavy_sub);
                    if sub.is_dir() {
                        // Only surface active deps/build if >= 256 MiB to avoid noisy small rebuild hits
                        let sub_str = sub.to_string_lossy().to_string();
                        if (self.is_protected)(&sub_str)
                            || self.reparse_graph.is_live_referenced(&sub_str)
                        {
                            continue;
                        }
                        let (bytes, files) = measure_path_readonly_cancelable(
                            &sub,
                            None,
                            &[],
                            RuleAction::Quarantine,
                            self.cancel,
                            &|p| (self.is_protected)(p) || self.reparse_graph.is_live_referenced(p),
                        );
                        if !self.is_cancelled() && bytes >= 256 * MIB && files > 0 {
                            let norm = normalize_key(&sub_str);
                            if !self.already_covered(&norm) {
                                let inserted = {
                                    let mut seen = self.seen_norms.lock().unwrap();
                                    if btreeset_overlaps(&seen, &norm) {
                                        false
                                    } else {
                                        seen.insert(norm.clone());
                                        true
                                    }
                                };
                                if inserted {
                                    self.found_bytes.fetch_add(bytes, Ordering::Relaxed);
                                    self.found_hits.fetch_add(1, Ordering::Relaxed);
                                    let mut guard = self.hits.lock().unwrap();
                                    guard
                                        .entry(GenericGroup::RustIncrementalCache)
                                        .or_default()
                                        .push(DiscoveredHit {
                                            path: sub_str,
                                            norm,
                                            bytes,
                                            files,
                                        });
                                    recorded_any = true;
                                }
                            }
                        }
                    }
                }
            }
            if recorded_any {
                return;
            }
        }
        let _ = self.record_candidate(GenericGroup::BuildArtifacts, target_dir);
    }

    fn walk_dir(&self, dir: &Path, depth: u32) {
        if self.is_cancelled() || depth > self.max_depth {
            return;
        }
        let dir_str = dir.to_string_lossy().to_string();
        if depth > 0 && (self.is_protected)(&dir_str) {
            return;
        }
        if depth <= 3 {
            self.emit_folder(&dir_str);
        }

        let dir_lower = dir_str.to_ascii_lowercase();
        let check_portable_root = depth > 0
            && !dir_lower.contains("\\appdata\\")
            && !dir_lower.ends_with("\\appdata")
            && !dir_lower.contains("\\.cache\\")
            && !dir_lower.ends_with("\\.cache");

        let parent_lower = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();

        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };

        // Single-pass directory scan: on Windows `entry.metadata()` reads cached WIN32_FIND_DATAW
        // directly (0 extra kernel syscalls) and does not follow symlinks/junctions.
        let mut exe_count = 0usize;
        let mut has_runtime_marker = false;
        let mut has_uninstaller = false;
        let mut probed = 0usize;
        let mut child_dirs: Vec<(PathBuf, String)> = Vec::new();
        let mut large_files: Vec<(PathBuf, String, u64)> = Vec::new();

        for entry in rd.flatten() {
            if self.is_cancelled() {
                return;
            }
            let Ok(md) = dir_entry_metadata(&entry) else {
                continue;
            };
            if is_reparse_or_symlink(&md) {
                continue;
            }

            if md.is_file() {
                let len = md.len();
                let need_name = (check_portable_root && probed < 64) || len >= 100 * MIB;
                if need_name {
                    let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if check_portable_root && probed < 64 {
                        probed += 1;
                        if name_lower.ends_with(".exe") {
                            exe_count += 1;
                            if name_lower == "unins000.exe" || name_lower == "uninstall.exe" {
                                has_uninstaller = true;
                            }
                        } else if name_lower.ends_with(".dll")
                            || name_lower.ends_with(".pak")
                            || name_lower == "app.asar"
                            || name_lower == "unityplayer.dll"
                            || name_lower == "steam_appid.txt"
                        {
                            has_runtime_marker = true;
                        }
                        if exe_count > 0
                            && (has_runtime_marker || (has_uninstaller && exe_count >= 2))
                        {
                            return;
                        }
                    }
                    if len >= 100 * MIB {
                        large_files.push((entry.path(), name_lower, len));
                    }
                }
                continue;
            }
            if !md.is_dir() {
                continue;
            }

            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let p = entry.path();
            if check_portable_root && probed < 64 {
                probed += 1;
                if name_lower == "resources" && p.join("app.asar").is_file() {
                    has_runtime_marker = true;
                    if exe_count > 0 {
                        return;
                    }
                }
            }
            child_dirs.push((p, name_lower));
        }

        for (p, name_lower, len) in large_files {
            if self.is_cancelled() {
                return;
            }
            let p_lower = p.to_string_lossy().to_ascii_lowercase();
            if is_standalone_installer_or_image(&name_lower, &p_lower) {
                let _ = self.record_file_candidate(GenericGroup::InstallerArchives, &p, len);
            } else if len >= 500 * MIB && is_local_ai_model_file(&name_lower, &p_lower) {
                let _ = self.record_file_candidate(GenericGroup::LocalAiModelsAudit, &p, len);
            }
        }

        let mut next_dirs: Vec<PathBuf> = Vec::new();
        for (p, name_lower) in child_dirs {
            if self.is_cancelled() {
                return;
            }
            if HARD_SKIP_DIRS.contains(&name_lower.as_str())
                || name_lower.starts_with("onedrive - ")
            {
                continue;
            }
            let p_str = p.to_string_lossy().to_string();
            if (self.is_protected)(&p_str) {
                continue;
            }
            let p_lower = p_str.to_ascii_lowercase();

            if let Some(group) = classify_directory(
                &p,
                dir,
                &name_lower,
                &parent_lower,
                &p_lower,
                depth + 1,
                self.is_protected,
            ) {
                if group == GenericGroup::BuildArtifacts
                    && name_lower == "target"
                    && dir.join("Cargo.toml").is_file()
                {
                    self.record_rust_target(&p);
                    continue;
                }
                let mut recorded = self.record_candidate(group, &p);
                if !recorded && !self.is_cancelled() {
                    match group {
                        GenericGroup::OldLogs | GenericGroup::CrashDumps
                            if is_universal_recent_log_scope(&p_lower) =>
                        {
                            recorded = self.record_candidate(GenericGroup::RecentAppLogs, &p);
                        }
                        GenericGroup::AmbiguousCaches
                            if is_universal_recent_cache_scope(&p_lower)
                                && !has_unambiguous_child_cache(&p) =>
                        {
                            recorded = self.record_candidate(GenericGroup::RecentAppCaches, &p);
                        }
                        _ => {}
                    }
                }
                // If an ambiguous cache parent did not qualify (e.g. small or contains unambiguous sub-cache),
                // still descend so unambiguous nested caches (like Cache_Data / http-v2) can match.
                if recorded || group != GenericGroup::AmbiguousCaches {
                    continue;
                }
            }

            if should_prune_descent(&name_lower, &parent_lower, &p_lower) {
                continue;
            }
            next_dirs.push(p);
        }

        if depth <= 4 && next_dirs.len() > 1 {
            next_dirs.into_par_iter().for_each(|sub| {
                if !self.is_cancelled() {
                    self.walk_dir(&sub, depth + 1);
                }
            });
        } else {
            for sub in next_dirs {
                if self.is_cancelled() {
                    return;
                }
                self.walk_dir(&sub, depth + 1);
            }
        }
    }
}

/// Infers common browser / IDE / desktop client host executable names for a cache path
/// so generically discovered caches still enforce running-process skip checks.
pub fn infer_required_closed_processes(path: &str) -> Vec<String> {
    let norm = format!(
        "\\{}\\",
        path.trim()
            .strip_prefix(r"\\?\")
            .unwrap_or(path.trim())
            .replace('/', "\\")
            .trim_matches('\\')
            .to_ascii_lowercase()
    );

    const DIRECT_PATTERNS: &[(&str, &[&str])] = &[
        (r"\google\chrome\user data\", &["chrome.exe"]),
        (r"\microsoft\edge\user data\", &["msedge.exe"]),
        (r"\brave software\brave-browser\user data\", &["brave.exe"]),
        (r"\vivaldi\user data\", &["vivaldi.exe"]),
        (r"\opera software\", &["opera.exe"]),
        (r"\mozilla\firefox\profiles\", &["firefox.exe"]),
        (r"\appdata\roaming\cursor\", &["cursor.exe"]),
        (r"\appdata\roaming\code\", &["code.exe"]),
        (
            r"\appdata\roaming\code - insiders\",
            &["code - insiders.exe"],
        ),
        (r"\appdata\roaming\windsurf\", &["windsurf.exe"]),
        (r"\appdata\roaming\trae\", &["trae.exe"]),
        (r"\appdata\roaming\trae cn\", &["trae.exe"]),
        (r"\appdata\roaming\antigravity\", &["antigravity.exe"]),
        (r"\appdata\roaming\larkshell\", &["lark.exe", "feishu.exe"]),
        (r"\appdata\roaming\dingtalk\", &["dingtalk.exe"]),
        (r"\appdata\roaming\tencent\wechat\", &["wechat.exe"]),
        (
            r"\appdata\roaming\tencent\xwechat\",
            &["weixin.exe", "wechat.exe"],
        ),
        (r"\appdata\roaming\tencent\wxwork\", &["wxwork.exe"]),
        (r"\appdata\roaming\tencent\qq\", &["qq.exe"]),
        (r"\appdata\roaming\tencent\wemeet\", &["wemeetapp.exe"]),
        (r"\appdata\roaming\discord\", &["discord.exe"]),
        (r"\appdata\roaming\slack\", &["slack.exe"]),
        (r"\msteams_8wekyb3d8bbwe\", &["ms-teams.exe"]),
        (r"\appdata\roaming\claude\", &["claude.exe"]),
        (r"\.claude\", &["claude.exe"]),
        (r"\.cargo\registry\", &["cargo.exe", "rustc.exe"]),
        (r"\.bun\install\cache\", &["bun.exe"]),
        (r"\appdata\roaming\cherrystudio\", &["cherrystudio.exe"]),
        (r"\appdata\roaming\chatbox\", &["chatbox.exe"]),
        (r"\appdata\roaming\notion\", &["notion.exe"]),
        (r"\appdata\roaming\obsidian\", &["obsidian.exe"]),
        (r"\appdata\roaming\figma\", &["figma.exe"]),
        (r"\appdata\roaming\postman\", &["postman.exe"]),
        (r"\appdata\roaming\logseq\", &["logseq.exe"]),
        (r"\appdata\local\steam\htmlcache\", &["steam.exe"]),
        (
            r"\appdata\local\epicgameslauncher\",
            &["epicgameslauncher.exe"],
        ),
        (r"\appdata\local\spotify\", &["spotify.exe"]),
        (r"\appdata\roaming\qq\", &["qq.exe"]),
        (r"\appdata\roaming\tdappdesktop\", &["tdappdesktop.exe"]),
        (r"\appdata\roaming\yuque-desktop\", &["yuque.exe"]),
        (r"\appdata\roaming\bilibili\", &["bilibili.exe"]),
        (r"\appdata\roaming\tencent\qqmusic\", &["qqmusic.exe"]),
        (r"\appdata\local\jianyingpro\", &["jianyingpro.exe"]),
        (
            r"\appdata\local\kingsoft\wps office\",
            &["wps.exe", "et.exe", "wpp.exe"],
        ),
        (
            r"\appdata\roaming\kingsoft\office6\",
            &["wps.exe", "et.exe", "wpp.exe"],
        ),
        (
            r"\appdata\roaming\baidu\baidunetdisk\",
            &["baidunetdisk.exe"],
        ),
        (r"\appdata\local\baidunetdisk\", &["baidunetdisk.exe"]),
        (r"\appdata\local\quarkclouddrive\", &["quarkclouddrive.exe"]),
        (
            r"\appdata\roaming\quarkclouddrive\",
            &["quarkclouddrive.exe"],
        ),
        (r"\appdata\local\netease\cloudmusic\", &["cloudmusic.exe"]),
    ];

    // Also match relocated / custom-drive IDE profile folders without false-matching source trees like D:\code\my-app\target.
    const IDE_CACHE_SEGMENTS: &[(&str, &str)] = &[
        (r"\cursor\", "cursor.exe"),
        (r"\code\", "code.exe"),
        (r"\windsurf\", "windsurf.exe"),
        (r"\trae\", "trae.exe"),
        (r"\trae cn\", "trae.exe"),
        (r"\antigravity\", "antigravity.exe"),
    ];
    const IDE_CACHE_SUFFIXES: &[&str] = &[
        r"cache\",
        r"cache_data\",
        r"cacheddata\",
        r"code cache\",
        r"gpucache\",
        r"dawncache\",
        r"dawngraphitecache\",
        r"dawnwebgpucache\",
        r"cachedextensionvsixs\",
        r"cachedprofilesdata\",
        r"logs\",
        r"snapshots\",
        r"service worker\",
        r"webstorage\",
    ];

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |proc_name: &str| {
        let key = proc_name.to_ascii_lowercase();
        if seen.insert(key.clone()) {
            out.push(key);
        }
    };

    for (needle, procs) in DIRECT_PATTERNS {
        if norm.contains(needle) {
            for p in *procs {
                push(p);
            }
        }
    }

    for (seg, proc_name) in IDE_CACHE_SEGMENTS {
        if let Some(pos) = norm.find(seg) {
            let tail = &norm[pos + seg.len()..];
            if IDE_CACHE_SUFFIXES.iter().any(|s| tail.starts_with(s)) {
                push(proc_name);
            }
        }
    }

    out
}

fn path_depth_from_volume(path: &Path, vol_prefix: &str) -> u32 {
    let norm = normalize_key(&path.to_string_lossy());
    let vol = vol_prefix.to_ascii_lowercase();
    let tail = norm
        .strip_prefix(&vol)
        .unwrap_or(&norm)
        .trim_start_matches('\\');
    if tail.is_empty() {
        0
    } else {
        tail.split('\\').filter(|s| !s.is_empty()).count() as u32
    }
}

/// Collects fast, universal user-profile roots on `vol_prefix` (`%LOCALAPPDATA%`, `%APPDATA%`,
/// `%USERPROFILE%\AppData\LocalLow`, and `%USERPROFILE%\.<dotdir>`) for Quick Check so arbitrary
/// third-party software caches/logs/dumps are discovered universally without scanning the entire C: drive.
fn collect_quick_profile_roots(vol_prefix: &str) -> Vec<(PathBuf, u32)> {
    const SKIP_DOT_DIRS: &[&str] = &[
        ".ssh",
        ".gnupg",
        ".rustup",
        ".git",
        ".hg",
        ".svn",
        ".cleandiskvault",
        ".aws",
        ".kube",
        ".azure",
        ".docker",
        ".android",
    ];
    let mut roots: Vec<(PathBuf, u32)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let mut try_push = |p: PathBuf| {
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            return;
        };
        if !md.is_dir() || is_reparse_or_symlink(&md) {
            return;
        }
        let s = p.to_string_lossy().to_string();
        if !path_starts_with_volume(&s, vol_prefix) {
            return;
        }
        let norm = normalize_key(&s);
        if norm.is_empty() || btreeset_overlaps(&seen, &norm) {
            return;
        }
        seen.insert(norm);
        let depth = path_depth_from_volume(&p, vol_prefix);
        roots.push((p, depth));
    };

    for var in ["LOCALAPPDATA", "APPDATA"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                try_push(PathBuf::from(trimmed));
            }
        }
    }

    if let Ok(profile) = std::env::var("USERPROFILE") {
        let profile_dir = PathBuf::from(profile.trim());
        if profile_dir.is_dir() {
            try_push(profile_dir.join("AppData").join("LocalLow"));
            if let Ok(rd) = std::fs::read_dir(&profile_dir) {
                for entry in rd.flatten() {
                    let Ok(md) = dir_entry_metadata(&entry) else {
                        continue;
                    };
                    if !md.is_dir() || is_reparse_or_symlink(&md) {
                        continue;
                    }
                    let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if !name_lower.starts_with('.') || name_lower.len() <= 1 {
                        continue;
                    }
                    if HARD_SKIP_DIRS.contains(&name_lower.as_str())
                        || SKIP_DOT_DIRS.contains(&name_lower.as_str())
                    {
                        continue;
                    }
                    try_push(entry.path());
                }
            }
        }
    }

    roots
}

/// Discovers cleanup candidates universally across any Windows volume (`C:`, `D:`, `E:`, ...)
/// using standard environment variables, universal cache/log/crash/updater conventions, and
/// context-verified project build markers — without hardcoding specific third-party software.
/// Deduplicates strictly against `existing_matched_paths` and enforces `is_protected` + `reparse_graph`.
#[allow(clippy::too_many_arguments)]
pub fn discover_generic_candidates<F, P>(
    volume_root: &str,
    existing_matched_paths: &[String],
    max_depth: u32,
    reparse_graph: &ReparseGraph,
    is_protected: F,
    cancel: &AtomicBool,
    base_checked: usize,
    total_rules: usize,
    base_matched: usize,
    base_bytes: u64,
    on_progress: Option<P>,
) -> Vec<CandidateMatch>
where
    F: Fn(&str) -> bool + Send + Sync,
    P: Fn(EvaluationProgress) + Send + Sync,
{
    discover_generic_candidates_impl(
        volume_root,
        existing_matched_paths,
        max_depth,
        false,
        reparse_graph,
        is_protected,
        cancel,
        base_checked,
        total_rules,
        base_matched,
        base_bytes,
        on_progress,
    )
}

/// Fast scoped universal discovery for Quick Check on the system drive: walks only standard
/// `%LOCALAPPDATA%`, `%APPDATA%`, `%USERPROFILE%\AppData\LocalLow`, and `%USERPROFILE%\.<dotdir>`
/// trees (plus env-var package caches and `%WINDIR%\Temp`/`Minidump`) so unknown third-party apps
/// are universally classified without scanning the entire drive.
#[allow(clippy::too_many_arguments)]
pub fn discover_quick_profile_generic_candidates<F, P>(
    volume_root: &str,
    existing_matched_paths: &[String],
    max_depth: u32,
    reparse_graph: &ReparseGraph,
    is_protected: F,
    cancel: &AtomicBool,
    base_checked: usize,
    total_rules: usize,
    base_matched: usize,
    base_bytes: u64,
    on_progress: Option<P>,
) -> Vec<CandidateMatch>
where
    F: Fn(&str) -> bool + Send + Sync,
    P: Fn(EvaluationProgress) + Send + Sync,
{
    discover_generic_candidates_impl(
        volume_root,
        existing_matched_paths,
        max_depth,
        true,
        reparse_graph,
        is_protected,
        cancel,
        base_checked,
        total_rules,
        base_matched,
        base_bytes,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn discover_generic_candidates_impl<F, P>(
    volume_root: &str,
    existing_matched_paths: &[String],
    max_depth: u32,
    scoped_profile_only: bool,
    reparse_graph: &ReparseGraph,
    is_protected: F,
    cancel: &AtomicBool,
    base_checked: usize,
    total_rules: usize,
    base_matched: usize,
    base_bytes: u64,
    on_progress: Option<P>,
) -> Vec<CandidateMatch>
where
    F: Fn(&str) -> bool + Send + Sync,
    P: Fn(EvaluationProgress) + Send + Sync,
{
    let vol_prefix = normalize_vol_prefix(volume_root);
    let root_path = if vol_prefix.len() == 2 && vol_prefix.ends_with(':') {
        PathBuf::from(format!("{vol_prefix}\\"))
    } else {
        PathBuf::from(volume_root)
    };
    if !root_path.is_dir() || cancel.load(Ordering::Acquire) {
        return Vec::new();
    }

    let existing_norms: BTreeSet<String> = existing_matched_paths
        .iter()
        .map(|s| normalize_key(s))
        .filter(|s| !s.is_empty())
        .collect();

    let ctx = WalkCtx {
        vol_prefix: vol_prefix.clone(),
        base_checked,
        total_rules,
        base_matched,
        base_bytes,
        max_depth,
        existing_norms,
        reparse_graph,
        is_protected: &is_protected,
        cancel,
        on_progress: on_progress.as_ref(),
        started: Instant::now(),
        last_emit_ms: AtomicU64::new(0),
        found_bytes: AtomicU64::new(0),
        found_hits: AtomicUsize::new(0),
        hits: Mutex::new(HashMap::new()),
        seen_norms: Mutex::new(BTreeSet::new()),
    };

    // Pass 1: Standard environment-variable cache directories residing on this volume
    for env_path in collect_env_pkg_caches(&vol_prefix) {
        if ctx.is_cancelled() {
            return Vec::new();
        }
        ctx.record_candidate(GenericGroup::PackageCaches, &env_path);
    }

    // Pass 2: Standard %WINDIR%\Temp if scanning system drive and not already covered
    if let Ok(windir) = std::env::var("WINDIR") {
        let win_temp = PathBuf::from(&windir).join("Temp");
        if path_starts_with_volume(&win_temp.to_string_lossy(), &vol_prefix) && win_temp.is_dir() {
            ctx.record_candidate(GenericGroup::TempAndUpdaters, &win_temp);
        }
        let win_minidump = PathBuf::from(&windir).join("Minidump");
        if path_starts_with_volume(&win_minidump.to_string_lossy(), &vol_prefix)
            && win_minidump.is_dir()
        {
            ctx.record_candidate(GenericGroup::CrashDumps, &win_minidump);
        }
    }

    // Pass 3: Generic walk (either fast user-profile scoped roots or full volume)
    if scoped_profile_only {
        let roots = collect_quick_profile_roots(&vol_prefix);
        roots.into_par_iter().for_each(|(root, base_depth)| {
            if !ctx.is_cancelled() {
                ctx.walk_dir(&root, base_depth);
            }
        });
    } else {
        ctx.walk_dir(&root_path, 0);
    }

    if ctx.is_cancelled() {
        return Vec::new();
    }

    let mut grouped = ctx.hits.into_inner().unwrap();
    let mut out = Vec::new();

    for &group in GenericGroup::ALL {
        let Some(mut entries) = grouped.remove(&group) else {
            continue;
        };
        // Remove nested overlaps inside the same group
        entries.sort_by_key(|a| a.norm.len());
        let mut deduped: Vec<DiscoveredHit> = Vec::new();
        for hit in entries {
            if !deduped.iter().any(|k| paths_overlap(&k.norm, &hit.norm)) {
                deduped.push(hit);
            }
        }
        deduped.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));

        // Cap extreme fragmentation (e.g. hundreds of tiny __pycache__ folders) to keep plans manageable
        if deduped.len() > 200 {
            deduped.truncate(200);
        }

        let total_bytes: u64 = deduped.iter().map(|h| h.bytes).sum();
        let total_files: u64 = deduped.iter().map(|h| h.files).sum();
        let meta = group.meta();
        if total_bytes < meta.min_group_bytes || deduped.is_empty() {
            continue;
        }

        let mut inferred_procs: Vec<String> = Vec::new();
        let mut seen_procs: HashSet<String> = HashSet::new();
        for hit in &deduped {
            for proc_name in infer_required_closed_processes(&hit.path) {
                if seen_procs.insert(proc_name.clone()) {
                    inferred_procs.push(proc_name);
                }
            }
        }
        inferred_procs.sort();

        out.push(CandidateMatch {
            rule_id: meta.rule_id.to_string(),
            exclude_patterns: Vec::new(),
            pack_id: "generic-discovery".to_string(),
            name_en: meta.name_en.to_string(),
            name_zh: meta.name_zh.to_string(),
            tier: meta.tier,
            category: meta.category,
            action: meta.action,
            rebuild_cost: meta.rebuild_cost,
            matched_paths: deduped.iter().map(|h| h.path.clone()).collect(),
            matched_path_sizes: deduped.iter().map(|h| h.bytes).collect(),
            eligible_bytes: total_bytes,
            eligible_files: total_files,
            min_age_minutes: None,
            min_age_days: meta.min_age_days,
            need_admin: false,
            guard_eligible: false,
            recommended: meta.recommended,
            opt_in_only: meta.opt_in_only,
            required_closed_processes: inferred_procs,
            description_en: meta.desc_en.to_string(),
            description_zh: meta.desc_zh.to_string(),
        });
    }

    out.sort_by_key(|item| std::cmp::Reverse(item.eligible_bytes));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "cleandisk_generic_test_{}_{}_{}",
                std::process::id(),
                tag,
                id
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn skips_source_code_cache_and_unverified_build_dirs() {
        let tmp = TempTestDir::new("skip");
        let src_cache = tmp.path().join("src").join("cache");
        fs::create_dir_all(&src_cache).unwrap();
        fs::write(src_cache.join("mod.rs"), "pub fn get() {}").unwrap();

        assert_eq!(
            classify_directory(
                &src_cache,
                &tmp.path().join("src"),
                "cache",
                "src",
                &src_cache.to_string_lossy().to_ascii_lowercase(),
                3,
                &|_| false
            ),
            None
        );

        let bare_target = tmp.path().join("notes").join("target");
        fs::create_dir_all(&bare_target).unwrap();
        assert_eq!(
            classify_directory(
                &bare_target,
                &tmp.path().join("notes"),
                "target",
                "notes",
                &bare_target.to_string_lossy().to_ascii_lowercase(),
                2,
                &|_| false
            ),
            None
        );
    }

    #[test]
    fn detects_universal_caches_and_context_verified_artifacts() {
        let tmp = TempTestDir::new("detect");

        let rust_proj = tmp.path().join("demo-rs");
        fs::create_dir_all(rust_proj.join("target")).unwrap();
        fs::write(rust_proj.join("Cargo.toml"), "[package]\nname='demo'").unwrap();
        assert_eq!(
            classify_directory(
                &rust_proj.join("target"),
                &rust_proj,
                "target",
                "demo-rs",
                &rust_proj
                    .join("target")
                    .to_string_lossy()
                    .to_ascii_lowercase(),
                2,
                &|_| false
            ),
            Some(GenericGroup::BuildArtifacts)
        );

        let uv_cache = tmp.path().join("uv-cache");
        fs::create_dir_all(&uv_cache).unwrap();
        assert_eq!(
            classify_directory(
                &uv_cache,
                tmp.path(),
                "uv-cache",
                "root",
                &uv_cache.to_string_lossy().to_ascii_lowercase(),
                1,
                &|_| false
            ),
            Some(GenericGroup::PackageCaches)
        );

        let gpu_cache = tmp.path().join("AnyApp").join("GPUCache");
        fs::create_dir_all(&gpu_cache).unwrap();
        assert_eq!(
            classify_directory(
                &gpu_cache,
                &tmp.path().join("AnyApp"),
                "gpucache",
                "anyapp",
                &gpu_cache.to_string_lossy().to_ascii_lowercase(),
                2,
                &|_| false
            ),
            Some(GenericGroup::AppCaches)
        );

        let pkg_cache = tmp.path().join("ProgramData").join("Package Cache");
        fs::create_dir_all(&pkg_cache).unwrap();
        assert_eq!(
            classify_directory(
                &pkg_cache,
                &tmp.path().join("ProgramData"),
                "package cache",
                "programdata",
                &pkg_cache.to_string_lossy().to_ascii_lowercase(),
                2,
                &|_| false
            ),
            None
        );
    }

    #[test]
    fn protects_ai_models_inside_dot_cache_by_descending() {
        let tmp = TempTestDir::new("dotcache");
        let dot_cache = tmp.path().join(".cache");
        fs::create_dir_all(dot_cache.join("huggingface")).unwrap();
        assert_eq!(
            classify_directory(
                &dot_cache,
                tmp.path(),
                ".cache",
                "user",
                &dot_cache.to_string_lossy().to_ascii_lowercase(),
                2,
                &|_| false
            ),
            None
        );
        assert!(should_prune_descent(
            "huggingface",
            ".cache",
            "c:\\users\\u\\.cache\\huggingface"
        ));
    }

    #[test]
    fn respects_cancel_token_immediately() {
        let tmp = TempTestDir::new("cancel");
        let cancel = AtomicBool::new(true);
        let graph = ReparseGraph::default();
        let res = discover_generic_candidates::<_, fn(EvaluationProgress)>(
            &tmp.path().to_string_lossy(),
            &[],
            4,
            &graph,
            |_| false,
            &cancel,
            0,
            1,
            0,
            0,
            None,
        );
        assert!(res.is_empty());
    }

    #[test]
    fn ambiguous_caches_are_downgraded_to_l3_opt_in_with_7d_age() {
        let tmp = TempTestDir::new("ambiguous");
        let app_dir = tmp.path().join("SomeApp");
        let cache_dir = app_dir.join("cache");
        fs::create_dir_all(&cache_dir).unwrap();
        let group = classify_directory(
            &cache_dir,
            &app_dir,
            "cache",
            "someapp",
            &cache_dir.to_string_lossy().to_ascii_lowercase(),
            2,
            &|_| false,
        );
        assert_eq!(group, Some(GenericGroup::AmbiguousCaches));
        let meta = GenericGroup::AmbiguousCaches.meta();
        assert_eq!(meta.tier, RiskTier::L3);
        assert!(meta.opt_in_only);
        assert_eq!(meta.min_age_days, Some(7));
    }

    #[test]
    fn detects_and_skips_portable_app_binary_root_during_walk() {
        // Place synthetic tree under target/tmp so its path is outside \AppData\ on Windows.
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target")
            .join(format!("cleandisk_portable_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let portable = base.join("PortableTool");
        let inner_gpu = portable.join("GPUCache");
        let inner_cache = portable.join("cache");
        fs::create_dir_all(&inner_gpu).unwrap();
        fs::create_dir_all(&inner_cache).unwrap();
        fs::write(portable.join("tool.exe"), b"MZ").unwrap();
        fs::write(portable.join("runtime.dll"), b"MZ").unwrap();
        // > 2 MiB payload so it would otherwise qualify for GenericGroup::AppCaches!
        fs::write(inner_gpu.join("big.bin"), vec![0u8; 3 * 1024 * 1024]).unwrap();

        let p_lower = portable.to_string_lossy().to_ascii_lowercase();
        assert!(looks_like_app_binary_root(
            &portable,
            r"d:\tools\portabletool"
        ));
        assert!(!looks_like_app_binary_root(
            &portable,
            r"c:\users\dev\appdata\local\portabletool"
        ));
        assert!(!looks_like_app_binary_root(
            &portable,
            r"c:\users\dev\.cache\portabletool"
        ));

        if !p_lower.contains("\\appdata\\") {
            let cancel = AtomicBool::new(false);
            let graph = ReparseGraph::default();
            let is_prot = |_: &str| false;
            let ctx = WalkCtx::<_, fn(EvaluationProgress)> {
                vol_prefix: "D:".to_string(),
                base_checked: 0,
                total_rules: 1,
                base_matched: 0,
                base_bytes: 0,
                max_depth: 5,
                existing_norms: BTreeSet::new(),
                reparse_graph: &graph,
                is_protected: &is_prot,
                cancel: &cancel,
                on_progress: None,
                started: Instant::now(),
                last_emit_ms: AtomicU64::new(0),
                found_bytes: AtomicU64::new(0),
                found_hits: AtomicUsize::new(0),
                hits: Mutex::new(HashMap::new()),
                seen_norms: Mutex::new(BTreeSet::new()),
            };
            ctx.walk_dir(&base, 0);
            let grouped = ctx.hits.into_inner().unwrap();
            assert!(
                grouped.is_empty(),
                "portable app internal caches must never be harvested: {grouped:?}"
            );

            // Control check: a sibling non-portable directory (no .exe/.dll) IS harvested.
            let normal_gpu = base.join("PlainData").join("GPUCache");
            fs::create_dir_all(&normal_gpu).unwrap();
            fs::write(normal_gpu.join("big.bin"), vec![0u8; 3 * 1024 * 1024]).unwrap();
            let ctx2 = WalkCtx::<_, fn(EvaluationProgress)> {
                vol_prefix: "D:".to_string(),
                base_checked: 0,
                total_rules: 1,
                base_matched: 0,
                base_bytes: 0,
                max_depth: 5,
                existing_norms: BTreeSet::new(),
                reparse_graph: &graph,
                is_protected: &is_prot,
                cancel: &cancel,
                on_progress: None,
                started: Instant::now(),
                last_emit_ms: AtomicU64::new(0),
                found_bytes: AtomicU64::new(0),
                found_hits: AtomicUsize::new(0),
                hits: Mutex::new(HashMap::new()),
                seen_norms: Mutex::new(BTreeSet::new()),
            };
            ctx2.walk_dir(&base, 0);
            let grouped2 = ctx2.hits.into_inner().unwrap();
            let app_hits = grouped2
                .get(&GenericGroup::AppCaches)
                .expect("control GPUCache should match");
            assert_eq!(app_hits.len(), 1);
            assert!(app_hits[0].norm.contains("plaindata\\gpucache"));
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_venvs_unpackage_worktrees_project_tmp_and_installers() {
        let tmp = TempTestDir::new("stage123");

        // 1. Python .venv verified via pyvenv.cfg (and unverified dir skipped)
        let venv = tmp.path().join("proj").join(".venv-cad");
        fs::create_dir_all(&venv).unwrap();
        assert_eq!(
            classify_directory(
                &venv,
                &tmp.path().join("proj"),
                ".venv-cad",
                "proj",
                r"d:\workspace\proj\.venv-cad",
                3,
                &|_| false
            ),
            None
        );
        fs::write(venv.join("pyvenv.cfg"), "home = C:\\Python").unwrap();
        assert_eq!(
            classify_directory(
                &venv,
                &tmp.path().join("proj"),
                ".venv-cad",
                "proj",
                r"d:\workspace\proj\.venv-cad",
                3,
                &|_| false
            ),
            Some(GenericGroup::PythonVenvs)
        );

        // 2. uni-app unpackage verified via manifest.json
        let uni = tmp.path().join("uniapp");
        fs::create_dir_all(uni.join("unpackage")).unwrap();
        fs::write(uni.join("manifest.json"), "{}").unwrap();
        assert_eq!(
            classify_directory(
                &uni.join("unpackage"),
                &uni,
                "unpackage",
                "uniapp",
                &uni.join("unpackage").to_string_lossy().to_ascii_lowercase(),
                3,
                &|_| false
            ),
            Some(GenericGroup::BuildArtifacts)
        );

        // 3. Git worktrees read-only audit (InAppGuideOnly, L2)
        let wt = tmp.path().join("repo").join(".worktrees");
        fs::create_dir_all(&wt).unwrap();
        assert_eq!(
            classify_directory(
                &wt,
                &tmp.path().join("repo"),
                ".worktrees",
                "repo",
                &wt.to_string_lossy().to_ascii_lowercase(),
                3,
                &|_| false
            ),
            Some(GenericGroup::GitWorktrees)
        );
        assert_eq!(
            GenericGroup::GitWorktrees.meta().action,
            RuleAction::InAppGuideOnly
        );

        // 4. Dev temp folder test-tmp (even under app/) vs guarded src/tmp
        let ttmp = tmp.path().join("app").join("test-tmp");
        fs::create_dir_all(&ttmp).unwrap();
        assert_eq!(
            classify_directory(
                &ttmp,
                &tmp.path().join("app"),
                "test-tmp",
                "app",
                &ttmp.to_string_lossy().to_ascii_lowercase(),
                3,
                &|_| false
            ),
            Some(GenericGroup::ProjectTempDirs)
        );
        let src_tmp = tmp.path().join("src").join("tmp");
        fs::create_dir_all(&src_tmp).unwrap();
        assert_eq!(
            classify_directory(
                &src_tmp,
                &tmp.path().join("src"),
                "tmp",
                "src",
                &src_tmp.to_string_lossy().to_ascii_lowercase(),
                3,
                &|_| false
            ),
            None
        );

        // 5. Standalone installer detection excludes Android SDK & AppData
        assert!(is_standalone_installer_or_image(
            "ollamasetup.exe",
            r"d:\software\ollamasetup.exe"
        ));
        assert!(is_standalone_installer_or_image(
            "ubuntu.iso",
            r"d:\images\ubuntu.iso"
        ));
        assert!(!is_standalone_installer_or_image(
            "system.img",
            r"d:\users\dev\androidsdk\system-images\android-34\system.img"
        ));
        assert!(!is_standalone_installer_or_image(
            "ram.img",
            r"d:\users\dev\.android\avd\demo.avd\ram.img"
        ));

        // 6. Safety guards: never harvest extension node_modules, dot-tool venvs, or .system_generated logs
        let ext_nm = tmp.path().join("ext").join("node_modules");
        fs::create_dir_all(&ext_nm).unwrap();
        fs::write(tmp.path().join("ext").join("package.json"), "{}").unwrap();
        assert_eq!(
            classify_directory(
                &ext_nm,
                &tmp.path().join("ext"),
                "node_modules",
                "ext",
                r"c:\users\dev\.config\opencode\node_modules",
                4,
                &|_| false
            ),
            None
        );
        let dot_venv = tmp.path().join(".mcp-tool").join("venv");
        fs::create_dir_all(&dot_venv).unwrap();
        fs::write(dot_venv.join("pyvenv.cfg"), "home = C:\\Python").unwrap();
        assert_eq!(
            classify_directory(
                &dot_venv,
                &tmp.path().join(".mcp-tool"),
                "venv",
                ".mcp-tool",
                r"c:\users\dev\.mcp-tool\venv",
                3,
                &|_| false
            ),
            None
        );
        let sys_logs = tmp.path().join(".system_generated").join("logs");
        fs::create_dir_all(&sys_logs).unwrap();
        assert_eq!(
            classify_directory(
                &sys_logs,
                &tmp.path().join(".system_generated"),
                "logs",
                ".system_generated",
                r"c:\users\dev\.tool\brain\conv\.system_generated\logs",
                5,
                &|_| false
            ),
            None
        );

        // 7. Chromium profile Cache containing Cache_Data is unambiguous AppCaches, and nested dot-dir logs match OldLogs
        let chrome_cache = tmp
            .path()
            .join(".chrome-debug-profile")
            .join("Default")
            .join("Cache");
        fs::create_dir_all(chrome_cache.join("Cache_Data")).unwrap();
        assert_eq!(
            classify_directory(
                &chrome_cache,
                chrome_cache.parent().unwrap(),
                "cache",
                "default",
                r"c:\users\dev\.chrome-debug-profile\default\cache",
                4,
                &|_| false
            ),
            Some(GenericGroup::AppCaches)
        );

        let nested_dot_log = tmp.path().join(".zcode").join("cli").join("log");
        fs::create_dir_all(&nested_dot_log).unwrap();
        assert_eq!(
            classify_directory(
                &nested_dot_log,
                nested_dot_log.parent().unwrap(),
                "log",
                "cli",
                r"c:\users\dev\.zcode\cli\log",
                4,
                &|_| false
            ),
            Some(GenericGroup::OldLogs)
        );
    }

    #[test]
    fn recent_unknown_app_logs_and_caches_are_captured_universally_as_opt_in() {
        let tmp = TempTestDir::new("universal_recent");
        // Synthetic tree mimicking C:\Users\alice\.unknown-app\{logs,cache} + AppData\Local\CrashDumps
        let user_root = tmp.path().join("Users").join("alice");
        let unknown_logs = user_root.join(".unknown-tool").join("logs");
        let unknown_cache = user_root.join(".unknown-tool").join("cache");
        let recent_dumps = user_root.join("AppData").join("Local").join("CrashDumps");
        // Guarded case: plugins\cache must NOT be swept into RecentAppCaches
        let plugin_cache = user_root
            .join(".unknown-tool")
            .join("plugins")
            .join("cache");
        for dir in [&unknown_logs, &unknown_cache, &recent_dumps, &plugin_cache] {
            fs::create_dir_all(dir).unwrap();
        }
        let payload = vec![0x41u8; 11 * 1024 * 1024]; // 11 MiB fresh file written right now (<7d)
        fs::write(unknown_logs.join("app.log"), &payload).unwrap();
        fs::write(unknown_cache.join("blob.bin"), &payload).unwrap();
        fs::write(recent_dumps.join("crash.dmp"), &payload).unwrap();
        fs::write(plugin_cache.join("bundle.bin"), &payload).unwrap();

        let cancel = AtomicBool::new(false);
        let graph = ReparseGraph::default();
        let is_prot = |_: &str| false;
        let ctx = WalkCtx::<_, fn(EvaluationProgress)> {
            vol_prefix: "C:".to_string(),
            base_checked: 0,
            total_rules: 1,
            base_matched: 0,
            base_bytes: 0,
            max_depth: 8,
            existing_norms: BTreeSet::new(),
            reparse_graph: &graph,
            is_protected: &is_prot,
            cancel: &cancel,
            on_progress: None,
            started: Instant::now(),
            last_emit_ms: AtomicU64::new(0),
            found_bytes: AtomicU64::new(0),
            found_hits: AtomicUsize::new(0),
            hits: Mutex::new(HashMap::new()),
            seen_norms: Mutex::new(BTreeSet::new()),
        };
        ctx.walk_dir(tmp.path(), 0);
        let grouped = ctx.hits.into_inner().unwrap();

        let log_hits = grouped
            .get(&GenericGroup::RecentAppLogs)
            .expect("fresh >=10 MiB logs & dumps should fall back to RecentAppLogs");
        assert!(
            log_hits
                .iter()
                .any(|h| h.norm.ends_with(r"\.unknown-tool\logs")),
            "expected unknown dot-dir logs hit, got {log_hits:?}"
        );
        assert!(
            log_hits
                .iter()
                .any(|h| h.norm.ends_with(r"\appdata\local\crashdumps")),
            "expected recent CrashDumps hit, got {log_hits:?}"
        );

        let cache_hits = grouped
            .get(&GenericGroup::RecentAppCaches)
            .expect("fresh >=10 MiB app cache should fall back to RecentAppCaches");
        assert!(
            cache_hits
                .iter()
                .any(|h| h.norm.ends_with(r"\.unknown-tool\cache")),
            "expected unknown dot-dir cache hit, got {cache_hits:?}"
        );
        assert!(
            !cache_hits
                .iter()
                .any(|h| h.norm.contains(r"\plugins\cache")),
            "plugins\\cache must never be captured by RecentAppCaches: {cache_hits:?}"
        );

        assert!(GenericGroup::RecentAppLogs.meta().opt_in_only);
        assert!(GenericGroup::RecentAppCaches.meta().opt_in_only);
        assert!(GenericGroup::PackageCaches.meta().opt_in_only);
        assert!(!GenericGroup::PackageCaches.meta().recommended);
        assert!(is_universal_recent_cache_scope(
            r"c:\users\alice\.unknown-tool\cache"
        ));
        assert!(!is_universal_recent_cache_scope(
            r"c:\users\alice\.unknown-tool\plugins\cache"
        ));
        assert!(!is_universal_recent_cache_scope(
            r"c:\users\alice\appdata\local\programs\demo\cache"
        ));
        assert!(!is_universal_recent_cache_scope(r"d:\projects\demo\cache"));
        assert!(is_local_ai_model_file(
            "qwen3-vl-4b.rkllm",
            r"d:\vibecoding\rknn-llm\qwen3-vl-4b.rkllm"
        ));
        assert!(is_local_ai_model_file(
            "model_int8.onnx",
            r"d:\models\qwen\model_int8.onnx"
        ));
        assert!(!is_local_ai_model_file(
            "model.onnx",
            r"c:\program files\app\model.onnx"
        ));
        assert_eq!(
            GenericGroup::LocalAiModelsAudit.meta().action,
            RuleAction::InAppGuideOnly
        );
    }
}
