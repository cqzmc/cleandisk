use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tauri::Emitter;
use url::Url;

const REPO_OWNER: &str = "cqzmc";
const REPO_NAME: &str = "cleandisk";
const REPO_URL: &str = "https://github.com/cqzmc/cleandisk";
const RELEASES_URL: &str = "https://github.com/cqzmc/cleandisk/releases";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/cqzmc/cleandisk/releases/latest";
const MAX_RELEASE_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_CHECKSUM_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_NOTES_CHARS: usize = 1200;

#[derive(Debug, Clone, Serialize)]
pub struct UpdateDownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadedUpdate {
    pub file_path: String,
    pub file_name: String,
    pub total_bytes: u64,
    pub sha256_verified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppMetadata {
    pub name: String,
    pub version: String,
    pub developer: String,
    pub contributors: String,
    pub license: String,
    pub repository_url: String,
    pub releases_url: String,
    pub issues_url: String,
    pub tech_stack: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckResult {
    /// "up_to_date" | "update_available" | "no_releases"
    pub status: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_name: Option<String>,
    pub release_notes: Option<String>,
    pub published_at: Option<String>,
    pub release_url: String,
    pub download_url: Option<String>,
    pub download_name: Option<String>,
    pub download_size: Option<u64>,
    pub checksum_url: Option<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.trim().is_empty() => (c, Some(p.trim().to_ascii_lowercase())),
        Some((c, _)) => (c, None),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != std::cmp::Ordering::Equal {
        return core_ord == std::cmp::Ordering::Greater;
    }
    match (&cur.pre, &cand.pre) {
        (None, None) => false,
        (None, Some(_)) => false, // prerelease is older than matching stable
        (Some(_), None) => true,  // stable is newer than matching prerelease
        (Some(a), Some(b)) => compare_prerelease(b, a) == std::cmp::Ordering::Greater,
    }
}

fn is_allowed_github_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || !trimmed.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err("无效的外部链接".into());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "无效的 URL 格式")?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("仅支持打开安全的 HTTPS 链接".into());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let expected_prefix = format!("/{REPO_OWNER}/{REPO_NAME}");
    let path_lower = parsed.path().to_ascii_lowercase();
    let allowed = host == "github.com"
        && (path_lower == expected_prefix
            || path_lower.starts_with(&format!("{expected_prefix}/")));
    if !allowed {
        return Err("仅允许打开 CleanDisk 官方 GitHub 仓库页面".into());
    }
    Ok(parsed)
}

fn is_allowed_release_download_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || !trimmed.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err("无效的下载链接".into());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "无效的下载 URL 格式")?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("仅支持安全的 HTTPS 下载链接".into());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path_lower = parsed.path().to_ascii_lowercase();

    // 1. Official GitHub Release Asset API (works via api.github.com with Accept: application/octet-stream)
    let api_prefix = format!("/repos/{REPO_OWNER}/{REPO_NAME}/releases/assets/");
    if host == "api.github.com" {
        if let Some(asset_id) = path_lower.strip_prefix(&api_prefix) {
            if !asset_id.is_empty() && asset_id.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(parsed);
            }
        }
    }

    // 2. Official GitHub Release direct download URL
    let web_prefix = format!("/{REPO_OWNER}/{REPO_NAME}/releases/download/");
    if host == "github.com" && path_lower.starts_with(&web_prefix) {
        return Ok(parsed);
    }

    Err("仅允许从 CleanDisk 官方 Release 下载安装包".into())
}

fn is_portable_install() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("portable.flag").exists()))
        .unwrap_or(false)
}

fn best_asset_download_url(asset: &serde_json::Value) -> Option<String> {
    // Prefer api.github.com asset endpoint (reliable even when github.com:443 is restricted),
    // falling back to browser_download_url if `url` is absent.
    for key in ["url", "browser_download_url"] {
        if let Some(candidate) = asset.get(key).and_then(|v| v.as_str()).map(str::trim) {
            if is_allowed_release_download_url(candidate).is_ok() {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

#[derive(Default)]
struct SelectedReleaseAssets {
    name: Option<String>,
    url: Option<String>,
    size: Option<u64>,
    checksum_url: Option<String>,
}

fn pick_preferred_asset(
    assets: &[serde_json::Value],
    prefer_portable: bool,
) -> SelectedReleaseAssets {
    let mut ranked: Vec<(u8, String, String, Option<u64>)> = Vec::new();
    let mut checksum_url: Option<String> = None;

    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let Some(url) = best_asset_download_url(asset) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if low == "sha256sums.txt" {
            checksum_url = Some(url);
            continue;
        }
        let priority = if prefer_portable {
            if low.ends_with(".zip") && low.contains("portable") {
                0
            } else if low.ends_with(".zip") {
                1
            } else if low.ends_with(".exe") && (low.contains("setup") || low.contains("x64")) {
                2
            } else if low.ends_with(".exe") {
                3
            } else if low.ends_with(".msi") {
                4
            } else {
                continue;
            }
        } else if low.ends_with(".exe") && (low.contains("setup") || low.contains("x64")) {
            0
        } else if low.ends_with(".exe") {
            1
        } else if low.ends_with(".msi") {
            2
        } else if low.ends_with(".zip") && low.contains("portable") {
            3
        } else if low.ends_with(".zip") {
            4
        } else {
            continue;
        };
        let size = asset.get("size").and_then(|v| v.as_u64());
        ranked.push((priority, name.to_string(), url, size));
    }
    ranked.sort_by_key(|(prio, _, _, _)| *prio);
    if let Some((_, name, url, size)) = ranked.into_iter().next() {
        SelectedReleaseAssets {
            name: Some(name),
            url: Some(url),
            size,
            checksum_url,
        }
    } else {
        SelectedReleaseAssets {
            checksum_url,
            ..Default::default()
        }
    }
}

fn parse_sha256sums_for_file(text: &str, file_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let clean_name = name.trim_start_matches('*');
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && clean_name.eq_ignore_ascii_case(file_name)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn parse_github_release(
    json: &serde_json::Value,
    current_version: &str,
    checked_at: String,
) -> Result<UpdateCheckResult, String> {
    parse_github_release_with_mode(json, current_version, checked_at, is_portable_install())
}

fn parse_github_release_with_mode(
    json: &serde_json::Value,
    current_version: &str,
    checked_at: String,
    prefer_portable: bool,
) -> Result<UpdateCheckResult, String> {
    let tag = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("GitHub Release 响应缺少版本号")?;

    let latest_version = tag.trim_start_matches(['v', 'V']).to_string();
    let release_name = json
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let release_notes = json
        .get("body")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let truncated: String = s.chars().take(MAX_NOTES_CHARS).collect();
            if s.chars().count() > MAX_NOTES_CHARS {
                format!("{truncated}…")
            } else {
                truncated
            }
        });
    let published_at = json
        .get("published_at")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let release_url = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .filter(|u| is_allowed_github_url(u).is_ok())
        .unwrap_or(RELEASES_URL)
        .to_string();

    let selected = json
        .get("assets")
        .and_then(|v| v.as_array())
        .map(|arr| pick_preferred_asset(arr, prefer_portable))
        .unwrap_or_default();

    let has_update = is_newer_version(current_version, &latest_version);

    Ok(UpdateCheckResult {
        status: if has_update {
            "update_available".to_string()
        } else {
            "up_to_date".to_string()
        },
        current_version: current_version.to_string(),
        latest_version: Some(latest_version),
        release_name,
        release_notes,
        published_at,
        release_url,
        download_url: selected.url,
        download_name: selected.name,
        download_size: selected.size,
        checksum_url: selected.checksum_url,
        checked_at,
    })
}

#[tauri::command]
pub fn get_app_metadata() -> AppMetadata {
    let repo = env!("CARGO_PKG_REPOSITORY");
    let repository_url = if repo.trim().is_empty() {
        REPO_URL.to_string()
    } else {
        repo.trim_end_matches('/').to_string()
    };
    AppMetadata {
        name: "CleanDisk".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        developer: REPO_OWNER.to_string(),
        contributors: "CleanDisk Contributors".to_string(),
        license: env!("CARGO_PKG_LICENSE").to_string(),
        releases_url: format!("{repository_url}/releases"),
        issues_url: format!("{repository_url}/issues"),
        repository_url,
        tech_stack: "Rust · Tauri 2 · Vue 3".to_string(),
    }
}

#[tauri::command]
pub async fn check_for_updates() -> Result<UpdateCheckResult, String> {
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let api_url = Url::parse(LATEST_RELEASE_API).map_err(|e| e.to_string())?;
    let user_agent = format!("CleanDisk/{current_version}");

    tauri::async_runtime::spawn_blocking(move || {
        let checked_at = Utc::now().to_rfc3339();
        let (status, body) = fetch_github_json(&api_url, &user_agent, MAX_RELEASE_RESPONSE_BYTES)?;
        if status == 404 {
            return Ok(UpdateCheckResult {
                status: "no_releases".to_string(),
                current_version,
                latest_version: None,
                release_name: None,
                release_notes: None,
                published_at: None,
                release_url: RELEASES_URL.to_string(),
                download_url: None,
                download_name: None,
                download_size: None,
                checksum_url: None,
                checked_at,
            });
        }
        if status == 403 || status == 429 {
            return Err("GitHub API 请求频率受限，请稍后再试".into());
        }
        if !(200..300).contains(&status) {
            return Err(format!("检查更新失败 (HTTP {status})"));
        }
        let json: serde_json::Value =
            serde_json::from_slice(&body).map_err(|_| "更新服务返回了无效数据")?;
        parse_github_release(&json, &current_version, checked_at)
    })
    .await
    .map_err(|e| format!("检查更新任务异常: {e}"))?
}

fn sanitize_download_filename(raw: Option<&str>, url: &Url) -> Result<String, String> {
    let candidate = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| url.path_segments().and_then(|mut s| s.next_back()))
        .ok_or("无法解析安装包文件名")?;
    if candidate.len() > 160
        || candidate.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || candidate.contains("..")
        || candidate.chars().any(|c| c.is_control())
    {
        return Err("安装包文件名包含非法字符".into());
    }
    let low = candidate.to_ascii_lowercase();
    if !(low.ends_with(".exe") || low.ends_with(".msi") || low.ends_with(".zip")) {
        return Err("仅支持下载 .exe、.msi 或 .zip 更新包".into());
    }
    Ok(candidate.to_string())
}

fn resolve_download_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let dl = PathBuf::from(profile).join("Downloads");
        if dl.is_dir() || std::fs::create_dir_all(&dl).is_ok() {
            return dl;
        }
    }
    std::env::temp_dir()
}

#[tauri::command]
pub async fn download_update_installer(
    app: tauri::AppHandle,
    url: String,
    file_name: Option<String>,
    expected_size: Option<u64>,
    checksum_url: Option<String>,
) -> Result<DownloadedUpdate, String> {
    let parsed = is_allowed_release_download_url(&url)?;
    let parsed_checksum = match checksum_url.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(is_allowed_release_download_url(raw)?),
        _ => None,
    };
    let safe_name = sanitize_download_filename(file_name.as_deref(), &parsed)?;
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let user_agent = format!("CleanDisk/{current_version}");

    tauri::async_runtime::spawn_blocking(move || {
        let dir = resolve_download_dir();
        let target_path = dir.join(&safe_name);
        let part_path = dir.join(format!("{safe_name}.part"));
        let _ = std::fs::remove_file(&part_path);

        let dl_result = download_file_winhttp(
            &parsed,
            &user_agent,
            &part_path,
            expected_size,
            |done, tot| {
                let percent = done
                    .saturating_mul(100)
                    .checked_div(tot)
                    .map(|p| p.min(100) as u8);
                let _ = app.emit(
                    "update-download-progress",
                    UpdateDownloadProgress {
                        downloaded_bytes: done,
                        total_bytes: tot,
                        percent,
                    },
                );
            },
        );

        let (written, actual_sha256) = match dl_result {
            Ok(v) => v,
            Err(err) => {
                let _ = std::fs::remove_file(&part_path);
                return Err(err);
            }
        };

        let mut sha256_verified = false;
        if let Some(ref sum_url) = parsed_checksum {
            match fetch_github_bytes(
                sum_url,
                &user_agent,
                "application/octet-stream",
                MAX_CHECKSUM_RESPONSE_BYTES,
            ) {
                Ok((status, bytes)) if (200..300).contains(&status) => {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Some(expected_hash) = parse_sha256sums_for_file(&text, &safe_name) {
                        if !actual_sha256.eq_ignore_ascii_case(&expected_hash) {
                            let _ = std::fs::remove_file(&part_path);
                            return Err("安装包 SHA-256 完整性校验失败，已中止安装".into());
                        }
                        sha256_verified = true;
                    }
                }
                _ => {}
            }
        }

        if target_path.exists() {
            let _ = std::fs::remove_file(&target_path);
        }
        if let Err(e) = std::fs::rename(&part_path, &target_path) {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("保存安装包失败: {e}"));
        }
        let _ = app.emit(
            "update-download-progress",
            UpdateDownloadProgress {
                downloaded_bytes: written,
                total_bytes: written,
                percent: Some(100),
            },
        );
        Ok(DownloadedUpdate {
            file_path: target_path.to_string_lossy().into_owned(),
            file_name: safe_name,
            total_bytes: written,
            sha256_verified,
        })
    })
    .await
    .map_err(|e| format!("更新下载任务异常: {e}"))?
}

#[tauri::command]
pub async fn launch_downloaded_update(file_path: String) -> Result<(), String> {
    let trimmed = file_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("无效的安装包路径".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let p = Path::new(&trimmed);
        let md = std::fs::symlink_metadata(p).map_err(|e| format!("安装包不存在: {e}"))?;
        if !md.is_file() || md.file_type().is_symlink() {
            return Err("目标路径不是有效的本地安装包".into());
        }
        let canon = std::fs::canonicalize(p).map_err(|e| format!("无法校验安装包路径: {e}"))?;
        let dl_canon = std::fs::canonicalize(resolve_download_dir()).ok();
        let tmp_canon = std::fs::canonicalize(std::env::temp_dir()).ok();
        let allowed_parent = dl_canon.as_ref().is_some_and(|d| canon.starts_with(d))
            || tmp_canon.as_ref().is_some_and(|t| canon.starts_with(t));
        if !allowed_parent {
            return Err("仅允许启动下载目录中的官方更新包".into());
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "exe" | "msi" | "zip") {
            return Err("不支持的更新包类型".into());
        }
        #[cfg(windows)]
        {
            if ext == "zip" {
                use std::os::windows::process::CommandExt;
                let windir = std::env::var_os("WINDIR").ok_or("无法定位 Windows 系统目录")?;
                let explorer = PathBuf::from(windir).join("explorer.exe");
                std::process::Command::new(explorer)
                    .raw_arg(format!("/select,\"{trimmed}\""))
                    .spawn()
                    .map_err(|e| format!("无法打开更新包位置: {e}"))?;
                return Ok(());
            }
            use windows::core::{w, PCWSTR};
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            let wide: Vec<u16> = trimmed.encode_utf16().chain([0]).collect();
            let res = unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(wide.as_ptr()),
                    None,
                    None,
                    SW_SHOWNORMAL,
                )
            };
            if res.0 as isize <= 32 {
                return Err(format!("无法启动安装程序（错误码 {}）", res.0 as isize));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err("仅支持 Windows 平台".into())
        }
    })
    .await
    .map_err(|e| format!("启动更新包失败: {e}"))?
}

#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), String> {
    let parsed = is_allowed_github_url(&url)?;
    let target = parsed.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        {
            let windir = std::env::var_os("WINDIR").ok_or("无法定位 Windows 系统目录")?;
            let explorer = std::path::PathBuf::from(windir).join("explorer.exe");
            std::process::Command::new(explorer)
                .arg(&target)
                .spawn()
                .map_err(|e| format!("无法打开浏览器: {e}"))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            Err("仅支持 Windows 平台".into())
        }
    })
    .await
    .map_err(|e| format!("打开链接失败: {e}"))?
}

#[cfg(windows)]
fn fetch_github_json(
    endpoint: &Url,
    user_agent: &str,
    max_response_bytes: usize,
) -> Result<(u32, Vec<u8>), String> {
    fetch_github_bytes(
        endpoint,
        user_agent,
        "application/vnd.github+json",
        max_response_bytes,
    )
}

#[cfg(windows)]
fn fetch_github_bytes(
    endpoint: &Url,
    user_agent: &str,
    accept_header: &str,
    max_response_bytes: usize,
) -> Result<(u32, Vec<u8>), String> {
    use std::ffi::c_void;
    use std::ptr::null;
    use windows::core::{Error, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
    fn opened(handle: *mut c_void) -> Result<Handle, String> {
        if handle.is_null() {
            Err(format!("无法连接 GitHub: {}", Error::from_win32()))
        } else {
            Ok(Handle(handle))
        }
    }
    fn request_error(e: Error) -> String {
        format!("连接 GitHub 失败: {e}")
    }

    let ua_w: Vec<u16> = user_agent.encode_utf16().chain([0]).collect();
    let method_w: Vec<u16> = "GET".encode_utf16().chain([0]).collect();
    let host_w: Vec<u16> = endpoint
        .host_str()
        .unwrap_or_default()
        .encode_utf16()
        .chain([0])
        .collect();
    let full_path = match endpoint.query() {
        Some(q) => format!("{}?{q}", endpoint.path()),
        None => endpoint.path().to_string(),
    };
    let path_w: Vec<u16> = full_path.encode_utf16().chain([0]).collect();
    let headers_w: Vec<u16> =
        format!("Accept: {accept_header}\r\nX-GitHub-Api-Version: 2022-11-28\r\n")
            .encode_utf16()
            .collect();

    unsafe {
        let session = opened(WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 6000, 10000, 15000, 20000).map_err(request_error)?;
        let connection = opened(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            endpoint.port().unwrap_or(443),
            0,
        ))?;
        let request = opened(WinHttpOpenRequest(
            connection.0,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(request.0, Some(&headers_w), None, 0, 0, 0).map_err(request_error)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(request_error)?;

        let mut status = 0u32;
        let mut size = 4u32;
        let mut index = 0u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut size,
            &mut index,
        )
        .map_err(request_error)?;

        let mut output = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
            .map_err(request_error)?;
            if read == 0 {
                return Ok((status, output));
            }
            let take = (read as usize).min(max_response_bytes.saturating_sub(output.len()));
            output.extend_from_slice(&buffer[..take]);
            if output.len() >= max_response_bytes {
                return Ok((status, output));
            }
        }
    }
}

#[cfg(windows)]
fn download_file_winhttp<F>(
    endpoint: &Url,
    user_agent: &str,
    dest_path: &Path,
    expected_size: Option<u64>,
    mut on_progress: F,
) -> Result<(u64, String), String>
where
    F: FnMut(u64, u64),
{
    use std::ffi::c_void;
    use std::io::{BufWriter, Write};
    use std::ptr::null;
    use std::time::Instant;
    use windows::core::{Error, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
    fn opened(handle: *mut c_void) -> Result<Handle, String> {
        if handle.is_null() {
            Err(format!("无法连接下载服务器: {}", Error::from_win32()))
        } else {
            Ok(Handle(handle))
        }
    }
    fn req_err(e: Error) -> String {
        format!("下载更新失败: {e}")
    }

    let ua_w: Vec<u16> = user_agent.encode_utf16().chain([0]).collect();
    let method_w: Vec<u16> = "GET".encode_utf16().chain([0]).collect();
    let host_lower = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
    let host_w: Vec<u16> = host_lower.encode_utf16().chain([0]).collect();
    let full_path = match endpoint.query() {
        Some(q) => format!("{}?{q}", endpoint.path()),
        None => endpoint.path().to_string(),
    };
    let path_w: Vec<u16> = full_path.encode_utf16().chain([0]).collect();
    let api_headers_w: Option<Vec<u16>> = if host_lower == "api.github.com" {
        Some(
            "Accept: application/octet-stream\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
                .encode_utf16()
                .collect(),
        )
    } else {
        None
    };

    unsafe {
        let session = opened(WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 8000, 15000, 30000, 60000).map_err(req_err)?;
        let connection = opened(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            endpoint.port().unwrap_or(443),
            0,
        ))?;
        let request = opened(WinHttpOpenRequest(
            connection.0,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(request.0, api_headers_w.as_deref(), None, 0, 0, 0).map_err(req_err)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(req_err)?;

        let mut status = 0u32;
        let mut size = 4u32;
        let mut index = 0u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut size,
            &mut index,
        )
        .map_err(req_err)?;
        if !(200..300).contains(&status) {
            return Err(format!("下载失败 (HTTP {status})"));
        }

        let mut cl_buf = [0u16; 32];
        let mut cl_bytes = (cl_buf.len() * 2) as u32;
        let mut cl_idx = 0u32;
        let content_length = if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(cl_buf.as_mut_ptr().cast()),
            &mut cl_bytes,
            &mut cl_idx,
        )
        .is_ok()
        {
            let chars = (cl_bytes as usize) / 2;
            let s = String::from_utf16_lossy(&cl_buf[..chars.min(cl_buf.len())]);
            s.trim_matches('\0').trim().parse::<u64>().ok()
        } else {
            None
        };

        let total_expected = content_length.or(expected_size).unwrap_or(0);
        if total_expected > MAX_DOWNLOAD_BYTES {
            return Err("更新包体积超出安全上限".into());
        }

        let file =
            std::fs::File::create(dest_path).map_err(|e| format!("无法创建下载文件: {e}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut downloaded = 0u64;
        let mut last_emit = Instant::now();
        on_progress(0, total_expected);

        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut read,
            )
            .map_err(req_err)?;
            if read == 0 {
                break;
            }
            let chunk = &buf[..read as usize];
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_DOWNLOAD_BYTES {
                return Err("下载文件超出安全大小限制".into());
            }
            writer
                .write_all(chunk)
                .map_err(|e| format!("写入安装包失败: {e}"))?;
            hasher.update(chunk);
            if last_emit.elapsed().as_millis() >= 120 {
                on_progress(downloaded, total_expected);
                last_emit = Instant::now();
            }
        }
        writer.flush().map_err(|e| format!("刷新安装包失败: {e}"))?;
        if downloaded == 0 {
            return Err("下载的更新包为空".into());
        }
        let digest = hasher.finalize();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok((downloaded, hex))
    }
}

#[cfg(not(windows))]
fn fetch_github_json(_: &Url, _: &str, _: usize) -> Result<(u32, Vec<u8>), String> {
    Err("Update check is available on Windows.".into())
}

#[cfg(not(windows))]
fn fetch_github_bytes(_: &Url, _: &str, _: &str, _: usize) -> Result<(u32, Vec<u8>), String> {
    Err("Update check is available on Windows.".into())
}

#[cfg(not(windows))]
fn download_file_winhttp<F>(
    _: &Url,
    _: &str,
    _: &Path,
    _: Option<u64>,
    _: F,
) -> Result<(u64, String), String>
where
    F: FnMut(u64, u64),
{
    Err("In-app update download is available on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_and_prereleases() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0-beta.1"));
        assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
        assert!(is_newer_version("0.2.0-beta.2", "0.2.0-beta.10"));
    }

    #[test]
    fn allows_only_official_github_repo_urls() {
        assert!(is_allowed_github_url(REPO_URL).is_ok());
        assert!(is_allowed_github_url(RELEASES_URL).is_ok());
        assert!(is_allowed_github_url("https://github.com/cqzmc/cleandisk/issues").is_ok());
        assert!(
            is_allowed_github_url("https://github.com/cqzmc/cleandisk/releases/tag/v0.2.0").is_ok()
        );
        assert!(is_allowed_github_url("http://github.com/cqzmc/cleandisk").is_err());
        assert!(is_allowed_github_url("https://github.com/other/repo").is_err());
        assert!(is_allowed_github_url("https://github.com/cqzmc/cleandisk-evil").is_err());
        assert!(is_allowed_github_url("file:///C:/Windows/calc.exe").is_err());
    }

    #[test]
    fn parses_release_and_picks_installer_over_portable_zip() {
        let payload = serde_json::json!({
            "tag_name": "v0.2.0",
            "name": "CleanDisk v0.2.0",
            "body": "Bug fixes and improvements.",
            "published_at": "2026-12-08T10:00:00Z",
            "html_url": "https://github.com/cqzmc/cleandisk/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "size": 256,
                    "browser_download_url": "https://github.com/cqzmc/cleandisk/releases/download/v0.2.0/SHA256SUMS.txt"
                },
                {
                    "name": "CleanDisk-windows-x64-portable.zip",
                    "size": 8_000_000,
                    "browser_download_url": "https://github.com/cqzmc/cleandisk/releases/download/v0.2.0/CleanDisk-windows-x64-portable.zip"
                },
                {
                    "name": "CleanDisk_0.2.0_x64-setup.exe",
                    "size": 6_500_000,
                    "browser_download_url": "https://github.com/cqzmc/cleandisk/releases/download/v0.2.0/CleanDisk_0.2.0_x64-setup.exe"
                }
            ]
        });
        let res = parse_github_release(&payload, "0.1.0", "2026-12-08T12:00:00Z".into()).unwrap();
        assert_eq!(res.status, "update_available");
        assert_eq!(res.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(
            res.download_name.as_deref(),
            Some("CleanDisk_0.2.0_x64-setup.exe")
        );
        assert_eq!(res.download_size, Some(6_500_000));
    }

    #[test]
    fn prefers_api_github_asset_url_and_verifies_sha256sums_parser() {
        assert!(is_allowed_release_download_url(
            "https://api.github.com/repos/cqzmc/cleandisk/releases/assets/877626771"
        )
        .is_ok());
        assert!(is_allowed_release_download_url(
            "https://github.com/cqzmc/cleandisk/releases/download/v0.1.5/CleanDisk_0.1.5_x64-setup.exe"
        )
        .is_ok());
        assert!(is_allowed_release_download_url(
            "https://api.github.com/repos/other/repo/releases/assets/123"
        )
        .is_err());
        assert!(is_allowed_release_download_url(
            "https://api.github.com/repos/cqzmc/cleandisk/releases/assets/not-a-number"
        )
        .is_err());

        let payload = serde_json::json!({
            "tag_name": "v0.1.5",
            "html_url": "https://github.com/cqzmc/cleandisk/releases/tag/v0.1.5",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "size": 206,
                    "url": "https://api.github.com/repos/cqzmc/cleandisk/releases/assets/100",
                    "browser_download_url": "https://github.com/cqzmc/cleandisk/releases/download/v0.1.5/SHA256SUMS.txt"
                },
                {
                    "name": "CleanDisk-v0.1.5-windows-x64-portable.zip",
                    "size": 6_200_000,
                    "url": "https://api.github.com/repos/cqzmc/cleandisk/releases/assets/101",
                    "browser_download_url": "https://github.com/cqzmc/cleandisk/releases/download/v0.1.5/CleanDisk-v0.1.5-windows-x64-portable.zip"
                },
                {
                    "name": "CleanDisk_0.1.5_x64-setup.exe",
                    "size": 5_600_000,
                    "url": "https://api.github.com/repos/cqzmc/cleandisk/releases/assets/102",
                    "browser_download_url": "https://github.com/cqzmc/cleandisk/releases/download/v0.1.5/CleanDisk_0.1.5_x64-setup.exe"
                }
            ]
        });
        let inst =
            parse_github_release_with_mode(&payload, "0.1.4", "2026-12-14T00:00:00Z".into(), false)
                .unwrap();
        assert_eq!(
            inst.download_url.as_deref(),
            Some("https://api.github.com/repos/cqzmc/cleandisk/releases/assets/102")
        );
        assert_eq!(
            inst.checksum_url.as_deref(),
            Some("https://api.github.com/repos/cqzmc/cleandisk/releases/assets/100")
        );

        let port =
            parse_github_release_with_mode(&payload, "0.1.4", "2026-12-14T00:00:00Z".into(), true)
                .unwrap();
        assert_eq!(
            port.download_name.as_deref(),
            Some("CleanDisk-v0.1.5-windows-x64-portable.zip")
        );

        let sums = "cb11a809fa003941d4647509a77e50b4af8a9cfc8e9f537b2b0fa17d27ee093a  CleanDisk_0.1.5_x64-setup.exe\n";
        assert_eq!(
            parse_sha256sums_for_file(sums, "CleanDisk_0.1.5_x64-setup.exe").as_deref(),
            Some("cb11a809fa003941d4647509a77e50b4af8a9cfc8e9f537b2b0fa17d27ee093a")
        );
        assert_eq!(parse_sha256sums_for_file(sums, "missing.exe"), None);
    }
}
