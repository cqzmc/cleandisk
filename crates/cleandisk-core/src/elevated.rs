use crate::{
    is_elevated, is_system_protected_path, scan_path, ScanOptions, ScanProgress,
    ScanProgressCallback, ScanSnapshot,
};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{BufWriter, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use windows::core::{w, Error, PCWSTR};
use windows::Win32::Foundation::{
    LocalFree, ERROR_BROKEN_PIPE, ERROR_CANCELLED, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING,
    HANDLE, HLOCAL, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    SetNamedPipeHandleState, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const PIPE_PREFIX: &str = r"\\.\pipe\CleanDisk.Scan.";
const MAX_RESULT_BYTES: u64 = 128 * 1024 * 1024;
const READY: u8 = 1;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload")]
enum ScanPacket {
    Progress(ScanProgress),
    Finished(Result<Box<ScanSnapshot>, String>),
}

fn write_packet(writer: &mut impl Write, packet: &ScanPacket) -> Result<(), String> {
    serde_json::to_writer(&mut *writer, packet).map_err(|err| err.to_string())?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|err| err.to_string())
}

fn create_result_pipe(name: &[u16]) -> Result<(HANDLE, OwnedHandle), String> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        // Let the UI own the pipe and allow the elevated worker to connect across accounts.
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;OW)(A;;GRGW;;;BA)"),
            1,
            &mut descriptor,
            None,
        )
        .map_err(|e| format!("无法设置提权通道权限: {e}"))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let pipe = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            64 * 1024,
            0,
            Some(&attributes),
        );
        let result = if pipe.is_invalid() {
            Err(format!("无法创建提权通道: {}", Error::from_win32()))
        } else {
            Ok((pipe, OwnedHandle::from_raw_handle(pipe.0)))
        };
        let _ = LocalFree(HLOCAL(descriptor.0));
        result
    }
}

pub fn run_elevated_scan_worker(target: &str, low_priority: bool) -> Result<ScanSnapshot, String> {
    run_elevated_scan_with_progress(target, low_priority, None)
}

pub fn run_elevated_scan_with_progress(
    target: &str,
    low_priority: bool,
    progress: Option<ScanProgressCallback>,
) -> Result<ScanSnapshot, String> {
    let target = target.trim();
    if target.is_empty() || target.chars().any(|c| matches!(c, '\0' | '"')) {
        return Err("扫描路径无效".into());
    }
    if is_system_protected_path(target) {
        return Err("系统核心保护目录禁止单独提权扫描".into());
    }
    if is_elevated() {
        return scan(target, low_priority, progress);
    }

    use std::os::windows::ffi::OsStrExt;
    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let name = format!("{PIPE_PREFIX}{}", uuid::Uuid::new_v4());
    let wide_name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let (pipe, _pipe_handle) = create_result_pipe(&wide_name)?;
    let fast = if low_priority { "" } else { " --fast" };
    let params: Vec<u16> = format!("--elevated-scan {} {name}{fast}", quote_target(target))
        .encode_utf16()
        .chain([0])
        .collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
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
                "已取消管理员授权".into()
            } else {
                format!("无法启动提权扫描: {e}")
            }
        })?;
        if info.hProcess.is_invalid() {
            return Err("系统未返回提权进程句柄".into());
        }
        let _process_handle = OwnedHandle::from_raw_handle(info.hProcess.0);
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
                            GetExitCodeProcess(info.hProcess, &mut code)
                                .map_err(|e| e.to_string())?;
                            return Err(format!("提权扫描未建立结果通道（退出码 {code}）"));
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
            return Err("提权扫描通道握手失败".into());
        }
    }

    // Read through the Win32 pipe API so EOF is handled explicitly.
    let mut out = Vec::new();
    let mut buffer = [0u8; 32 * 1024];
    loop {
        let mut read = 0;
        match unsafe { ReadFile(pipe, Some(&mut buffer), Some(&mut read), None) } {
            Ok(()) if read != 0 => {
                for part in buffer[..read as usize].split_inclusive(|byte| *byte == b'\n') {
                    out.extend_from_slice(part);
                    if out.len() as u64 > MAX_RESULT_BYTES {
                        return Err("提权扫描结果过大，请缩小扫描范围".into());
                    }
                    if part.last() != Some(&b'\n') {
                        continue;
                    }
                    let packet = serde_json::from_slice::<ScanPacket>(&out)
                        .map_err(|err| format!("提权扫描结果无效: {err}"))?;
                    out.clear();
                    match packet {
                        ScanPacket::Progress(update) => {
                            if let Some(callback) = &progress {
                                callback(update);
                            }
                        }
                        ScanPacket::Finished(result) => return result.map(|snapshot| *snapshot),
                    }
                }
            }
            Ok(()) => break,
            Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => break,
            Err(e) => return Err(format!("读取提权扫描结果失败: {e}")),
        }
    }
    Err("提权扫描结果不完整".into())
}

fn quote_target(path: &str) -> String {
    // Windows interprets backslashes before a closing quote as escapes.
    let trailing = path.len() - path.trim_end_matches('\\').len();
    format!("\"{path}{}\"", "\\".repeat(trailing))
}

fn scan(
    target: &str,
    low_priority: bool,
    progress: Option<ScanProgressCallback>,
) -> Result<ScanSnapshot, String> {
    scan_path(
        ScanOptions {
            root_path: target.into(),
            low_priority,
            ..ScanOptions::default()
        },
        Arc::new(AtomicBool::new(false)),
        progress,
    )
    .map_err(|e| e.to_string())
}

pub fn write_elevated_scan(target: &str, pipe: &str, low_priority: bool) -> Result<(), String> {
    if !is_elevated()
        || pipe
            .strip_prefix(PIPE_PREFIX)
            .is_none_or(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Err("提权扫描通道无效".into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0)
        .open(pipe)
        .map_err(|e| e.to_string())?;
    let mut ready = [0u8];
    file.read_exact(&mut ready).map_err(|e| e.to_string())?;
    if ready != [READY] {
        return Err("提权扫描通道握手失败".into());
    }
    let writer = Arc::new(Mutex::new(BufWriter::new(file)));
    let updates = Arc::clone(&writer);
    let callback: ScanProgressCallback = Arc::new(move |update| {
        if let Ok(mut writer) = updates.lock() {
            let _ = write_packet(&mut *writer, &ScanPacket::Progress(update));
        }
    });
    let result = if is_system_protected_path(target) {
        Err("系统核心保护目录禁止单独提权扫描".into())
    } else {
        scan(target, low_priority, Some(callback))
    };
    let packet = ScanPacket::Finished(result.map(Box::new));
    let mut writer = writer.lock().map_err(|err| err.to_string())?;
    write_packet(&mut *writer, &packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_drive_root_and_paths_with_spaces() {
        assert_eq!(quote_target("C:\\"), "\"C:\\\\\"");
        assert_eq!(quote_target("D:\\App Data\\"), "\"D:\\App Data\\\\\"");
        assert_eq!(quote_target("D:\\App Data"), "\"D:\\App Data\"");
    }

    #[test]
    fn local_pipe_accepts_client_and_transfers_result() {
        let name = format!("{PIPE_PREFIX}{}", uuid::Uuid::new_v4());
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let (server, _handle) = create_result_pipe(&wide).unwrap();
        let client = std::thread::spawn(move || {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .security_qos_flags(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0)
                .open(name)
                .unwrap();
            let mut ready = [0u8];
            file.read_exact(&mut ready).unwrap();
            assert_eq!(ready, [READY]);
            file.write_all(b"scan result").unwrap();
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match unsafe { ConnectNamedPipe(server, None) } {
                Ok(()) => break,
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
                Err(e)
                    if e.code() == ERROR_PIPE_LISTENING.to_hresult()
                        && std::time::Instant::now() < until =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("{e}"),
            }
        }
        let mut pid = 0;
        let mut written = 0;
        let mut read = 0;
        let mut buffer = [0u8; 32];
        unsafe {
            GetNamedPipeClientProcessId(server, &mut pid).unwrap();
            assert_eq!(pid, std::process::id());
            SetNamedPipeHandleState(server, Some(&PIPE_WAIT), None, None).unwrap();
            WriteFile(server, Some(&[READY]), Some(&mut written), None).unwrap();
            ReadFile(server, Some(&mut buffer), Some(&mut read), None).unwrap();
        }
        assert_eq!(&buffer[..read as usize], b"scan result");
        client.join().unwrap();
    }
}
