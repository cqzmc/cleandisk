pub use cleandisk_rules::infer_required_closed_processes;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockingProcess {
    pub pid: u32,
    pub app_name: String,
    pub service_short_name: String,
}

/// Gate 3: Uses Windows Restart Manager (`RmStartSession` / `RmRegisterResources` / `RmGetList`)
/// to detect any process or Windows service holding a file handle or memory-mapped DLL/native module.
#[cfg(windows)]
pub fn detect_file_locks(paths: &[&Path]) -> Vec<LockingProcess> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
        RM_PROCESS_INFO,
    };

    if paths.is_empty() {
        return Vec::new();
    }

    let mut session_handle = 0u32;
    let mut session_key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let st = unsafe { RmStartSession(&mut session_handle, 0, PWSTR(session_key.as_mut_ptr())) };
    if st != ERROR_SUCCESS {
        return Vec::new();
    }

    struct SessionGuard(u32);
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RmEndSession(self.0);
            }
        }
    }
    let _guard = SessionGuard(session_handle);

    let wide_storage: Vec<Vec<u16>> = paths
        .iter()
        .take(64) // Keep Restart Manager batch lean
        .map(|p| {
            p.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        })
        .collect();
    let ptrs: Vec<PCWSTR> = wide_storage.iter().map(|w| PCWSTR(w.as_ptr())).collect();

    let reg = unsafe { RmRegisterResources(session_handle, Some(&ptrs), None, None) };
    if reg != ERROR_SUCCESS {
        return Vec::new();
    }

    let mut needed = 0u32;
    let mut count = 0u32;
    let mut reboot_reasons = 0u32;
    let first = unsafe {
        RmGetList(
            session_handle,
            &mut needed,
            &mut count,
            None,
            &mut reboot_reasons,
        )
    };
    if (first != ERROR_MORE_DATA && first != ERROR_SUCCESS) || needed == 0 {
        return Vec::new();
    }

    count = needed;
    let mut infos = vec![RM_PROCESS_INFO::default(); count as usize];
    let second = unsafe {
        RmGetList(
            session_handle,
            &mut needed,
            &mut count,
            Some(infos.as_mut_ptr()),
            &mut reboot_reasons,
        )
    };
    if second != ERROR_SUCCESS {
        return Vec::new();
    }

    infos[..count as usize]
        .iter()
        .map(|pi| LockingProcess {
            pid: pi.Process.dwProcessId,
            app_name: utf16_slice_to_string(&pi.strAppName),
            service_short_name: utf16_slice_to_string(&pi.strServiceShortName),
        })
        .collect()
}

#[cfg(windows)]
fn utf16_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(not(windows))]
pub fn detect_file_locks(_paths: &[&Path]) -> Vec<LockingProcess> {
    Vec::new()
}

/// Captures a lightweight snapshot of all currently running process executable names
/// (lowercased, e.g. `"chrome.exe"`, `"code.exe"`) via Win32 ToolHelp (< 2 ms, no WMI).
#[cfg(windows)]
pub fn snapshot_running_process_names() -> HashSet<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return HashSet::new();
    };
    if snap == INVALID_HANDLE_VALUE {
        return HashSet::new();
    }

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = HandleGuard(snap);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut names = HashSet::new();
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let name = utf16_slice_to_string(&entry.szExeFile)
                .trim()
                .to_ascii_lowercase();
            if !name.is_empty() {
                names.insert(name);
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    names
}

#[cfg(not(windows))]
pub fn snapshot_running_process_names() -> HashSet<String> {
    HashSet::new()
}

/// Merges explicitly declared `required_closed_processes` with host processes inferred from `path`,
/// preserving display casing of declared entries while deduplicating case-insensitively.
pub fn merge_required_closed_processes(declared: &[String], path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for proc_name in declared {
        let trimmed = proc_name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_string());
        }
    }
    for inferred in infer_required_closed_processes(path) {
        if seen.insert(inferred.to_ascii_lowercase()) {
            out.push(inferred);
        }
    }
    out
}

/// Returns the subset of `required` process names currently present in `running_procs`.
pub fn find_active_required_processes(
    required: &[String],
    running_procs: &HashSet<String>,
) -> Vec<String> {
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    for proc_name in required {
        let trimmed = proc_name.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.is_empty() && running_procs.contains(&lower) && seen.insert(lower) {
            hits.push(trimmed.to_string());
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_contains_current_process_name() {
        let cur_exe = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        let running = snapshot_running_process_names();
        assert!(
            running.contains(&cur_exe),
            "expected current process '{cur_exe}' in running snapshot"
        );
    }

    #[test]
    fn infers_host_processes_without_false_matching_source_dirs() {
        assert_eq!(
            infer_required_closed_processes(
                r"C:\Users\dev\AppData\Local\Google\Chrome\User Data\Default\Cache"
            ),
            vec!["chrome.exe"]
        );
        assert_eq!(
            infer_required_closed_processes(
                r"C:\Users\dev\AppData\Local\Microsoft\Edge\User Data\Profile 1\GPUCache"
            ),
            vec!["msedge.exe"]
        );
        assert_eq!(
            infer_required_closed_processes(r"D:\Users\dev\AppData\Roaming\Cursor\Cache"),
            vec!["cursor.exe"]
        );
        assert_eq!(
            infer_required_closed_processes(r"D:\Code\Cache"),
            vec!["code.exe"]
        );
        assert!(
            infer_required_closed_processes(r"D:\code\my-project\target").is_empty(),
            "source directory named 'code' must not be misclassified as VS Code"
        );
    }
}
