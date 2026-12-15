use cleandisk_core::reparse::has_plain_cleanup_ancestry;
use cleandisk_core::{is_network_path, is_system_protected_path};
use cleandisk_rules::measure_plain_subtree;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Serialize)]
pub struct CustomCache {
    pub app: &'static str,
    pub path: String,
    pub logical_bytes: Option<u64>,
    pub files: Option<u64>,
    /// True when the cache leaf can be safely quarantined directly (regenerable cache);
    /// false for content-addressable hard-link stores like pnpm store (`pnpm store prune` only).
    pub cleanable: bool,
}

pub const AUDIT_RULE_ID: &str = "custom-cache-locations-audit";
const MAX_ENTRIES_PER_SOURCE: usize = 128;

pub fn plain_local_path(path: &Path) -> bool {
    #[cfg(windows)]
    if cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy()).is_none()
        || path.components().any(|part| match part {
            std::path::Component::Normal(name) => name.to_string_lossy().contains(':'),
            _ => false,
        })
    {
        return false;
    }
    !is_network_path(&path.to_string_lossy())
        && path.parent().is_some()
        && has_plain_cleanup_ancestry(path)
        && !is_system_protected_path(&path.to_string_lossy())
}

fn read_config(path: &Path) -> Option<String> {
    if !plain_local_path(path) || !path.is_file() {
        return None;
    }
    const LIMIT: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= LIMIT as usize).then_some(())?;
    String::from_utf8(bytes).ok()
}

fn firefox_absolute_profiles(ini: &str) -> Vec<PathBuf> {
    let mut profiles = Vec::new();
    let mut in_profile = false;
    let mut absolute = false;
    let mut path = None;
    for line in ini
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .chain(["[]"])
    {
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            if in_profile && absolute {
                profiles.extend(path.take());
            }
            in_profile = section
                .strip_prefix("Profile")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            absolute = false;
            path = None;
        } else if let Some((key, value)) = line.split_once('=').filter(|_| in_profile) {
            match key.trim() {
                "IsRelative" => absolute = value.trim() == "0",
                "Path" => path = Some(PathBuf::from(value.trim())),
                _ => {}
            }
        }
    }
    profiles
}

fn marker_file(path: &Path) -> bool {
    plain_local_path(path) && path.is_file()
}

fn firefox_cache(profile: &Path) -> Option<PathBuf> {
    (marker_file(&profile.join("prefs.js")) || marker_file(&profile.join("compatibility.ini")))
        .then(|| profile.join("cache2").join("entries"))
}

fn chromium_caches(root: &Path) -> Vec<PathBuf> {
    let profiles = if marker_file(&root.join("Local State")) {
        fs::read_dir(root)
            .into_iter()
            .flatten()
            .take(MAX_ENTRIES_PER_SOURCE)
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect()
    } else if root
        .parent()
        .is_some_and(|parent| marker_file(&parent.join("Local State")))
    {
        vec![root.to_path_buf()]
    } else {
        Vec::new()
    };
    profiles
        .into_iter()
        .filter(|profile| marker_file(&profile.join("Preferences")))
        .flat_map(|profile| {
            [
                profile.join("Cache").join("Cache_Data"),
                profile.join("Code Cache"),
                profile.join("GPUCache"),
            ]
        })
        .collect()
}

fn browser_cache_dir(root: &Path) -> Vec<PathBuf> {
    if !plain_local_path(root) {
        return Vec::new();
    }
    let child = root.join("Cache_Data");
    [root, child.as_path()]
        .into_iter()
        .filter(|path| {
            marker_file(&path.join("index"))
                && (path.join("index-dir").is_dir() || marker_file(&path.join("data_0")))
        })
        .map(Path::to_path_buf)
        .collect()
}

#[cfg(windows)]
fn browser_policy(vendor: &str, setting: &str) -> Option<PathBuf> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };
    let key = format!(r"SOFTWARE\Policies\{vendor}");
    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let setting: Vec<u16> = setting.encode_utf16().chain([0]).collect();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let mut data = [0u16; 2048];
        let mut len = (data.len() * 2) as u32;
        if unsafe {
            RegGetValueW(
                hive,
                PCWSTR(key.as_ptr()),
                PCWSTR(setting.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut len),
            )
        }
        .is_ok()
        {
            let string = String::from_utf16(data.split(|unit| *unit == 0).next()?).ok()?;
            let mut expanded = string;
            for (token, env) in [
                ("${user_home}", "USERPROFILE"),
                ("${local_app_data}", "LOCALAPPDATA"),
                ("${roaming_app_data}", "APPDATA"),
            ] {
                if expanded.contains(token) {
                    expanded = expanded.replace(token, &std::env::var(env).ok()?);
                }
            }
            return Some(PathBuf::from(expanded));
        }
    }
    None
}

#[cfg(not(windows))]
fn browser_policy(_vendor: &str, _setting: &str) -> Option<PathBuf> {
    None
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn configured_path(raw: &str) -> Option<PathBuf> {
    let value = raw.trim();
    let value = if value.starts_with('"') {
        serde_json::from_str::<String>(value).ok()?
    } else {
        value
            .split_once(" #")
            .map_or(value, |(path, _)| path)
            .trim()
            .trim_matches('\'')
            .to_string()
    };
    if let Some(suffix) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return env_path("USERPROFILE").map(|home| home.join(suffix));
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

fn pnpm_config() -> Option<String> {
    let dir = env_path("PNPM_CONFIG_HOME")
        .or_else(|| env_path("XDG_CONFIG_HOME").map(|root| root.join("pnpm")))
        .or_else(|| env_path("LOCALAPPDATA").map(|root| root.join("pnpm/config")))?;
    read_config(&dir.join("config.yaml"))
}

fn yaml_path(config: &str, key: &str) -> Option<PathBuf> {
    config
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| line.split_once(':'))
        .rfind(|(name, _)| name.trim() == key)
        .and_then(|(_, value)| configured_path(value))
}

fn developer_caches() -> Vec<(&'static str, PathBuf, bool)> {
    let mut locations = Vec::new();
    for (env, app, subdir) in [
        ("PIP_CACHE_DIR", "pip", "http-v2"),
        ("PIP_CACHE_DIR", "pip", "wheels"),
        ("CARGO_HOME", "Cargo", "registry/cache"),
        ("GRADLE_USER_HOME", "Gradle", "caches"),
        ("GRADLE_USER_HOME", "Gradle", "wrapper/dists"),
        ("GOMODCACHE", "Go", "cache/download"),
    ] {
        if let Some(root) = env_path(env) {
            locations.push((app, root.join(subdir), true));
        }
    }
    if let Some(root) =
        env_path("UV_CACHE_DIR").filter(|root| plain_local_path(root) && root.is_dir())
    {
        // uv versions independently version each storage bucket.
        locations.extend(
            fs::read_dir(root)
                .into_iter()
                .flatten()
                .take(MAX_ENTRIES_PER_SOURCE)
                .filter_map(Result::ok)
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    let Some((bucket, version)) = name.rsplit_once("-v") else {
                        return false;
                    };
                    ["wheels", "sdists", "archive", "simple", "flat-index"].contains(&bucket)
                        && !version.is_empty()
                        && version.bytes().all(|b| b.is_ascii_digit())
                })
                .map(|entry| ("uv", entry.path(), true)),
        );
    }
    let user_config = env_path("NPM_CONFIG_USERCONFIG")
        .or_else(|| env_path("USERPROFILE").map(|home| home.join(".npmrc")));
    let config = user_config.as_deref().and_then(read_config);
    let setting = |key: &str| -> Option<PathBuf> {
        config
            .as_deref()?
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case(key))
            .filter_map(|(_, value)| configured_path(value.trim().trim_matches('"')))
            .next_back()
    };
    if let Some(root) = env_path("NPM_CONFIG_CACHE").or_else(|| setting("cache")) {
        locations.push(("npm", root.join("_cacache"), true));
    }
    let pnpm = pnpm_config();
    if let Some(root) = env_path("NPM_CONFIG_STORE_DIR")
        .or_else(|| pnpm.as_deref().and_then(|yaml| yaml_path(yaml, "storeDir")))
        .or_else(|| setting("store-dir"))
        .or_else(|| env_path("PNPM_HOME").map(|home| home.join("store")))
    {
        if plain_local_path(&root) && root.is_dir() {
            for version in fs::read_dir(&root)
                .into_iter()
                .flatten()
                .take(MAX_ENTRIES_PER_SOURCE)
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.file_name().to_str().is_some_and(|name| {
                        name.strip_prefix('v').is_some_and(|number| {
                            !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
                        })
                    })
                })
                .map(|entry| entry.path())
                .chain([root])
                .filter(|path| plain_local_path(path) && path.join("files").is_dir())
            {
                // Hard-linked content-addressable store: inspect only (use `pnpm store prune`).
                locations.push(("pnpm", version.join("files"), false));
                locations.push(("pnpm", version.join("index"), false));
                locations.push(("pnpm", version.join("index.db"), false));
            }
        }
    }
    if let Some(root) = pnpm.as_deref().and_then(|yaml| yaml_path(yaml, "cacheDir")) {
        locations.push(("pnpm", root.join("metadata"), true));
        locations.push(("pnpm", root.join("dlx"), true));
    }
    locations
}

pub fn inspect_custom_caches(
    portable_profile: Option<&Path>,
    drive: Option<&str>,
    skip_paths: &[String],
    cancel: &AtomicBool,
) -> Vec<CustomCache> {
    let mut locations: Vec<(&'static str, PathBuf, bool)> = Vec::new();
    if let Some(profile) = portable_profile {
        for profile in [
            profile.to_path_buf(),
            profile.join("Data/profile"),
            profile.join("User Data"),
        ] {
            locations.extend(firefox_cache(&profile).map(|path| ("Firefox", path, true)));
            locations.extend(
                chromium_caches(&profile)
                    .into_iter()
                    .map(|path| ("Chromium", path, true)),
            );
        }
    } else {
        if let Some(app_data) = env_path("APPDATA") {
            if let Some(config) = read_config(&app_data.join("Mozilla/Firefox/profiles.ini")) {
                locations.extend(
                    firefox_absolute_profiles(&config)
                        .iter()
                        .take(MAX_ENTRIES_PER_SOURCE)
                        .filter_map(|profile| firefox_cache(profile))
                        .map(|path| ("Firefox", path, true)),
                );
            }
        }
        for (app, vendor) in [("Chrome", r"Google\Chrome"), ("Edge", r"Microsoft\Edge")] {
            if let Some(root) = browser_policy(vendor, "UserDataDir") {
                locations.extend(
                    chromium_caches(&root)
                        .into_iter()
                        .map(|path| (app, path, true)),
                );
            }
            if let Some(root) = browser_policy(vendor, "DiskCacheDir") {
                locations.extend(
                    browser_cache_dir(&root)
                        .into_iter()
                        .map(|path| (app, path, true)),
                );
            }
        }
        locations.extend(developer_caches());
    }

    let drive = drive.and_then(cleandisk_core::volume::normalize_drive_root);
    let path_key = |path: &str| PathBuf::from(path.replace('/', "\\").to_lowercase());
    let existing: Vec<_> = skip_paths.iter().map(|path| path_key(path)).collect();
    let mut unique = BTreeMap::new();
    for (app, path, cleanable) in locations {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        if let Some(drive) = &drive {
            if cleandisk_core::volume::normalize_drive_root(&path.to_string_lossy()).as_ref()
                != Some(drive)
            {
                continue;
            }
        }
        if !plain_local_path(&path) || !(path.is_dir() || path.is_file()) {
            continue;
        }
        let display = path.to_string_lossy();
        let key = path_key(&display);
        if existing
            .iter()
            .any(|known| key.starts_with(known) || known.starts_with(&key))
        {
            continue;
        }
        unique.entry(key).or_insert((app, path, cleanable));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let mut last_root: Option<PathBuf> = None;
    let mut targets = Vec::new();
    for (key, (app, path, cleanable)) in unique.into_iter().take(256) {
        if last_root.as_ref().is_some_and(|root| key.starts_with(root)) {
            continue;
        }
        last_root = Some(key);
        targets.push((app, path, cleanable));
    }
    let mut rows: Vec<CustomCache> = targets
        .into_par_iter()
        .filter_map(|(app, path, cleanable)| {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let measured =
                measure_plain_subtree(&path, &|_| std::time::Instant::now() >= deadline, cancel);
            Some(CustomCache {
                app,
                path: path.to_string_lossy().into_owned(),
                logical_bytes: measured.map(|(size, _)| size),
                files: measured.map(|(_, files)| files),
                cleanable,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.logical_bytes
            .cmp(&a.logical_bytes)
            .then(a.path.cmp(&b.path))
    });
    rows
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn firefox_uses_only_named_absolute_profiles() {
        let paths = firefox_absolute_profiles(concat!(
            "[Install42]\nIsRelative=0\nPath=D:\\Wrong\n",
            "[Profile0]\nPath=Profiles/default\nIsRelative=1\n",
            "[Profile1]\nPath=D:\\Browser Data\\profile\nIsRelative=0\n",
            "[ProfileNames]\nIsRelative=0\nPath=D:\\NotAProfile"
        ));
        assert_eq!(paths, [PathBuf::from(r"D:\Browser Data\profile")]);
    }

    #[test]
    fn pnpm_prefers_the_top_level_absolute_path() {
        let config = "nested:\n  storeDir: C:/ignored\nstoreDir: D:/dev caches/pnpm # local\n";
        assert_eq!(
            yaml_path(config, "storeDir"),
            Some(PathBuf::from("D:/dev caches/pnpm"))
        );
        assert!(yaml_path("storeDir: ../../Documents", "storeDir").is_none());
    }

    #[test]
    fn portable_scan_counts_cache_leaves_without_reading_profile_data() {
        let root = std::env::temp_dir().join(format!("cleandisk-custom-{}", uuid::Uuid::new_v4()));
        let firefox = root.join("Data/profile");
        let entries = firefox.join("cache2/entries");
        let chromium = root.join("User Data");
        let chromium_cache = chromium.join("Profile 2/Cache/Cache_Data");
        fs::create_dir_all(&entries).unwrap();
        fs::create_dir_all(&chromium_cache).unwrap();
        fs::write(firefox.join("prefs.js"), b"profile").unwrap();
        fs::write(firefox.join("places.sqlite"), b"history that must remain").unwrap();
        fs::write(entries.join("cached"), b"Firefox").unwrap();
        fs::write(chromium.join("Local State"), b"{}").unwrap();
        fs::write(chromium.join("Profile 2/Preferences"), b"{}").unwrap();
        fs::write(
            chromium.join("Profile 2/History"),
            b"history that must remain",
        )
        .unwrap();
        fs::write(chromium_cache.join("cached"), b"Chromium").unwrap();
        let cancel = AtomicBool::new(false);
        let rows = inspect_custom_caches(Some(&root), None, &[], &cancel);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].logical_bytes, Some(8));
        assert_eq!(rows[1].logical_bytes, Some(7));
        assert!(rows
            .iter()
            .all(|row| Path::new(&row.path).starts_with(&root)));
        let previously_measured = [chromium.to_string_lossy().into_owned()];
        let rows = inspect_custom_caches(Some(&root), None, &previously_measured, &cancel);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].app, "Firefox");
        assert!(!plain_local_path(&root.join("Data/../User Data")));
        fs::remove_dir_all(root).unwrap();
    }
}
