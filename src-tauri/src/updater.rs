use chrono::Utc;
use serde::Serialize;
use url::Url;

const REPO_OWNER: &str = "cqzmc";
const REPO_NAME: &str = "cleandisk";
const REPO_URL: &str = "https://github.com/cqzmc/cleandisk";
const RELEASES_URL: &str = "https://github.com/cqzmc/cleandisk/releases";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/cqzmc/cleandisk/releases/latest";
const MAX_RELEASE_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_NOTES_CHARS: usize = 1200;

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

fn pick_preferred_asset(assets: &[serde_json::Value]) -> Option<(String, String, Option<u64>)> {
    let mut ranked: Vec<(u8, String, String, Option<u64>)> = Vec::new();
    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let Some(url) = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
        else {
            continue;
        };
        if is_allowed_github_url(url).is_err() {
            continue;
        }
        let low = name.to_ascii_lowercase();
        let priority = if low.ends_with(".exe") && (low.contains("setup") || low.contains("x64")) {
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
        ranked.push((priority, name.to_string(), url.to_string(), size));
    }
    ranked.sort_by_key(|(prio, _, _, _)| *prio);
    ranked
        .into_iter()
        .next()
        .map(|(_, name, url, size)| (name, url, size))
}

fn parse_github_release(
    json: &serde_json::Value,
    current_version: &str,
    checked_at: String,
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

    let (download_name, download_url, download_size) = json
        .get("assets")
        .and_then(|v| v.as_array())
        .and_then(|arr| pick_preferred_asset(arr))
        .map(|(n, u, s)| (Some(n), Some(u), s))
        .unwrap_or((None, None, None));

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
        download_url,
        download_name,
        download_size,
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
    let path_w: Vec<u16> = endpoint.path().encode_utf16().chain([0]).collect();
    let headers_w: Vec<u16> =
        "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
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
        WinHttpSetTimeouts(session.0, 5000, 8000, 10000, 12000).map_err(request_error)?;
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

#[cfg(not(windows))]
fn fetch_github_json(_: &Url, _: &str, _: usize) -> Result<(u32, Vec<u8>), String> {
    Err("Update check is available on Windows.".into())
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
}
