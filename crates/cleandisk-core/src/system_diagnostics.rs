use serde::Serialize;
use std::collections::HashMap;
use std::time::Instant;

#[derive(Serialize)]
pub struct ProcessRow {
    pid: u32,
    parent_pid: u32,
    threads: u32,
    name: String,
    path: Option<String>,
    started_at: Option<String>,
    can_terminate: bool,
    can_restart: bool,
    memory_bytes: Option<usize>,
    cpu_percent: Option<f64>,
    io_bytes_per_second: Option<u64>,
}

#[derive(Default)]
pub struct ProcessSampler {
    previous: HashMap<u32, Counters>,
    sampled_at: Option<Instant>,
}

struct Counters {
    created: u64,
    cpu: u64,
    io: Option<u64>,
}

#[derive(Serialize)]
pub struct StartupRow {
    name: String,
    command: String,
    source: String,
    scope: &'static str,
    enabled: Option<bool>,
    can_toggle: bool,
}

#[cfg(windows)]
mod windows_diagnostics {
    use super::*;
    use std::mem::size_of;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::path::{Component, Path, PathBuf, Prefix};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        BOOL, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, ERROR_SUCCESS, FILETIME,
        HANDLE,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Registry::*;
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows::Win32::System::Threading::*;

    impl ProcessSampler {
        pub fn sample(&mut self) -> Result<Vec<ProcessRow>, String> {
            let now = Instant::now();
            let seconds = self
                .sampled_at
                .map(|last| now.duration_since(last).as_secs_f64());
            let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1) as f64;
            let mut next = HashMap::new();
            let mut rows = Vec::new();
            let mut path_buf = vec![0u16; 32768];
            unsafe {
                let snapshot =
                    CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(|e| e.to_string())?;
                let _snapshot = OwnedHandle::from_raw_handle(snapshot.0);
                let mut entry = PROCESSENTRY32W {
                    dwSize: size_of::<PROCESSENTRY32W>() as u32,
                    ..Default::default()
                };
                Process32FirstW(snapshot, &mut entry).map_err(|e| e.to_string())?;
                loop {
                    let pid = entry.th32ProcessID;
                    let mut row = ProcessRow {
                        pid,
                        parent_pid: entry.th32ParentProcessID,
                        threads: entry.cntThreads,
                        name: decode_wide(&entry.szExeFile),
                        path: None,
                        started_at: None,
                        can_terminate: false,
                        can_restart: false,
                        memory_bytes: None,
                        cpu_percent: None,
                        io_bytes_per_second: None,
                    };
                    if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                    {
                        let _process = OwnedHandle::from_raw_handle(process.0);
                        row.path = process_path(process, &mut path_buf);
                        let mut memory = PROCESS_MEMORY_COUNTERS {
                            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                            ..Default::default()
                        };
                        let cb = memory.cb;
                        if GetProcessMemoryInfo(process, &mut memory, cb).is_ok() {
                            row.memory_bytes = Some(memory.WorkingSetSize);
                        }
                        if let Some(current) = counters(process) {
                            row.started_at = Some(current.created.to_string());
                            row.can_terminate = row
                                .path
                                .as_deref()
                                .is_some_and(|path| can_end_process(process, pid, path));
                            row.can_restart = row
                                .path
                                .as_deref()
                                .is_some_and(|path| can_restart_process(process, pid, path));
                            if let (Some(old), Some(elapsed)) = (self.previous.get(&pid), seconds) {
                                if old.created == current.created && elapsed >= 0.25 {
                                    row.cpu_percent = Some(
                                        (current.cpu.saturating_sub(old.cpu) as f64
                                            / (elapsed * cores * 100_000.0))
                                            .min(100.0),
                                    );
                                    row.io_bytes_per_second =
                                        current.io.zip(old.io).map(|(curr, prev)| {
                                            (curr.saturating_sub(prev) as f64 / elapsed) as u64
                                        });
                                }
                            }
                            next.insert(pid, current);
                        }
                    }
                    rows.push(row);
                    if let Err(e) = Process32NextW(snapshot, &mut entry) {
                        if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                            break;
                        }
                        return Err(e.to_string());
                    }
                }
            }
            self.previous = next;
            self.sampled_at = Some(now);
            Ok(rows)
        }
    }

    fn process_path(process: HANDLE, buffer: &mut [u16]) -> Option<String> {
        let mut len = buffer.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
        }
        .ok()?;
        Some(String::from_utf16_lossy(&buffer[..len as usize]))
    }

    fn protected_executable(path: &str) -> bool {
        let path = path.replace('/', "\\").to_ascii_lowercase();
        let path = path.trim_start_matches(r"\\?\");
        crate::is_system_protected_path(path)
            || path.split('\\').any(|part| {
                part.starts_with("microsoft")
                    || matches!(
                        part,
                        "windowsapps"
                            | "onedrive"
                            | "cyvera"
                            | "palo alto networks"
                            | "crowdstrike"
                            | "sentinelone"
                            | "sophos"
                            | "carbon black"
                            | "trellix"
                            | "securityhealthsystray.exe"
                    )
            })
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum RestartableShell {
        Explorer,
        Ctfmon,
        AutoRespawnHost,
    }

    pub(super) fn restartable_shell_kind(path: &str) -> Option<RestartableShell> {
        let windir = std::env::var("WINDIR")
            .unwrap_or_else(|_| r"C:\Windows".to_string())
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase();
        let norm = path
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .to_ascii_lowercase();
        if norm == format!(r"{windir}\explorer.exe") {
            return Some(RestartableShell::Explorer);
        }
        if norm == format!(r"{windir}\system32\ctfmon.exe") {
            return Some(RestartableShell::Ctfmon);
        }
        let sysapps = format!(r"{windir}\systemapps\");
        if norm.starts_with(&sysapps) {
            let file = norm.rsplit('\\').next().unwrap_or("");
            if matches!(
                file,
                "startmenuexperiencehost.exe"
                    | "shellexperiencehost.exe"
                    | "searchhost.exe"
                    | "searchapp.exe"
                    | "textinputhost.exe"
            ) {
                return Some(RestartableShell::AutoRespawnHost);
            }
        }
        None
    }

    fn same_non_critical_user_session(process: HANDLE, pid: u32) -> bool {
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        if pid == std::process::id() {
            return false;
        }
        let mut target_session = 0;
        let mut our_session = 0;
        let mut critical = BOOL::from(true);
        unsafe {
            ProcessIdToSessionId(pid, &mut target_session).is_ok()
                && ProcessIdToSessionId(std::process::id(), &mut our_session).is_ok()
                && target_session != 0
                && target_session == our_session
                && IsProcessCritical(process, &mut critical).is_ok()
                && !critical.as_bool()
        }
    }

    fn can_end_process(process: HANDLE, pid: u32, path: &str) -> bool {
        if protected_executable(path) {
            return false;
        }
        same_non_critical_user_session(process, pid)
    }

    fn can_restart_process(process: HANDLE, pid: u32, path: &str) -> bool {
        restartable_shell_kind(path).is_some() && same_non_critical_user_session(process, pid)
    }

    fn has_other_instance_in_session(exe_name: &str, excluded_pid: u32) -> bool {
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        let mut our_session = 0;
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut our_session) }.is_err() {
            return false;
        }
        let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return false;
        };
        let _snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if unsafe { Process32FirstW(snapshot, &mut entry) }.is_err() {
            return false;
        }
        loop {
            let pid = entry.th32ProcessID;
            if pid != excluded_pid && decode_wide(&entry.szExeFile).eq_ignore_ascii_case(exe_name) {
                let mut sess = 0;
                if unsafe { ProcessIdToSessionId(pid, &mut sess) }.is_ok() && sess == our_session {
                    return true;
                }
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
        false
    }

    pub fn restart_process(pid: u32, started_at: &str) -> Result<(), String> {
        let flags = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        let process = unsafe { OpenProcess(flags, false, pid) }.map_err(|e| e.to_string())?;
        let handle = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let expected = started_at
            .parse::<u64>()
            .map_err(|_| "Invalid process identity.")?;
        if counters(process).is_none_or(|current| current.created != expected) {
            return Err("Process exited or changed. Select it again.".into());
        }
        let path = process_path(process, &mut vec![0; 32768]).ok_or("Process path unavailable.")?;
        let Some(kind) = restartable_shell_kind(&path) else {
            return Err("Only supported Windows shell processes can be restarted here.".into());
        };
        if !can_restart_process(process, pid, &path) {
            return Err("System, security or other-session processes are protected.".into());
        }
        unsafe { TerminateProcess(process, 1) }.map_err(|e| e.to_string())?;
        let _ = unsafe { WaitForSingleObject(process, 3000) };
        drop(handle);

        let relaunch_exe = match kind {
            RestartableShell::Explorer => Some("explorer.exe"),
            RestartableShell::Ctfmon => Some("ctfmon.exe"),
            RestartableShell::AutoRespawnHost => None,
        };
        if let Some(exe_name) = relaunch_exe {
            let mut respawned = false;
            for _ in 0..10 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if has_other_instance_in_session(exe_name, pid) {
                    respawned = true;
                    break;
                }
            }
            if !respawned {
                std::process::Command::new(&path)
                    .spawn()
                    .map_err(|e| format!("Failed to relaunch {exe_name}: {e}"))?;
            }
        }
        Ok(())
    }

    pub fn process_action(pid: u32, started_at: &str, terminate: bool) -> Result<(), String> {
        let flags = PROCESS_QUERY_LIMITED_INFORMATION
            | if terminate {
                PROCESS_TERMINATE
            } else {
                PROCESS_ACCESS_RIGHTS(0)
            };
        let process = unsafe { OpenProcess(flags, false, pid) }.map_err(|e| e.to_string())?;
        let _handle = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let expected = started_at
            .parse::<u64>()
            .map_err(|_| "Invalid process identity.")?;
        if counters(process).is_none_or(|current| current.created != expected) {
            return Err("Process exited or changed. Select it again.".into());
        }
        let path = process_path(process, &mut vec![0; 32768]).ok_or("Process path unavailable.")?;
        if terminate {
            if !can_end_process(process, pid, &path) {
                return Err("System, security or other-session processes are protected.".into());
            }
            unsafe { TerminateProcess(process, 1) }.map_err(|e| e.to_string())?;
        } else {
            let folder = Path::new(&path)
                .parent()
                .filter(|folder| folder.is_dir())
                .ok_or("Executable folder is unavailable.")?;
            let explorer =
                PathBuf::from(std::env::var_os("WINDIR").ok_or("Windows directory unavailable.")?)
                    .join("explorer.exe");
            std::process::Command::new(explorer)
                .arg(folder)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn counters(process: HANDLE) -> Option<Counters> {
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        unsafe { GetProcessTimes(process, created, exited, kernel, user) }.ok()?;
        let as_u64 =
            |time: FILETIME| ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
        let mut io = IO_COUNTERS::default();
        let io = unsafe { GetProcessIoCounters(process, &mut io) }
            .ok()
            .map(|_| io.ReadTransferCount.saturating_add(io.WriteTransferCount));
        Some(Counters {
            created: as_u64(*created),
            cpu: as_u64(*kernel) + as_u64(*user),
            io,
        })
    }

    fn decode_wide(buffer: &[u16]) -> String {
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    struct RegistryKey(HKEY);
    impl Drop for RegistryKey {
        fn drop(&mut self) {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }

    fn open_key(hive: HKEY, path: &str) -> Option<RegistryKey> {
        let mut key = HKEY::default();
        unsafe { RegOpenKeyExW(hive, PCWSTR(wide(path).as_ptr()), 0, KEY_READ, &mut key) }
            .ok()
            .ok()?;
        Some(RegistryKey(key))
    }

    fn approval_path(group: &str) -> String {
        format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\{group}")
    }

    fn startup_status(hive: HKEY, group: &str, name: &str) -> Option<bool> {
        let mut buffer = [0u8; 12];
        let mut len = buffer.len() as u32;
        let mut ty = REG_VALUE_TYPE::default();
        let status = unsafe {
            RegGetValueW(
                hive,
                PCWSTR(wide(&approval_path(group)).as_ptr()),
                PCWSTR(wide(name).as_ptr()),
                RRF_RT_REG_BINARY,
                Some(&mut ty),
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Some(true);
        }
        if status != ERROR_SUCCESS || len != 12 {
            return None;
        }
        match u32::from_le_bytes(buffer[..4].try_into().ok()?) {
            2 | 6 => Some(true),
            3 | 7 => Some(false),
            _ => None,
        }
    }

    fn third_party_startup(command: &str) -> bool {
        let command = command.trim();
        let executable = if let Some(quoted) = command.strip_prefix('"') {
            quoted.split_once('"').map(|(path, _)| path)
        } else {
            command.split_whitespace().next()
        };
        let Some(executable) = executable else {
            return false;
        };
        let path = Path::new(executable);
        if !path.is_absolute()
            || !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            || protected_executable(executable)
        {
            return false;
        }
        path.canonicalize().is_ok_and(|resolved| {
            resolved.is_file() && !protected_executable(&resolved.to_string_lossy())
        })
    }

    pub fn set_startup_enabled(
        source: &str,
        name: &str,
        command: &str,
        expected: bool,
    ) -> Result<(), String> {
        let row = startup_items()?
            .into_iter()
            .find(|row| row.source == source && row.name == name && row.command == command)
            .ok_or("Startup item changed. Select it again.")?;
        if !row.can_toggle || row.enabled != Some(expected) {
            return Err("Startup item is protected or has changed.".into());
        }
        let (hive, group) = if row.scope == "user" {
            (HKEY_CURRENT_USER, "Run")
        } else if row.source.contains(r"\WOW6432Node\") {
            (HKEY_LOCAL_MACHINE, "Run32")
        } else {
            (HKEY_LOCAL_MACHINE, "Run")
        };
        let path = wide(&approval_path(group));
        let name = wide(&row.name);
        let mut value = [0u8; 12];
        // Keep the Windows approval variant if one has already been recorded.
        let mut len = value.len() as u32;
        let status = unsafe {
            RegGetValueW(
                hive,
                PCWSTR(path.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_BINARY,
                None,
                Some(value.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        let state = u32::from_le_bytes(value[..4].try_into().unwrap());
        let variant = match (status, len, state, expected) {
            (ERROR_FILE_NOT_FOUND, _, _, true)
            | (ERROR_SUCCESS, 12, 2, true)
            | (ERROR_SUCCESS, 12, 3, false) => 2u32,
            (ERROR_SUCCESS, 12, 6, true) | (ERROR_SUCCESS, 12, 7, false) => 6u32,
            _ => return Err("Startup approval changed or is managed by Windows.".into()),
        };
        value[..4].copy_from_slice(&(variant + u32::from(expected)).to_le_bytes());
        let time = if expected {
            let now = unsafe { GetSystemTimeAsFileTime() };
            (u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime)
        } else {
            0
        };
        value[4..].copy_from_slice(&time.to_le_bytes());
        unsafe {
            RegSetKeyValueW(
                hive,
                PCWSTR(path.as_ptr()),
                PCWSTR(name.as_ptr()),
                REG_BINARY.0,
                Some(value.as_ptr().cast()),
                value.len() as u32,
            )
        }
        .ok()
        .map_err(|e| e.to_string())
    }

    pub fn startup_items() -> Result<Vec<StartupRow>, String> {
        let mut rows = Vec::new();
        let entries = [
            (HKEY_CURRENT_USER, "user", "Run", false),
            (HKEY_CURRENT_USER, "user", "RunOnce", false),
            (HKEY_LOCAL_MACHINE, "machine", "Run", false),
            (HKEY_LOCAL_MACHINE, "machine", "RunOnce", false),
            (HKEY_LOCAL_MACHINE, "machine", "Run", true),
            (HKEY_LOCAL_MACHINE, "machine", "RunOnce", true),
        ];
        for (hive, scope, kind, wow64) in entries {
            let view = if wow64 { r"WOW6432Node\" } else { "" };
            let path = format!(r"SOFTWARE\{view}Microsoft\Windows\CurrentVersion\{kind}");
            let Some(key) = open_key(hive, &path) else {
                continue;
            };
            let mut name = [0u16; 16384];
            let mut value = vec![0u16; 32768];
            for index in 0.. {
                let mut name_len = name.len() as u32;
                let mut bytes = (value.len() * 2) as u32;
                let mut ty = 0;
                let status = unsafe {
                    RegEnumValueW(
                        key.0,
                        index,
                        PWSTR(name.as_mut_ptr()),
                        &mut name_len,
                        None,
                        Some(&mut ty),
                        Some(value.as_mut_ptr().cast()),
                        Some(&mut bytes),
                    )
                };
                if status == ERROR_MORE_DATA {
                    continue;
                }
                if status != ERROR_SUCCESS {
                    break;
                }
                if ![REG_SZ.0, REG_EXPAND_SZ.0].contains(&ty) {
                    continue;
                }
                let name = String::from_utf16_lossy(&name[..name_len as usize]);
                let command = decode_wide(&value[..bytes as usize / 2]);
                let group = if wow64 { "Run32" } else { kind };
                let enabled = if kind == "Run" {
                    startup_status(hive, group, &name)
                } else {
                    None
                };
                rows.push(StartupRow {
                    name,
                    can_toggle: kind == "Run"
                        && enabled.is_some()
                        && !command.contains('\0')
                        && third_party_startup(&command)
                        && (scope == "user" || crate::is_elevated()),
                    command,
                    enabled,
                    scope,
                    source: format!("{scope}\\{path}"),
                });
            }
        }
        for (var, hive, scope) in [
            ("APPDATA", HKEY_CURRENT_USER, "user"),
            ("PROGRAMDATA", HKEY_LOCAL_MACHINE, "machine"),
        ] {
            let Some(base) = std::env::var_os(var) else {
                continue;
            };
            let dir = std::path::PathBuf::from(base)
                .join(r"Microsoft\Windows\Start Menu\Programs\Startup");
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for item in files.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case("desktop.ini") || !item.path().is_file() {
                    continue;
                }
                rows.push(StartupRow {
                    can_toggle: false,
                    enabled: startup_status(hive, "StartupFolder", &name),
                    name,
                    scope,
                    command: item.path().to_string_lossy().into_owned(),
                    source: dir.to_string_lossy().into_owned(),
                });
            }
        }
        rows.sort_by_cached_key(|row| row.name.to_lowercase());
        Ok(rows)
    }
}

#[cfg(windows)]
pub use windows_diagnostics::{
    process_action, restart_process, set_startup_enabled, startup_items,
};

#[cfg(not(windows))]
pub fn process_action(_pid: u32, _started_at: &str, _terminate: bool) -> Result<(), String> {
    Err("Process management requires Windows.".into())
}

#[cfg(not(windows))]
pub fn restart_process(_pid: u32, _started_at: &str) -> Result<(), String> {
    Err("Process management requires Windows.".into())
}

#[cfg(not(windows))]
pub fn set_startup_enabled(
    _source: &str,
    _name: &str,
    _command: &str,
    _expected: bool,
) -> Result<(), String> {
    Err("Startup management requires Windows.".into())
}

#[cfg(not(windows))]
impl ProcessSampler {
    pub fn sample(&mut self) -> Result<Vec<ProcessRow>, String> {
        Err("Process diagnostics require Windows.".into())
    }
}

#[cfg(not(windows))]
pub fn startup_items() -> Result<Vec<StartupRow>, String> {
    Err("Startup diagnostics require Windows.".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn process_sampler_reads_current_executable_and_memory() {
        let rows = ProcessSampler::default().sample().unwrap();
        let current = rows
            .iter()
            .find(|row| row.pid == std::process::id())
            .unwrap();
        assert!(current
            .path
            .as_ref()
            .is_some_and(|path| path.ends_with(".exe")));
        assert!(current.memory_bytes.is_some_and(|bytes| bytes > 0));
        assert!(current.threads > 0);
        assert!(startup_items().is_ok());

        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
        assert_eq!(
            windows_diagnostics::restartable_shell_kind(&format!(r"{windir}\explorer.exe")),
            Some(windows_diagnostics::RestartableShell::Explorer)
        );
        assert_eq!(
            windows_diagnostics::restartable_shell_kind(&format!(r"{windir}\System32\ctfmon.exe")),
            Some(windows_diagnostics::RestartableShell::Ctfmon)
        );
        assert_eq!(
            windows_diagnostics::restartable_shell_kind(r"C:\Temp\explorer.exe"),
            None
        );
        assert_eq!(
            windows_diagnostics::restartable_shell_kind(&format!(r"{windir}\System32\csrss.exe")),
            None
        );
    }
}
