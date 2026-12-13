use crate::evaluator::{
    measure_path_readonly_cancelable, normalize_vol_prefix, path_starts_with_volume,
    strip_verbatim_prefix, CandidateMatch, EvaluationProgress,
};
use crate::schema::{RebuildCost, RuleAction};
use chrono::{Duration, Utc};
use cleandisk_core::{ReparseGraph, RiskTier, RuleCategory};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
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
    TempAndUpdaters,
    CrashDumps,
    OldLogs,
    PackageCaches,
    PythonCaches,
    WebBuildCaches,
    BuildArtifacts,
    NodeModules,
}

impl GenericGroup {
    const ALL: &'static [GenericGroup] = &[
        GenericGroup::AppCaches,
        GenericGroup::AmbiguousCaches,
        GenericGroup::TempAndUpdaters,
        GenericGroup::CrashDumps,
        GenericGroup::OldLogs,
        GenericGroup::PackageCaches,
        GenericGroup::PythonCaches,
        GenericGroup::WebBuildCaches,
        GenericGroup::BuildArtifacts,
        GenericGroup::NodeModules,
    ];

    fn meta(self) -> GroupMeta {
        match self {
            Self::AppCaches => GroupMeta {
                rule_id: "generic-app-caches",
                name_zh: "应用与浏览器缓存",
                name_en: "App & browser caches",
                desc_zh: "按常见缓存目录名发现，需核实所属软件和用途。",
                desc_en: "Discovered by common cache folder names; verify the app and purpose.",
                tier: RiskTier::L3,
                category: RuleCategory::BrowserCache,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: true,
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
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                min_age_days: Some(7),
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::TempAndUpdaters => GroupMeta {
                rule_id: "generic-temp-updates",
                name_zh: "临时文件与更新残留",
                name_en: "Temp & updater leftovers",
                desc_zh: "3 天前临时文件及自动更新安装包。",
                desc_en: "Temp files and updater packages (>3d).",
                tier: RiskTier::L3,
                category: RuleCategory::SystemTemp,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: true,
                min_age_days: Some(3),
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::CrashDumps => GroupMeta {
                rule_id: "generic-crash-dumps",
                name_zh: "崩溃转储与错误报告",
                name_en: "Crash dumps & reports",
                desc_zh: "程序崩溃生成的转储与诊断报告。",
                desc_en: "Crash dumps and diagnostic reports.",
                tier: RiskTier::L3,
                category: RuleCategory::SystemTemp,
                rebuild_cost: RebuildCost::Lossy,
                opt_in_only: true,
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
                rebuild_cost: RebuildCost::Lossy,
                opt_in_only: true,
                min_age_days: Some(7),
                min_entry_bytes: 2 * MIB,
                min_group_bytes: 2 * MIB,
            },
            Self::PackageCaches => GroupMeta {
                rule_id: "generic-pkg-caches",
                name_zh: "包管理器与工具链缓存",
                name_en: "Package & toolchain caches",
                desc_zh: "通过环境变量与通用目录识别的依赖缓存，可重下。",
                desc_en: "Downloaded package caches discovered via env & conventions.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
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
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: true,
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
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: true,
                min_age_days: None,
                min_entry_bytes: 5 * MIB,
                min_group_bytes: 5 * MIB,
            },
            Self::BuildArtifacts => GroupMeta {
                rule_id: "generic-build-artifacts",
                name_zh: "项目编译产物 (target / build / obj)",
                name_en: "Project build outputs",
                desc_zh: "同级含项目配置标记的编译输出目录，可重编译。",
                desc_en: "Context-verified build outputs; rebuildable.",
                tier: RiskTier::L3,
                category: RuleCategory::DevToolchain,
                rebuild_cost: RebuildCost::Instant,
                opt_in_only: true,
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
                rebuild_cost: RebuildCost::Redownload,
                opt_in_only: true,
                min_age_days: None,
                min_entry_bytes: 20 * MIB,
                min_group_bytes: 20 * MIB,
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
    rebuild_cost: RebuildCost,
    opt_in_only: bool,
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
    "yarn-cache",
    "pip-cache",
    "uv-cache",
    "poetry-cache",
    "pnpm-cache",
    "bun-cache",
    "go-cache",
    "go-build",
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
    a == b || a.starts_with(&format!("{b}\\")) || b.starts_with(&format!("{a}\\"))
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

/// Shallowly probes (<= 64 direct children) whether a non-AppData / non-`.cache` directory
/// looks like a portable application or game installation root (contains `.exe` alongside
/// runtime markers such as `.dll`, `.pak`, `app.asar`, `UnityPlayer.dll`, `steam_appid.txt`,
/// `unins000.exe`, or `uninstall.exe`). Stops `walk_dir` from descending into portable apps.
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

    // 2. Python bytecode / test / lint caches
    if PYTHON_CACHE_NAMES.contains(&name_lower) {
        return Some(GenericGroup::PythonCaches);
    }

    // 3. Context-verified node_modules
    if name_lower == "node_modules" {
        if parent.join("package.json").is_file() {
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
    if name_lower == "build"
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
            ],
            &[],
        )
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
    if (name_lower == "temp" || name_lower == "tmp") && depth >= 2 {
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
        {
            return None;
        }
        let in_safe_context = path_lower.contains("\\appdata\\")
            || path_lower.contains("\\programdata\\")
            || parent_lower.starts_with('.')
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
    if parent_lower == ".cache" && KEEP_INSIDE_DOT_CACHE.contains(&name_lower) {
        return true;
    }
    if name_lower == "package cache" && parent_lower == "programdata" {
        return true;
    }
    if name_lower == "app.asar.unpacked" || path_lower.ends_with("\\resources\\app") {
        return true;
    }
    false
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
    existing_norms: Vec<String>,
    reparse_graph: &'a ReparseGraph,
    is_protected: &'a F,
    cancel: &'a AtomicBool,
    on_progress: Option<&'a P>,
    started: Instant,
    last_emit_ms: AtomicU64,
    found_bytes: AtomicU64,
    found_hits: AtomicUsize,
    hits: Mutex<HashMap<GenericGroup, Vec<DiscoveredHit>>>,
    seen_norms: Mutex<HashSet<String>>,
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
        self.existing_norms.iter().any(|ex| paths_overlap(ex, norm))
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
            if seen.iter().any(|s| paths_overlap(s, &norm)) {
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
            RuleAction::Quarantine,
            self.cancel,
            &|path| (self.is_protected)(path) || self.reparse_graph.is_live_referenced(path),
        );

        if self.is_cancelled() || bytes < meta.min_entry_bytes || files == 0 {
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

        let parent_lower = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();

        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };

        let mut next_dirs: Vec<PathBuf> = Vec::new();
        for entry in rd.flatten() {
            if self.is_cancelled() {
                return;
            }
            let p = entry.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if !md.is_dir() || is_reparse_or_symlink(&md) {
                continue;
            }
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let p_str = p.to_string_lossy().to_string();
            let p_lower = p_str.to_ascii_lowercase();

            if HARD_SKIP_DIRS.contains(&name_lower.as_str())
                || name_lower.starts_with("onedrive - ")
            {
                continue;
            }
            if (self.is_protected)(&p_str) {
                continue;
            }
            if looks_like_app_binary_root(&p, &p_lower) {
                continue;
            }

            if let Some(group) = classify_directory(
                &p,
                dir,
                &name_lower,
                &parent_lower,
                &p_lower,
                depth + 1,
                self.is_protected,
            ) {
                let _ = self.record_candidate(group, &p);
                continue;
            }

            if should_prune_descent(&name_lower, &parent_lower, &p_lower) {
                continue;
            }
            next_dirs.push(p);
        }

        if depth <= 1 && next_dirs.len() > 1 {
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
    let vol_prefix = normalize_vol_prefix(volume_root);
    let root_path = if vol_prefix.len() == 2 && vol_prefix.ends_with(':') {
        PathBuf::from(format!("{vol_prefix}\\"))
    } else {
        PathBuf::from(volume_root)
    };
    if !root_path.is_dir() || cancel.load(Ordering::Acquire) {
        return Vec::new();
    }

    let existing_norms: Vec<String> = existing_matched_paths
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
        seen_norms: Mutex::new(HashSet::new()),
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

    // Pass 3: Generic volume walk (pruning OS/VCS/app-bundle/runtime trees)
    ctx.walk_dir(&root_path, 0);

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
            action: RuleAction::Quarantine,
            rebuild_cost: meta.rebuild_cost,
            matched_paths: deduped.iter().map(|h| h.path.clone()).collect(),
            matched_path_sizes: deduped.iter().map(|h| h.bytes).collect(),
            eligible_bytes: total_bytes,
            eligible_files: total_files,
            min_age_minutes: None,
            min_age_days: meta.min_age_days,
            need_admin: false,
            guard_eligible: false,
            recommended: false,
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
                existing_norms: Vec::new(),
                reparse_graph: &graph,
                is_protected: &is_prot,
                cancel: &cancel,
                on_progress: None,
                started: Instant::now(),
                last_emit_ms: AtomicU64::new(0),
                found_bytes: AtomicU64::new(0),
                found_hits: AtomicUsize::new(0),
                hits: Mutex::new(HashMap::new()),
                seen_norms: Mutex::new(HashSet::new()),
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
                existing_norms: Vec::new(),
                reparse_graph: &graph,
                is_protected: &is_prot,
                cancel: &cancel,
                on_progress: None,
                started: Instant::now(),
                last_emit_ms: AtomicU64::new(0),
                found_bytes: AtomicU64::new(0),
                found_hits: AtomicUsize::new(0),
                hits: Mutex::new(HashMap::new()),
                seen_norms: Mutex::new(HashSet::new()),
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
}
