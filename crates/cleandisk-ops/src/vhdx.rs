//! Safe official WSL2 / Docker Desktop virtual disk (`ext4.vhdx` / `docker_data.vhdx`)
//! inspector and read-only zero-block compaction executor.
//!
//! Safety invariants:
//! - NEVER modifies `ext4` contents or superblocks; `diskpart` always attaches `readonly`.
//! - NEVER force-kills `vmwp.exe` / `wslservice.exe` / `com.docker.backend.exe`.
//! - When elevated permissions are required from a non-elevated UI/CLI process, delegates
//!   over a restricted SDDL + PID-verified named pipe (`--elevated-compact-vhdx`).

use cleandisk_core::is_elevated;
use cleandisk_safety::{detect_file_locks, MutationLockGuard};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const PIPE_PREFIX: &str = r"\\.\pipe\CleanDisk.Vhdx.";
#[cfg(windows)]
const READY: u8 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VhdxDiskInfo {
    pub id: String,
    pub label: String,
    /// `"wsl2" | "docker"`
    pub kind: String,
    pub vhdx_path: String,
    pub apparent_bytes: u64,
    pub ondisk_bytes: u64,
    pub is_sparse: bool,
    pub is_running: bool,
    pub state_code: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VhdxInternalDir {
    pub path: String,
    pub bytes: u64,
    /// `"cache" | "container" | "user_dir" | "readonly"`
    #[serde(default)]
    pub clean_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslCleanupReport {
    pub distro: String,
    /// `"system_caches" | "cache" | "container_prune" | "delete_dir"`
    pub action_kind: String,
    pub target_path: String,
    pub before_used_bytes: Option<u64>,
    pub after_used_bytes: Option<u64>,
    pub freed_internal_bytes: u64,
    pub fstrim_ran: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VhdxCompactReport {
    pub vhdx_path: String,
    pub dry_run: bool,
    /// `"optimize_vhd" | "diskpart_readonly" | "dry_run"`
    pub method: String,
    pub wsl_was_shutdown: bool,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub before_ondisk_bytes: u64,
    pub after_ondisk_bytes: u64,
    pub freed_bytes: u64,
    #[serde(default)]
    pub host_free_before: Option<u64>,
    #[serde(default)]
    pub host_free_after: Option<u64>,
    #[serde(default)]
    pub internal_used_bytes: Option<u64>,
    #[serde(default)]
    pub estimated_reclaimable_bytes: Option<u64>,
    #[serde(default)]
    pub fstrim_ran: bool,
    #[serde(default)]
    pub top_internal_dirs: Vec<VhdxInternalDir>,
    pub elapsed_ms: u64,
    pub detail: String,
}

fn norm_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim()
        .strip_prefix(r"\\?\")
        .unwrap_or(path.to_string_lossy().trim())
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn strip_verbatim(s: &str) -> String {
    let trimmed = s.trim().trim_matches('"');
    trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\??\"))
        .unwrap_or(trimmed)
        .to_string()
}

/// Decodes raw bytes emitted by `wsl.exe` (handles UTF-16LE, UTF-16LE BOM, and UTF-8).
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let slice = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
    let looks_utf16le = bytes.starts_with(&[0xFF, 0xFE])
        || (slice.len() >= 4
            && slice.len().is_multiple_of(2)
            && slice.iter().skip(1).step_by(2).filter(|&&b| b == 0).count() > slice.len() / 4);
    if looks_utf16le {
        let u16s: Vec<u16> = slice
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16_lossy(&u16s).replace('\0', "")
    } else {
        let utf8_slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        String::from_utf8_lossy(utf8_slice).replace('\0', "")
    }
}

/// Parses `wsl.exe --list --running --quiet` stdout into a lowercased set of running distro names.
pub fn parse_running_wsl_distros(bytes: &[u8]) -> HashSet<String> {
    decode_wsl_output(bytes)
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches('*')
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn query_running_wsl_distros() -> HashSet<String> {
    let mut cmd = Command::new("wsl.exe");
    cmd.args(["--list", "--running", "--quiet"])
        .env("WSL_UTF8", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => parse_running_wsl_distros(&out.stdout),
        _ => HashSet::new(),
    }
}

fn file_sizes_and_sparse(path: &Path) -> Option<(u64, u64, bool)> {
    let md = std::fs::symlink_metadata(path).ok()?;
    if !md.is_file() {
        return None;
    }
    let apparent = md.len();
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{GetLastError, NO_ERROR};
        use windows::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};

        let is_sparse = (md.file_attributes() & 0x0200) != 0;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut high = 0u32;
        let low = unsafe { GetCompressedFileSizeW(PCWSTR(wide.as_ptr()), Some(&mut high)) };
        let ondisk = if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != NO_ERROR {
            return None;
        } else {
            ((high as u64) << 32) | (low as u64)
        };
        Some((apparent, ondisk, is_sparse))
    }
    #[cfg(not(windows))]
    {
        Some((apparent, apparent, false))
    }
}

/// Discovers all WSL2 (`HKCU\...\Lxss\*`) and Docker Desktop `.vhdx` virtual disks,
/// reporting physical size (`GetCompressedFileSizeW`), sparse flag, and running status.
pub fn inspect_wsl_vhdx_disks() -> Vec<VhdxDiskInfo> {
    inspect_wsl_vhdx_inner(None, true)
}

/// Lightweight `.vhdx` size-only discovery for Quick/Full cleanup evaluation.
/// Filters by `volume_filter` before `stat` and skips spawning `wsl.exe` or Restart Manager
/// lock sessions, cutting 0.5-3s+ from every cleanup evaluation with identical size accuracy.
pub fn inspect_wsl_vhdx_sizes(volume_filter: Option<&str>) -> Vec<VhdxDiskInfo> {
    inspect_wsl_vhdx_inner(volume_filter, false)
}

fn inspect_wsl_vhdx_inner(volume_filter: Option<&str>, check_running: bool) -> Vec<VhdxDiskInfo> {
    let running = if check_running {
        query_running_wsl_distros()
    } else {
        HashSet::new()
    };
    let vol_prefix = volume_filter
        .map(|v| v.trim().trim_end_matches(['\\', '/']).to_ascii_uppercase())
        .filter(|v| v.len() >= 2 && v.as_bytes()[1] == b':');
    let matches_vol = |p: &Path| -> bool {
        let Some(ref vp) = vol_prefix else {
            return true;
        };
        let s = p.to_string_lossy();
        let bytes = s.as_bytes();
        bytes.len() >= 2 && bytes[1] == b':' && bytes[0].eq_ignore_ascii_case(&vp.as_bytes()[0])
    };
    let mut disks = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    #[cfg(windows)]
    {
        for entry in enum_lxss_registry_entries() {
            let base = PathBuf::from(strip_verbatim(&entry.base_path));
            let vhdx = base.join("ext4.vhdx");
            if !matches_vol(&vhdx) {
                continue;
            }
            let Some((apparent, ondisk, is_sparse)) = file_sizes_and_sparse(&vhdx) else {
                continue;
            };
            let key = norm_key(&vhdx);
            if !seen.insert(key) {
                continue;
            }
            let lower_name = entry.name.to_ascii_lowercase();
            let is_docker = lower_name.starts_with("docker-desktop");
            let is_running = check_running
                && (running.contains(&lower_name) || !detect_file_locks(&[&vhdx]).is_empty());
            disks.push(VhdxDiskInfo {
                id: entry.name.clone(),
                label: if is_docker {
                    format!("Docker Desktop ({})", entry.name)
                } else {
                    format!("WSL2 · {}", entry.name)
                },
                kind: if is_docker { "docker" } else { "wsl2" }.to_string(),
                vhdx_path: vhdx.to_string_lossy().to_string(),
                apparent_bytes: apparent,
                ondisk_bytes: ondisk,
                is_sparse,
                is_running,
                state_code: entry.state,
            });
        }
    }

    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        let docker_candidates = [
            (
                "docker-desktop-data",
                "Docker Desktop (data/ext4.vhdx)",
                local.join(r"Docker\wsl\data\ext4.vhdx"),
            ),
            (
                "docker-data",
                "Docker Desktop (docker_data.vhdx)",
                local.join(r"Docker\wsl\disk\docker_data.vhdx"),
            ),
            (
                "docker-desktop-main",
                "Docker Desktop (main/ext4.vhdx)",
                local.join(r"Docker\wsl\main\ext4.vhdx"),
            ),
        ];
        for (id, label, vhdx) in docker_candidates {
            if !matches_vol(&vhdx) {
                continue;
            }
            let Some((apparent, ondisk, is_sparse)) = file_sizes_and_sparse(&vhdx) else {
                continue;
            };
            if !seen.insert(norm_key(&vhdx)) {
                continue;
            }
            let is_running = check_running
                && (running.contains("docker-desktop")
                    || running.contains("docker-desktop-data")
                    || !detect_file_locks(&[&vhdx]).is_empty());
            disks.push(VhdxDiskInfo {
                id: id.to_string(),
                label: label.to_string(),
                kind: "docker".to_string(),
                vhdx_path: vhdx.to_string_lossy().to_string(),
                apparent_bytes: apparent,
                ondisk_bytes: ondisk,
                is_sparse,
                is_running,
                state_code: None,
            });
        }
    }

    disks.sort_by(|a, b| {
        b.ondisk_bytes
            .cmp(&a.ondisk_bytes)
            .then_with(|| a.id.cmp(&b.id))
    });
    disks
}

#[cfg(windows)]
struct LxssEntry {
    name: String,
    base_path: String,
    state: Option<u32>,
}

#[cfg(windows)]
fn enum_lxss_registry_entries() -> Vec<LxssEntry> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    let subkey = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
    let wide_sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide_sub.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    }
    .is_err()
    {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut index = 0u32;
    let mut name_buf = [0u16; 256];
    loop {
        let mut name_len = name_buf.len() as u32;
        if unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        }
        .is_err()
        {
            break;
        }
        index += 1;

        let mut sub_hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(hkey, PCWSTR(name_buf.as_ptr()), 0, KEY_READ, &mut sub_hkey) }
            .is_ok()
        {
            let name = query_sz(sub_hkey, "DistributionName");
            let base_path = query_sz(sub_hkey, "BasePath");
            let state = query_dword(sub_hkey, "State");
            unsafe {
                let _ = RegCloseKey(sub_hkey);
            }
            if let (Some(name), Some(base_path)) = (name, base_path) {
                if !name.trim().is_empty() && !base_path.trim().is_empty() {
                    out.push(LxssEntry {
                        name,
                        base_path,
                        state,
                    });
                }
            }
        }
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    fn query_sz(hkey: HKEY, val_name: &str) -> Option<String> {
        let wide: Vec<u16> = val_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ty = REG_VALUE_TYPE::default();
        let mut buf = [0u8; 2048];
        let mut len = buf.len() as u32;
        if unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        }
        .is_err()
            || (ty != REG_SZ && ty != REG_EXPAND_SZ)
            || len < 2
        {
            return None;
        }
        let u16s: Vec<u16> = buf[..len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..end]))
    }

    fn query_dword(hkey: HKEY, val_name: &str) -> Option<u32> {
        let wide: Vec<u16> = val_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ty = REG_VALUE_TYPE::default();
        let mut buf = [0u8; 4];
        let mut len = buf.len() as u32;
        if unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        }
        .is_err()
            || ty != REG_DWORD
            || len != 4
        {
            return None;
        }
        Some(u32::from_le_bytes(buf))
    }

    out
}

/// Validates a `.vhdx` target path before any compaction or script generation.
pub fn validate_vhdx_path(vhdx_path: &Path) -> Result<String, String> {
    if !vhdx_path.is_absolute() {
        return Err("虚拟磁盘路径必须是绝对路径".into());
    }
    let clean = strip_verbatim(&vhdx_path.to_string_lossy());
    if clean.is_empty() || clean.chars().any(|c| matches!(c, '\0' | '"' | '\r' | '\n')) {
        return Err("虚拟磁盘路径包含非法字符".into());
    }
    let ext_ok = vhdx_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vhdx"));
    if !ext_ok {
        return Err("仅支持压缩 .vhdx 虚拟磁盘文件".into());
    }
    let md = std::fs::symlink_metadata(vhdx_path)
        .map_err(|e| format!("无法读取虚拟磁盘文件 ({clean}): {e}"))?;
    if md.file_type().is_symlink() {
        return Err("拒绝压缩符号链接/重解析点文件".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (md.file_attributes() & 0x0400) != 0 {
            return Err("拒绝压缩 NTFS 重解析点文件".into());
        }
    }
    if !md.is_file() {
        return Err("目标路径不是普通文件".into());
    }
    Ok(clean)
}

/// Builds a strict read-only `diskpart` compaction script (never mounts read-write).
pub fn build_diskpart_compact_script(vhdx_path: &str) -> Result<String, String> {
    if vhdx_path.is_empty()
        || vhdx_path
            .chars()
            .any(|c| matches!(c, '\0' | '"' | '\r' | '\n'))
    {
        return Err("diskpart 脚本路径校验失败：包含不允许的字符".into());
    }
    if !vhdx_path.to_ascii_lowercase().ends_with(".vhdx") {
        return Err("diskpart 脚本仅接受 .vhdx 路径".into());
    }
    Ok(format!(
        "select vdisk file=\"{vhdx_path}\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\nexit\r\n"
    ))
}

fn ensure_vhdx_unlocked(vhdx_path: &Path, allow_wsl_shutdown: bool) -> Result<bool, String> {
    let locks = detect_file_locks(&[vhdx_path]);
    let running = query_running_wsl_distros();
    if locks.is_empty() && running.is_empty() {
        return Ok(false);
    }
    let lock_names: Vec<String> = locks
        .iter()
        .map(|l| format!("{} (PID {})", l.app_name, l.pid))
        .collect();

    if !allow_wsl_shutdown {
        if !lock_names.is_empty() {
            return Err(format!(
                "虚拟磁盘正被占用（{}）。请先关闭 WSL/Docker 或勾选「允许自动执行 wsl --shutdown」后重试。",
                lock_names.join(", ")
            ));
        }
        return Err(format!(
            "检测到正在运行的 WSL 发行版（{}）。为避免压缩期间冲突，请勾选「允许自动执行 wsl --shutdown」或手动停止后重试。",
            running.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }

    // Politely ask WSL to shut down; NEVER force-kill vmwp.exe or docker!
    let mut shutdown = Command::new("wsl.exe");
    shutdown.arg("--shutdown");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        shutdown.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = shutdown.status();

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let cur_locks = detect_file_locks(&[vhdx_path]);
        if cur_locks.is_empty() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            let names: Vec<String> = cur_locks
                .iter()
                .map(|l| format!("{} (PID {})", l.app_name, l.pid))
                .collect();
            return Err(format!(
                "已执行 wsl --shutdown，但等待 15 秒后文件仍被占用（{}）。若为 Docker Desktop 请先从托盘退出，操作已安全中止（不强制终止进程）。",
                names.join(", ")
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Parses `df -B1 /` output and returns the Used bytes of `/`.
pub fn parse_df_root_used_bytes(stdout: &str) -> Option<u64> {
    // Typical output:
    // Filesystem      1B-blocks        Used   Available Use% Mounted on
    // /dev/sdd   1081101176832 33285996544 994284896256   4% /
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let _header = lines.next()?;
    let data = lines.next()?;
    let cols: Vec<&str> = data.split_whitespace().collect();
    // Columns: [filesystem, blocks, used, available, pct, mount]
    if cols.len() >= 3 {
        return cols[2].parse::<u64>().ok();
    }
    None
}

#[cfg(windows)]
fn run_wsl_command_bounded(args: &[&str], timeout: Duration) -> Option<std::process::Output> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = Command::new("wsl.exe");
    cmd.args(args)
        .env("WSL_UTF8", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(_) => return None,
        }
    }
}

#[cfg(windows)]
fn find_wsl_distro_for_vhdx(vhdx_path: &Path) -> Option<String> {
    let want = norm_key(vhdx_path);
    for entry in enum_lxss_registry_entries() {
        if entry
            .name
            .to_ascii_lowercase()
            .starts_with("docker-desktop")
        {
            continue;
        }
        let base = PathBuf::from(strip_verbatim(&entry.base_path));
        if norm_key(&base.join("ext4.vhdx")) == want {
            return Some(entry.name);
        }
    }
    None
}

#[cfg(windows)]
fn query_wsl_internal_used_bytes(distro: &str) -> Option<u64> {
    let out = run_wsl_command_bounded(
        &["-d", distro, "--", "df", "-B1", "/"],
        Duration::from_secs(10),
    )?;
    if !out.status.success() {
        return None;
    }
    parse_df_root_used_bytes(&decode_wsl_output(&out.stdout))
}

/// Classifies an internal WSL Linux directory into a safe cleanup category:
/// - `"cache"`: rebuildable OS/user cache (`/var/log/journal`, `/var/cache/...`, `/home/<u/>/.cache`, `/root/.cache`)
/// - `"container"`: container runtime image store (`/var/lib/containerd`, `/var/lib/docker`, `/var/lib/containers`)
/// - `"user_dir"`: user-owned subdirectory under `/home/<user>/<subdir>`, `/opt/<subdir>`, or `/root/<subdir>` (excludes dot-config/credential dirs)
/// - `"readonly"`: system/protected paths that must never be deleted directly
pub fn classify_wsl_internal_dir(raw_path: &str) -> &'static str {
    let Ok(norm) = normalize_wsl_posix_path(raw_path) else {
        return "readonly";
    };
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return "readonly";
    }
    match segs.as_slice() {
        ["var", "log", "journal"] => "cache",
        ["var", "cache", sub, ..] if !sub.is_empty() => "cache",
        ["var", "lib", "containerd" | "docker" | "containers"] => "container",
        ["home", user, ".cache", ..] if !user.is_empty() && !user.starts_with('.') => "cache",
        ["root", ".cache", ..] => "cache",
        ["home", user, sub, ..]
            if !user.is_empty()
                && !user.starts_with('.')
                && !sub.is_empty()
                && !sub.starts_with('.') =>
        {
            "user_dir"
        }
        ["opt", sub, ..] if !sub.is_empty() && !sub.starts_with('.') => "user_dir",
        ["root", sub, ..] if !sub.is_empty() && !sub.starts_with('.') => "user_dir",
        _ => "readonly",
    }
}

/// Validates and normalizes an absolute POSIX path inside WSL (rejects traversal & control chars).
pub fn normalize_wsl_posix_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed.starts_with('/')
        || trimmed
            .chars()
            .any(|c| matches!(c, '\0' | '\r' | '\n' | '\\' | '"'))
    {
        return Err("无效的 Linux 路径".into());
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return Err("路径不允许包含相对跳转段（. / ..）".into());
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err("禁止操作根目录 /".into());
    }
    Ok(format!("/{}", parts.join("/")))
}

/// Parses `du -xb` output lines (`<bytes>\t<path>`) into top non-overlapping large internal folders (>= 100 MiB).
pub fn parse_du_top_dirs(stdout: &str) -> Vec<VhdxInternalDir> {
    const MIN_BYTES: u64 = 100 * 1024 * 1024;
    const CONTAINER_ROOTS: &[&str] = &[
        "/var/lib",
        "/var/log",
        "/var/cache",
        "/home",
        "/root",
        "/opt",
    ];
    let mut rows: Vec<VhdxInternalDir> = stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (sz, path) = trimmed.split_once(char::is_whitespace)?;
            let bytes = sz.trim().parse::<u64>().ok()?;
            let path = path.trim().trim_end_matches('/').to_string();
            if bytes < MIN_BYTES || path.is_empty() || CONTAINER_ROOTS.contains(&path.as_str()) {
                return None;
            }
            // Skip bare `/home/<user>` container so its real subdirectories show instead
            if path.starts_with("/home/") && path.matches('/').count() == 2 {
                return None;
            }
            let clean_kind = classify_wsl_internal_dir(&path).to_string();
            Some(VhdxInternalDir {
                path,
                bytes,
                clean_kind,
            })
        })
        .collect();
    rows.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    let mut out: Vec<VhdxInternalDir> = Vec::new();
    for item in rows {
        let overlaps = out.iter().any(|kept| {
            kept.path == item.path
                || item.path.starts_with(&format!("{}/", kept.path))
                || kept.path.starts_with(&format!("{}/", item.path))
        });
        if !overlaps {
            out.push(item);
            if out.len() >= 6 {
                break;
            }
        }
    }
    out
}

#[cfg(windows)]
fn query_wsl_usage_and_top_dirs(distro: &str) -> (Option<u64>, Vec<VhdxInternalDir>) {
    // Run `df` and `du` in a SINGLE WSL invocation so cold-starting a stopped distro only pays
    // VM boot latency once, and use block-based `-x -B1` (faster & aligned with real ext4 usage).
    let script = concat!(
        "echo '===DF==='; ",
        "df -B1 / 2>/dev/null; ",
        "echo '===DU==='; ",
        "du -x -B1 --max-depth=1 /home/* /var/lib /var/log /var/cache /root /opt 2>/dev/null | sort -nr | head -n 30"
    );
    let Some(out) = run_wsl_command_bounded(
        &["-d", distro, "-u", "root", "--", "sh", "-c", script],
        Duration::from_secs(45),
    ) else {
        return (None, Vec::new());
    };
    if !out.status.success() {
        return (None, Vec::new());
    }
    let decoded = decode_wsl_output(&out.stdout);
    let (df_part, du_part) = match decoded.split_once("===DU===") {
        Some((a, b)) => (a.split_once("===DF===").map_or(a, |(_, rest)| rest), b),
        None => (
            decoded
                .split_once("===DF===")
                .map_or(decoded.as_str(), |(_, rest)| rest),
            "",
        ),
    };
    (
        parse_df_root_used_bytes(df_part),
        parse_du_top_dirs(du_part),
    )
}

#[cfg(windows)]
fn run_wsl_fstrim(distro: &str) -> bool {
    // Standard read-safe Linux TRIM: discards only already-unallocated ext4 blocks so Hyper-V /
    // diskpart `compact vdisk` can actually shrink `.vhdx` after files were deleted inside WSL.
    run_wsl_command_bounded(
        &["-d", distro, "-u", "root", "--", "fstrim", "/"],
        Duration::from_secs(25),
    )
    .is_some_and(|out| out.status.success())
}

fn format_gb_short(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.1} GB", bytes as f64 / GIB)
    } else {
        format!("{:.0} MB", bytes as f64 / MIB)
    }
}

/// Opens an internal WSL Linux directory in Windows File Explorer (`\\wsl.localhost\<distro>\...`)
/// so the user can visually inspect files before deciding whether to delete them.
pub fn open_wsl_internal_dir_in_explorer(vhdx_path: &Path, linux_path: &str) -> Result<(), String> {
    let _ = validate_vhdx_path(vhdx_path)?;
    let norm = normalize_wsl_posix_path(linux_path)?;
    #[cfg(windows)]
    {
        let distro = find_wsl_distro_for_vhdx(vhdx_path)
            .ok_or_else(|| "未找到对应的已注册 WSL2 发行版".to_string())?;
        if distro
            .chars()
            .any(|c| matches!(c, '\0' | '\r' | '\n' | '\\' | '/' | '"'))
        {
            return Err("WSL 发行版名称包含非法字符".into());
        }
        // Ensure distro is started so `\\wsl.localhost\<distro>` resolves immediately in Explorer.
        let _ = run_wsl_command_bounded(&["-d", &distro, "--", "true"], Duration::from_secs(8));
        let rel = norm.trim_start_matches('/').replace('/', "\\");
        let unc = format!(r"\\wsl.localhost\{distro}\{rel}");
        let windir = std::env::var_os("WINDIR").ok_or("无法定位 Windows 系统目录")?;
        let explorer = PathBuf::from(windir).join("explorer.exe");
        Command::new(explorer)
            .arg(&unc)
            .spawn()
            .map_err(|e| format!("无法打开 WSL 目录 ({unc}): {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = norm;
        Err("仅支持 Windows 平台".into())
    }
}

/// Safely cleans an internal WSL2 cache, container image store, or user-confirmed directory,
/// then runs `fstrim /` so subsequent `.vhdx` compaction can reclaim the freed blocks on Windows.
pub fn clean_wsl_internal_target(
    vhdx_path: &Path,
    action_kind: &str,
    linux_path: Option<&str>,
) -> Result<WslCleanupReport, String> {
    let _ = validate_vhdx_path(vhdx_path)?;
    let _mutex_guard = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
        .map_err(|e| format!("无法获取操作互斥锁: {e}"))?;

    #[cfg(not(windows))]
    {
        let _ = (action_kind, linux_path);
        return Err("WSL 内部清理仅支持 Windows 平台".into());
    }

    #[cfg(windows)]
    {
        let distro = find_wsl_distro_for_vhdx(vhdx_path)
            .ok_or_else(|| "未找到对应的已注册 WSL2 发行版（暂不支持未注册磁盘）".to_string())?;
        let before_used = query_wsl_internal_used_bytes(&distro);

        let (resolved_target, run_note): (String, String) = match action_kind {
            "system_caches" => {
                let script = concat!(
                    "apt-get clean 2>/dev/null || true; ",
                    "rm -rf /var/lib/apt/lists/* 2>/dev/null || true; ",
                    "journalctl --vacuum-size=50M 2>/dev/null || true; ",
                    "find /home -mindepth 2 -maxdepth 2 -type d -name .cache 2>/dev/null | while IFS= read -r d; do ",
                    "  rm -rf -- \"$d\"/pip \"$d\"/uv \"$d\"/npm \"$d\"/yarn \"$d\"/pnpm \"$d\"/go-build \"$d\"/huggingface/xet \"$d\"/ms-playwright \"$d\"/puppeteer \"$d\"/thumbnails 2>/dev/null || true; ",
                    "done; ",
                    "rm -rf /root/.cache/pip /root/.cache/uv /var/tmp/* 2>/dev/null || true"
                );
                let out = run_wsl_command_bounded(
                    &["-d", &distro, "-u", "root", "--", "sh", "-c", script],
                    Duration::from_secs(60),
                )
                .ok_or_else(|| "WSL 系统缓存清理超时，请稍后重试".to_string())?;
                if !out.status.success() {
                    let err = decode_wsl_output(&out.stderr);
                    return Err(format!("WSL 系统缓存清理失败: {}", err.trim()));
                }
                (
                    "系统缓存（apt / journal / 常见开发缓存）".to_string(),
                    "已清理 apt 缓存、systemd 日志与常见开发缓存".to_string(),
                )
            }
            "cache" => {
                let raw = linux_path.ok_or("缺少目标目录路径")?;
                let norm = normalize_wsl_posix_path(raw)?;
                if classify_wsl_internal_dir(&norm) != "cache" {
                    return Err(format!("路径 {norm} 不属于可自动清理的缓存目录"));
                }
                let out = if norm == "/var/log/journal" {
                    run_wsl_command_bounded(
                        &[
                            "-d",
                            &distro,
                            "-u",
                            "root",
                            "--",
                            "sh",
                            "-c",
                            "journalctl --vacuum-size=50M 2>/dev/null || find /var/log/journal -type f -name '*.journal*' -delete 2>/dev/null || true",
                        ],
                        Duration::from_secs(45),
                    )
                } else if norm == "/var/cache/apt" {
                    run_wsl_command_bounded(
                        &[
                            "-d",
                            &distro,
                            "-u",
                            "root",
                            "--",
                            "sh",
                            "-c",
                            "apt-get clean 2>/dev/null || rm -rf /var/cache/apt/archives/*.deb /var/cache/apt/archives/partial/* 2>/dev/null || true",
                        ],
                        Duration::from_secs(45),
                    )
                } else {
                    // Clean contents inside the cache dir, keeping the cache folder itself intact.
                    run_wsl_command_bounded(
                        &[
                            "-d",
                            &distro,
                            "-u",
                            "root",
                            "--",
                            "sh",
                            "-c",
                            "if [ -d \"$1\" ] && [ ! -L \"$1\" ]; then find \"$1\" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +; fi",
                            "_",
                            &norm,
                        ],
                        Duration::from_secs(90),
                    )
                }
                .ok_or_else(|| format!("清理缓存目录 {norm} 超时"))?;
                if !out.status.success() {
                    let err = decode_wsl_output(&out.stderr);
                    return Err(format!("清理缓存目录失败: {}", err.trim()));
                }
                (norm.clone(), format!("已安全清理缓存目录 {norm}"))
            }
            "container_prune" => {
                let target = linux_path
                    .map(normalize_wsl_posix_path)
                    .transpose()?
                    .unwrap_or_else(|| "/var/lib/containerd".to_string());
                if classify_wsl_internal_dir(&target) != "container" {
                    return Err(format!("路径 {target} 不是受支持的容器运行时目录"));
                }
                let script = concat!(
                    "ran=''; ",
                    "if command -v docker >/dev/null 2>&1; then ",
                    "  if ! docker info >/dev/null 2>&1; then service docker start >/dev/null 2>&1 || true; sleep 2; fi; ",
                    "  if docker info >/dev/null 2>&1; then ",
                    "    docker container prune -f >/dev/null 2>&1 || true; ",
                    "    docker image prune -af >/dev/null 2>&1 || true; ",
                    "    docker builder prune -af >/dev/null 2>&1 || true; ",
                    "    docker network prune -f >/dev/null 2>&1 || true; ",
                    "    ran=\"${ran}docker \"; ",
                    "  fi; ",
                    "fi; ",
                    "if command -v crictl >/dev/null 2>&1; then crictl rmi --prune >/dev/null 2>&1 || true; ran=\"${ran}crictl \"; fi; ",
                    "if command -v nerdctl >/dev/null 2>&1; then nerdctl system prune -af >/dev/null 2>&1 || true; ran=\"${ran}nerdctl \"; fi; ",
                    "if command -v podman >/dev/null 2>&1; then podman system prune -af >/dev/null 2>&1 || true; ran=\"${ran}podman \"; fi; ",
                    "if command -v ctr >/dev/null 2>&1; then ",
                    "  for ns in $(ctr namespaces ls -q 2>/dev/null); do ",
                    "    if [ -z \"$(ctr -n \"$ns\" tasks ls -q 2>/dev/null)\" ] && [ -z \"$(ctr -n \"$ns\" containers ls -q 2>/dev/null)\" ]; then ",
                    "      for img in $(ctr -n \"$ns\" images ls -q 2>/dev/null); do ctr -n \"$ns\" images rm \"$img\" >/dev/null 2>&1 || true; done; ",
                    "      ran=\"${ran}ctr($ns) \"; ",
                    "    fi; ",
                    "  done; ",
                    "fi; ",
                    "printf 'RAN:%s\\n' \"$ran\""
                );
                let out = run_wsl_command_bounded(
                    &["-d", &distro, "-u", "root", "--", "sh", "-c", script],
                    Duration::from_secs(90),
                )
                .ok_or_else(|| "容器镜像清理超时，请检查 WSL 内容器服务状态".to_string())?;
                let stdout = decode_wsl_output(&out.stdout);
                let ran = stdout
                    .lines()
                    .find_map(|l| l.strip_prefix("RAN:"))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let note = if ran.is_empty() {
                    "未检测到正在运行的 Docker/containerd 管理接口（不直接删除 /var/lib/containerd 以防损坏容器状态）；若确认容器服务已废弃，请在 WSL 终端核查后手动清理。".to_string()
                } else {
                    format!("已通过官方容器接口（{ran}）清理未使用的镜像与构建缓存（保留运行中容器与数据卷）")
                };
                (target, note)
            }
            "delete_dir" => {
                let raw = linux_path.ok_or("缺少待删除目录路径")?;
                let norm = normalize_wsl_posix_path(raw)?;
                if classify_wsl_internal_dir(&norm) != "user_dir" {
                    return Err(format!(
                        "安全拦截：路径 {norm} 不属于允许直接删除的用户目录"
                    ));
                }
                let out = run_wsl_command_bounded(
                    &[
                        "-d",
                        &distro,
                        "-u",
                        "root",
                        "--",
                        "sh",
                        "-c",
                        "if [ -e \"$1\" ] && [ ! -L \"$1\" ]; then rm -rf -- \"$1\"; fi",
                        "_",
                        &norm,
                    ],
                    Duration::from_secs(120),
                )
                .ok_or_else(|| format!("删除目录 {norm} 超时"))?;
                if !out.status.success() {
                    let err = decode_wsl_output(&out.stderr);
                    return Err(format!("删除目录失败: {}", err.trim()));
                }
                (norm.clone(), format!("已从 WSL 中删除目录 {norm}"))
            }
            other => return Err(format!("不支持的 WSL 清理动作: {other}")),
        };

        let fstrim_ran = run_wsl_fstrim(&distro);
        let after_used = query_wsl_internal_used_bytes(&distro);
        let freed_internal_bytes = match (before_used, after_used) {
            (Some(b), Some(a)) => b.saturating_sub(a),
            _ => 0,
        };
        let detail = if freed_internal_bytes >= 16 * 1024 * 1024 {
            format!(
                "{run_note}；WSL 内部释放约 {}。点击下方「压缩」即可收缩宿主机 .vhdx 体积。",
                format_gb_short(freed_internal_bytes)
            )
        } else {
            run_note
        };

        Ok(WslCleanupReport {
            distro,
            action_kind: action_kind.to_string(),
            target_path: resolved_target,
            before_used_bytes: before_used,
            after_used_bytes: after_used,
            freed_internal_bytes,
            fstrim_ran,
            detail,
        })
    }
}

/// Safely compacts a WSL2 / Docker Desktop `.vhdx` disk.
/// - `allow_wsl_shutdown`: when `true`, executes `wsl.exe --shutdown` and polls up to 15s for release.
/// - `dry_run`: validates file, inspects real internal usage & lock state, without mutating disk.
pub fn compact_vhdx_disk(
    vhdx_path: &Path,
    allow_wsl_shutdown: bool,
    dry_run: bool,
) -> Result<VhdxCompactReport, String> {
    let started = Instant::now();
    let clean_path = validate_vhdx_path(vhdx_path)?;
    let (before_bytes, before_ondisk_bytes, _) =
        file_sizes_and_sparse(vhdx_path).ok_or_else(|| "无法读取虚拟磁盘物理大小".to_string())?;

    #[cfg(windows)]
    let wsl_distro = find_wsl_distro_for_vhdx(vhdx_path);
    #[cfg(not(windows))]
    let wsl_distro: Option<String> = None;

    if dry_run {
        let locks = detect_file_locks(&[vhdx_path]);
        let running = query_running_wsl_distros();
        #[cfg(windows)]
        let (internal_used_bytes, top_internal_dirs) = wsl_distro
            .as_deref()
            .map(query_wsl_usage_and_top_dirs)
            .unwrap_or((None, Vec::new()));
        #[cfg(not(windows))]
        let (internal_used_bytes, top_internal_dirs): (Option<u64>, Vec<VhdxInternalDir>) =
            (None, Vec::new());

        let estimated_reclaimable_bytes =
            internal_used_bytes.map(|used| before_ondisk_bytes.saturating_sub(used));

        let usage_note = match (internal_used_bytes, estimated_reclaimable_bytes) {
            (Some(used), Some(slack)) if slack < 512 * 1024 * 1024 => format!(
                "内部文件已占 {} / {}，几乎无可回收空洞（预计最多释放约 {}）。如需明显缩小，请先在 WSL 内清理镜像或缓存（如 sudo apt clean / docker system prune）后再压缩。",
                format_gb_short(used),
                format_gb_short(before_ondisk_bytes),
                format_gb_short(slack),
            ),
            (Some(used), Some(slack)) => format!(
                "内部文件实占 {}，虚拟盘空洞约 {}，压缩前将自动执行 fstrim 回收未用块。",
                format_gb_short(used),
                format_gb_short(slack),
            ),
            _ => {
                if !locks.is_empty() {
                    let names: Vec<String> = locks
                        .iter()
                        .map(|l| format!("{} (PID {})", l.app_name, l.pid))
                        .collect();
                    format!("当前被占用：{}（压缩前将自动关闭子系统释放句柄）。", names.join(", "))
                } else if !running.is_empty() {
                    format!(
                        "运行中实例：{}（压缩前将自动关闭以释放句柄）。",
                        running.into_iter().collect::<Vec<_>>().join(", ")
                    )
                } else {
                    "当前无占用句柄，可通过 Optimize-VHD 或只读 diskpart 安全压缩。".to_string()
                }
            }
        };
        return Ok(VhdxCompactReport {
            vhdx_path: clean_path,
            dry_run: true,
            method: "dry_run".into(),
            wsl_was_shutdown: false,
            before_bytes,
            after_bytes: before_bytes,
            before_ondisk_bytes,
            after_ondisk_bytes: before_ondisk_bytes,
            freed_bytes: 0,
            host_free_before: None,
            host_free_after: None,
            internal_used_bytes,
            estimated_reclaimable_bytes,
            fstrim_ran: false,
            top_internal_dirs,
            elapsed_ms: started.elapsed().as_millis() as u64,
            detail: usage_note,
        });
    }

    let _mutex_guard = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
        .map_err(|e| format!("无法获取操作互斥锁: {e}"))?;

    // Run `df` + `fstrim /` + lock release in the interactive user session BEFORE optional UAC
    // elevation (critical under dual-account corporate UAC where WSL belongs to the standard user).
    #[cfg(windows)]
    let (internal_used_bytes, fstrim_ran) = if let Some(ref distro) = wsl_distro {
        let used = query_wsl_internal_used_bytes(distro);
        let trimmed = run_wsl_fstrim(distro);
        (used, trimmed)
    } else {
        (None, false)
    };
    #[cfg(not(windows))]
    let (internal_used_bytes, fstrim_ran): (Option<u64>, bool) = (None, false);

    let estimated_reclaimable_bytes =
        internal_used_bytes.map(|used| before_ondisk_bytes.saturating_sub(used));

    let wsl_was_shutdown = ensure_vhdx_unlocked(vhdx_path, allow_wsl_shutdown)?;

    #[cfg(windows)]
    if !is_elevated() {
        // Release local mutex before elevated worker acquires it.
        drop(_mutex_guard);
        let mut rep = run_elevated_vhdx_worker(&clean_path, allow_wsl_shutdown)?;
        rep.wsl_was_shutdown = rep.wsl_was_shutdown || wsl_was_shutdown;
        rep.fstrim_ran = rep.fstrim_ran || fstrim_ran;
        rep.internal_used_bytes = rep.internal_used_bytes.or(internal_used_bytes);
        rep.estimated_reclaimable_bytes = rep
            .estimated_reclaimable_bytes
            .or(estimated_reclaimable_bytes);
        rep.elapsed_ms = started.elapsed().as_millis() as u64;
        if rep.freed_bytes < 64 * 1024 * 1024 {
            rep.detail = low_yield_detail(
                rep.before_ondisk_bytes,
                rep.internal_used_bytes,
                rep.fstrim_ran,
            );
        }
        return Ok(rep);
    }

    #[cfg(not(windows))]
    {
        let _ = (
            wsl_was_shutdown,
            clean_path,
            internal_used_bytes,
            estimated_reclaimable_bytes,
            fstrim_ran,
        );
        return Err("VHDX 压缩仅支持 Windows 平台".into());
    }

    #[cfg(windows)]
    {
        let host_free = || {
            cleandisk_core::volume::normalize_drive_root(&clean_path)
                .and_then(|root| cleandisk_core::probe_volume_info(&root))
                .map(|v| v.free_bytes)
        };
        let host_free_before = host_free();
        let (method, mut detail) = execute_official_compaction_elevated(&clean_path)?;
        let (after_bytes, after_ondisk_bytes, _) =
            file_sizes_and_sparse(vhdx_path).ok_or("压缩已结束，无法核实镜像实占变化")?;
        let host_free_after = host_free();
        let freed_bytes = before_ondisk_bytes.saturating_sub(after_ondisk_bytes);
        if freed_bytes < 64 * 1024 * 1024 {
            detail = low_yield_detail(before_ondisk_bytes, internal_used_bytes, fstrim_ran);
        }

        Ok(VhdxCompactReport {
            vhdx_path: clean_path,
            dry_run: false,
            method,
            wsl_was_shutdown,
            before_bytes,
            after_bytes,
            before_ondisk_bytes,
            after_ondisk_bytes,
            freed_bytes,
            host_free_before,
            host_free_after,
            internal_used_bytes,
            estimated_reclaimable_bytes,
            fstrim_ran,
            top_internal_dirs: Vec::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            detail,
        })
    }
}

#[cfg(windows)]
fn low_yield_detail(ondisk_bytes: u64, internal_used: Option<u64>, fstrim_ran: bool) -> String {
    let prefix = if fstrim_ran {
        "已完成 fstrim 空闲块标记与只读压缩，但几乎无可回收空洞"
    } else {
        "已完成只读压缩，但几乎无可回收空洞"
    };
    if let Some(used) = internal_used {
        format!(
            "{prefix}：虚拟系统内文件实占约 {} / {}。压缩只回收已删除文件的空闲块，如需明显瘦身，请先在 WSL 内清理缓存/镜像（如 sudo apt clean、docker system prune）后再压缩。",
            format_gb_short(used),
            format_gb_short(ondisk_bytes)
        )
    } else {
        format!(
            "{prefix}：当前绝大部分空间被虚拟系统内部文件实占。如需缩小体积，请先在 WSL / Docker 内部清理镜像或缓存后再压缩。"
        )
    }
}

#[cfg(windows)]
fn execute_official_compaction_elevated(clean_path: &str) -> Result<(String, String), String> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::windows::process::CommandExt;

    // Channel 1: Official Hyper-V PowerShell `Optimize-VHD -Mode Full` (if installed)
    let ps_escaped = clean_path.replace('\'', "''");
    let probe_and_run = format!(
        "if (Get-Command Optimize-VHD -ErrorAction SilentlyContinue) {{ Optimize-VHD -Path '{ps_escaped}' -Mode Full -ErrorAction Stop; Write-Output 'OPTIMIZE_VHD_OK' }} else {{ exit 42 }}"
    );
    if let Ok(out) = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &probe_and_run,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("OPTIMIZE_VHD_OK")
        {
            return Ok((
                "optimize_vhd".into(),
                "已通过官方 Hyper-V Optimize-VHD (-Mode Full) 完成虚拟磁盘压缩。".into(),
            ));
        }
    }

    // Channel 2: Universal built-in `diskpart.exe` read-only zero-block compaction
    let script_content = build_diskpart_compact_script(clean_path)?;
    let script_path =
        std::env::temp_dir().join(format!("cleandisk-diskpart-{}.txt", uuid::Uuid::new_v4()));

    struct TempScriptGuard(PathBuf);
    impl Drop for TempScriptGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&script_path)
            .map_err(|e| format!("无法创建受限 diskpart 临时脚本: {e}"))?;
        f.write_all(script_content.as_bytes())
            .map_err(|e| format!("写入 diskpart 脚本失败: {e}"))?;
        f.flush()
            .map_err(|e| format!("刷新 diskpart 脚本失败: {e}"))?;
    }
    let _script_guard = TempScriptGuard(script_path.clone());

    let out = Command::new("diskpart.exe")
        .args(["/s", &script_path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("调用 diskpart.exe 失败: {e}"))?;

    if !out.status.success() {
        // Best-effort detach in case attach succeeded before compact errored.
        let detach_path =
            std::env::temp_dir().join(format!("cleandisk-detach-{}.txt", uuid::Uuid::new_v4()));
        if let Ok(mut df) = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&detach_path)
        {
            let _ = df.write_all(
                format!("select vdisk file=\"{clean_path}\"\r\ndetach vdisk\r\nexit\r\n")
                    .as_bytes(),
            );
            let _ = df.flush();
            let _ = Command::new("diskpart.exe")
                .args(["/s", &detach_path.to_string_lossy()])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = std::fs::remove_file(&detach_path);
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!(
            "diskpart 只读压缩失败（退出码 {:?}）: {}",
            out.status.code(),
            msg.chars().take(400).collect::<String>()
        ));
    }

    Ok((
        "diskpart_readonly".into(),
        "已通过 Windows 内置 diskpart（attach vdisk readonly + compact vdisk）安全回收零页块。"
            .into(),
    ))
}

#[cfg(windows)]
fn quote_arg(s: &str) -> String {
    let trailing = s.len() - s.trim_end_matches('\\').len();
    format!("\"{s}{}\"", "\\".repeat(trailing))
}

#[cfg(windows)]
fn run_elevated_vhdx_worker(
    clean_path: &str,
    allow_wsl_shutdown: bool,
) -> Result<VhdxCompactReport, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::core::{w, Error, PCWSTR};
    use windows::Win32::Foundation::{
        LocalFree, ERROR_BROKEN_PIPE, ERROR_CANCELLED, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING,
        HLOCAL, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
        SetNamedPipeHandleState, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessId, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let pipe_name = format!("{PIPE_PREFIX}{}", uuid::Uuid::new_v4());
    let wide_name: Vec<u16> = pipe_name.encode_utf16().chain([0]).collect();

    let (pipe, _pipe_handle) = unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;OW)(A;;GRGW;;;BA)"),
            1,
            &mut descriptor,
            None,
        )
        .map_err(|e| format!("无法设置提权通道权限: {e}"))?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let handle = CreateNamedPipeW(
            PCWSTR(wide_name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            64 * 1024,
            0,
            Some(&attrs),
        );
        let res = if handle.is_invalid() {
            Err(format!("无法创建提权通道: {}", Error::from_win32()))
        } else {
            Ok((handle, OwnedHandle::from_raw_handle(handle.0)))
        };
        let _ = LocalFree(HLOCAL(descriptor.0));
        res?
    };

    let flag = if allow_wsl_shutdown {
        " --shutdown-wsl"
    } else {
        ""
    };
    let params_w: Vec<u16> = format!(
        "--elevated-compact-vhdx {} {pipe_name}{flag}",
        quote_arg(clean_path)
    )
    .encode_utf16()
    .chain([0])
    .collect();

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        if com.is_err() && com != RPC_E_CHANGED_MODE {
            return Err(format!(
                "无法初始化 Windows 提权组件: {}",
                Error::from_hresult(com)
            ));
        }
        let launch = ShellExecuteExW(&mut info);
        if com.is_ok() {
            CoUninitialize();
        }
        launch.map_err(|e| {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                "已取消管理员授权，虚拟磁盘压缩未执行".into()
            } else {
                format!("无法启动提权压缩进程: {e}")
            }
        })?;
        if info.hProcess.is_invalid() {
            return Err("系统未返回提权进程句柄".into());
        }
        let _proc_handle = OwnedHandle::from_raw_handle(info.hProcess.0);
        let expected_pid = GetProcessId(info.hProcess);
        if expected_pid == 0 {
            return Err(format!("无法识别提权进程: {}", Error::from_win32()));
        }
        loop {
            match ConnectNamedPipe(pipe, None) {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
                Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => {
                    match WaitForSingleObject(info.hProcess, 50) {
                        WAIT_TIMEOUT => continue,
                        WAIT_OBJECT_0 => {
                            let mut code = 0;
                            let _ = GetExitCodeProcess(info.hProcess, &mut code);
                            return Err(format!("提权压缩未建立结果通道（退出码 {code}）"));
                        }
                        _ => return Err(format!("等待提权进程失败: {}", Error::from_win32())),
                    }
                }
                Err(e) => return Err(format!("连接提权通道失败: {e}")),
            }
            let mut pid = 0;
            if GetNamedPipeClientProcessId(pipe, &mut pid).is_ok() && pid == expected_pid {
                break;
            }
            DisconnectNamedPipe(pipe).map_err(|e| e.to_string())?;
        }
        SetNamedPipeHandleState(pipe, Some(&PIPE_WAIT), None, None).map_err(|e| e.to_string())?;
        let mut written = 0;
        WriteFile(pipe, Some(&[READY]), Some(&mut written), None).map_err(|e| e.to_string())?;
        if written != 1 {
            return Err("提权压缩通道握手失败".into());
        }
    }

    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let mut read = 0;
        match unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut read), None) } {
            Ok(()) if read != 0 => out.extend_from_slice(&buf[..read as usize]),
            Ok(()) => break,
            Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => break,
            Err(e) => return Err(format!("读取提权压缩结果失败: {e}")),
        }
        if out.len() > 4 * 1024 * 1024 {
            return Err("提权压缩返回数据异常过大".into());
        }
    }

    serde_json::from_slice::<Result<VhdxCompactReport, String>>(&out)
        .map_err(|e| format!("提权压缩结果解析失败: {e}"))?
}

/// Entry point for headless `--elevated-compact-vhdx <vhdx_path> <pipe_name> [--shutdown-wsl]`.
#[cfg(windows)]
pub fn write_elevated_vhdx_compact(
    vhdx_path: &str,
    pipe_name: &str,
    allow_wsl_shutdown: bool,
) -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::io::{BufWriter, Read, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};

    if !is_elevated()
        || pipe_name
            .strip_prefix(PIPE_PREFIX)
            .is_none_or(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Err("提权压缩通道无效".into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0)
        .open(pipe_name)
        .map_err(|e| e.to_string())?;
    let mut ready = [0u8];
    file.read_exact(&mut ready).map_err(|e| e.to_string())?;
    if ready != [READY] {
        return Err("提权压缩通道握手失败".into());
    }
    let result = compact_vhdx_disk(Path::new(vhdx_path), allow_wsl_shutdown, false);
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, &result).map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}

#[cfg(not(windows))]
pub fn write_elevated_vhdx_compact(
    _vhdx_path: &str,
    _pipe_name: &str,
    _allow_wsl_shutdown: bool,
) -> Result<(), String> {
    Err("VHDX 压缩仅支持 Windows 平台".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diskpart_script_uses_readonly_attach_and_rejects_injection() {
        let script =
            build_diskpart_compact_script(r"C:\Users\dev\AppData\Local\Docker\wsl\data\ext4.vhdx")
                .unwrap();
        assert!(script.contains("attach vdisk readonly"));
        assert!(script.contains("compact vdisk"));
        assert!(script.contains("detach vdisk"));
        assert!(script.contains("exit"));

        assert!(build_diskpart_compact_script(r#"C:\bad"path\ext4.vhdx"#).is_err());
        assert!(build_diskpart_compact_script("C:\\bad\npath\\ext4.vhdx").is_err());
        assert!(build_diskpart_compact_script(r"C:\bad\file.txt").is_err());
    }

    #[test]
    fn parses_utf16le_and_utf8_wsl_running_output() {
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for cu in "Ubuntu-24.04\r\ndocker-desktop\r\n".encode_utf16() {
            utf16.extend_from_slice(&cu.to_le_bytes());
        }
        let set1 = parse_running_wsl_distros(&utf16);
        assert!(set1.contains("ubuntu-24.04"));
        assert!(set1.contains("docker-desktop"));

        let set2 = parse_running_wsl_distros(b"* Debian\n");
        assert!(set2.contains("debian"));
    }

    #[test]
    fn validates_vhdx_and_supports_non_mutating_dry_run() {
        let base = std::env::temp_dir().join(format!("cleandisk-vhdx-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let fake_vhdx = base.join("ext4.vhdx");
        let not_vhdx = base.join("notes.txt");
        std::fs::write(&fake_vhdx, vec![0u8; 4096]).unwrap();
        std::fs::write(&not_vhdx, b"hello").unwrap();

        assert!(validate_vhdx_path(&not_vhdx).is_err());
        assert!(validate_vhdx_path(&base.join("missing.vhdx")).is_err());

        let rep = compact_vhdx_disk(&fake_vhdx, false, true).unwrap();
        assert!(rep.dry_run);
        assert_eq!(rep.method, "dry_run");
        assert_eq!(rep.before_bytes, 4096);
        assert_eq!(rep.after_bytes, 4096);
        assert_eq!(rep.freed_bytes, 0);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_df_root_used_bytes_from_wsl_output() {
        let sample = "Filesystem      1B-blocks        Used   Available Use% Mounted on\n/dev/sdd   1081101176832 33285996544 994284896256   4% /\n";
        assert_eq!(parse_df_root_used_bytes(sample), Some(33_285_996_544));
        assert_eq!(parse_df_root_used_bytes(""), None);
    }

    #[test]
    fn parses_du_top_internal_dirs_without_container_overlap() {
        let sample = "\
17000000000\t/home/dev\n\
13000000000\t/var/lib\n\
12800000000\t/var/lib/containerd\n\
7000000000\t/home/dev/venv\n\
5800000000\t/home/dev/models\n\
809000000\t/var/log/journal\n\
50000000\t/var/cache/small\n";
        let top = parse_du_top_dirs(sample);
        assert_eq!(top.len(), 4);
        assert_eq!(top[0].path, "/var/lib/containerd");
        assert_eq!(top[0].clean_kind, "container");
        assert_eq!(top[1].path, "/home/dev/venv");
        assert_eq!(top[1].clean_kind, "user_dir");
        assert_eq!(top[2].path, "/home/dev/models");
        assert_eq!(top[2].clean_kind, "user_dir");
        assert_eq!(top[3].path, "/var/log/journal");
        assert_eq!(top[3].clean_kind, "cache");
    }

    #[test]
    fn wsl_path_validator_and_classifier_protect_system_and_dotfiles() {
        assert_eq!(classify_wsl_internal_dir("/var/log/journal"), "cache");
        assert_eq!(classify_wsl_internal_dir("/var/cache/apt"), "cache");
        assert_eq!(classify_wsl_internal_dir("/home/dev/.cache"), "cache");
        assert_eq!(
            classify_wsl_internal_dir("/var/lib/containerd"),
            "container"
        );
        assert_eq!(classify_wsl_internal_dir("/var/lib/docker"), "container");
        assert_eq!(classify_wsl_internal_dir("/home/dev/models"), "user_dir");
        assert_eq!(classify_wsl_internal_dir("/opt/toolchain"), "user_dir");

        // System paths, bare user homes, credentials, traversal, and shell metacharacters MUST stay readonly/rejected.
        for blocked in [
            "/",
            "/usr",
            "/etc",
            "/bin",
            "/var/lib",
            "/var/lib/dpkg",
            "/mnt/c",
            "/home",
            "/home/dev",
            "/home/dev/.ssh",
            "/home/dev/.gnupg",
            "/home/dev/.config",
            "/root",
            "/root/.ssh",
            "/home/dev/../etc",
            "/home/dev/foo\"bar",
            "relative/path",
        ] {
            assert_eq!(
                classify_wsl_internal_dir(blocked),
                "readonly",
                "expected readonly for {blocked}"
            );
        }
        assert!(normalize_wsl_posix_path("/home/dev/../etc").is_err());
        assert!(normalize_wsl_posix_path("home/dev/a").is_err());
        assert!(normalize_wsl_posix_path("/home/dev/a\nb").is_err());
        assert_eq!(
            normalize_wsl_posix_path("/home/dev/models/").unwrap(),
            "/home/dev/models"
        );
    }
}
