use thiserror::Error;

#[derive(Debug, Error)]
pub enum MutexError {
    #[error("Another CleanDisk cleanup or migration operation is already in progress")]
    AlreadyRunning,
    #[error("Failed to acquire OS mutation lock: {0}")]
    OsError(String),
}

/// Cross-process Windows Named Mutex guard ensuring two CleanDisk mutations
/// (cleanup, rollback, relocation, purge) never run concurrently.
pub struct MutationLockGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

impl MutationLockGuard {
    #[cfg(windows)]
    pub fn acquire(name: &str) -> Result<Self, MutexError> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};

        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
            .map_err(|e| MutexError::OsError(e.to_string()))?;

        let wait = unsafe { WaitForSingleObject(handle, 0) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(MutexError::AlreadyRunning);
        }

        Ok(Self { handle })
    }

    #[cfg(not(windows))]
    pub fn acquire(_name: &str) -> Result<Self, MutexError> {
        Ok(Self {})
    }
}

#[cfg(windows)]
impl Drop for MutationLockGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        unsafe {
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}
