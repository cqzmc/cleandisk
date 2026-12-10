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
            apparent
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
    let running = query_running_wsl_distros();
    let mut disks = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    #[cfg(windows)]
    {
        for entry in enum_lxss_registry_entries() {
            let base = PathBuf::from(strip_verbatim(&entry.base_path));
            let vhdx = base.join("ext4.vhdx");
            let Some((apparent, ondisk, is_sparse)) = file_sizes_and_sparse(&vhdx) else {
                continue;
            };
            let key = norm_key(&vhdx);
            if !seen.insert(key) {
                continue;
            }
            let lower_name = entry.name.to_ascii_lowercase();
            let is_docker = lower_name.starts_with("docker-desktop");
            let is_running =
                running.contains(&lower_name) || !detect_file_locks(&[&vhdx]).is_empty();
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
            let Some((apparent, ondisk, is_sparse)) = file_sizes_and_sparse(&vhdx) else {
                continue;
            };
            if !seen.insert(norm_key(&vhdx)) {
                continue;
            }
            let is_running = running.contains("docker-desktop")
                || running.contains("docker-desktop-data")
                || !detect_file_locks(&[&vhdx]).is_empty();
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

/// Safely compacts a WSL2 / Docker Desktop `.vhdx` disk.
/// - `allow_wsl_shutdown`: when `true`, executes `wsl.exe --shutdown` and polls up to 15s for release.
/// - `dry_run`: validates file, inspects sizes & lock state, without shutting down WSL or mutating disk.
pub fn compact_vhdx_disk(
    vhdx_path: &Path,
    allow_wsl_shutdown: bool,
    dry_run: bool,
) -> Result<VhdxCompactReport, String> {
    let started = Instant::now();
    let clean_path = validate_vhdx_path(vhdx_path)?;
    let (before_bytes, before_ondisk_bytes, _) =
        file_sizes_and_sparse(vhdx_path).ok_or_else(|| "无法读取虚拟磁盘物理大小".to_string())?;

    if dry_run {
        let locks = detect_file_locks(&[vhdx_path]);
        let running = query_running_wsl_distros();
        let status_note = if !locks.is_empty() {
            let names: Vec<String> = locks
                .iter()
                .map(|l| format!("{} (PID {})", l.app_name, l.pid))
                .collect();
            format!(
                "当前被占用：{}（正式压缩前需先 wsl --shutdown）",
                names.join(", ")
            )
        } else if !running.is_empty() {
            format!(
                "当前运行中的 WSL：{}（建议关闭后压缩）",
                running.into_iter().collect::<Vec<_>>().join(", ")
            )
        } else {
            "当前无占用句柄，可直接通过 Optimize-VHD 或只读 diskpart compact vdisk 安全压缩。"
                .to_string()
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
            elapsed_ms: started.elapsed().as_millis() as u64,
            detail: format!(
                "试运行校验通过（逻辑 {} / 实占 {}）。{status_note}",
                before_bytes, before_ondisk_bytes
            ),
        });
    }

    let _mutex_guard = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
        .map_err(|e| format!("无法获取操作互斥锁: {e}"))?;

    // Run lock release in the interactive user session BEFORE optional UAC elevation
    // (critical under dual-account corporate UAC where WSL belongs to the non-admin user).
    let wsl_was_shutdown = ensure_vhdx_unlocked(vhdx_path, allow_wsl_shutdown)?;

    #[cfg(windows)]
    if !is_elevated() {
        // Release local mutex before elevated worker acquires it.
        drop(_mutex_guard);
        let mut rep = run_elevated_vhdx_worker(&clean_path, allow_wsl_shutdown)?;
        rep.wsl_was_shutdown = rep.wsl_was_shutdown || wsl_was_shutdown;
        rep.elapsed_ms = started.elapsed().as_millis() as u64;
        return Ok(rep);
    }

    #[cfg(not(windows))]
    {
        let _ = (wsl_was_shutdown, clean_path);
        return Err("VHDX 压缩仅支持 Windows 平台".into());
    }

    #[cfg(windows)]
    {
        let (method, detail) = execute_official_compaction_elevated(&clean_path)?;
        let (after_bytes, after_ondisk_bytes, _) =
            file_sizes_and_sparse(vhdx_path).unwrap_or((before_bytes, before_ondisk_bytes, false));
        let freed_ondisk = before_ondisk_bytes.saturating_sub(after_ondisk_bytes);
        let freed_apparent = before_bytes.saturating_sub(after_bytes);
        let freed_bytes = freed_ondisk.max(freed_apparent);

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
            elapsed_ms: started.elapsed().as_millis() as u64,
            detail,
        })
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
}
