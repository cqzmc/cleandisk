#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use tauri::AppHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenEventW, ReleaseMutex, SetEvent, WaitForSingleObject,
        EVENT_MODIFY_STATE, INFINITE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, ASFW_ANY,
        SW_RESTORE,
    };

    const DEFAULT_MUTEX_NAME: &str = "Local\\CleanDiskGuiSingleInstance";
    const DEFAULT_EVENT_NAME: &str = "Local\\CleanDiskGuiActivateWindowEvent";

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Holds the OS-level single-instance mutex and activation event for the GUI lifetime.
    pub struct SingleInstanceGuard {
        mutex: HANDLE,
        mutex_owned: bool,
        activate_event: Option<HANDLE>,
        shutdown: Arc<AtomicBool>,
        listener: Mutex<Option<JoinHandle<()>>>,
    }

    // SAFETY: Win32 kernel HANDLEs are process-wide and safe to send/close across threads.
    unsafe impl Send for SingleInstanceGuard {}
    unsafe impl Sync for SingleInstanceGuard {}

    impl SingleInstanceGuard {
        pub fn acquire_default() -> Option<Self> {
            Self::acquire_named(DEFAULT_MUTEX_NAME, DEFAULT_EVENT_NAME, true)
        }

        pub(crate) fn acquire_named(
            mutex_name: &str,
            event_name: &str,
            notify_window_fallback: bool,
        ) -> Option<Self> {
            let wide_mutex = to_wide(mutex_name);
            let handle = match unsafe { CreateMutexW(None, true, PCWSTR(wide_mutex.as_ptr())) } {
                Ok(h) => h,
                Err(err) => {
                    // ERROR_ACCESS_DENIED indicates an elevated instance already owns this mutex.
                    if err.code() == ERROR_ACCESS_DENIED.to_hresult() {
                        signal_existing_instance(event_name, notify_window_fallback);
                        return None;
                    }
                    // On unexpected OS error, allow launch rather than silently failing.
                    return Some(Self {
                        mutex: HANDLE::default(),
                        mutex_owned: false,
                        activate_event: None,
                        shutdown: Arc::new(AtomicBool::new(false)),
                        listener: Mutex::new(None),
                    });
                }
            };

            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                signal_existing_instance(event_name, notify_window_fallback);
                return None;
            }

            let wide_event = to_wide(event_name);
            let activate_event =
                unsafe { CreateEventW(None, false, false, PCWSTR(wide_event.as_ptr())) }.ok();

            Some(Self {
                mutex: handle,
                mutex_owned: true,
                activate_event,
                shutdown: Arc::new(AtomicBool::new(false)),
                listener: Mutex::new(None),
            })
        }

        /// Spawns a lightweight background thread that restores and focuses the main window
        /// whenever a second CleanDisk launch signals the activation event.
        pub fn start_activation_listener(&self, app: AppHandle) {
            let Some(event) = self.activate_event else {
                return;
            };
            let raw_event = event.0 as usize;
            let shutdown = self.shutdown.clone();
            if let Ok(join) = std::thread::Builder::new()
                .name("cleandisk-single-instance".into())
                .spawn(move || {
                    let h = HANDLE(raw_event as *mut core::ffi::c_void);
                    loop {
                        let res = unsafe { WaitForSingleObject(h, INFINITE) };
                        if shutdown.load(Ordering::Acquire) || res != WAIT_OBJECT_0 {
                            break;
                        }
                        let app_ui = app.clone();
                        let _ = app.run_on_main_thread(move || {
                            crate::restore_main_window(&app_ui);
                        });
                    }
                })
            {
                if let Ok(mut slot) = self.listener.lock() {
                    *slot = Some(join);
                }
            }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            if let Some(ev) = self.activate_event {
                unsafe {
                    let _ = SetEvent(ev);
                }
            }
            if let Ok(mut slot) = self.listener.lock() {
                if let Some(join) = slot.take() {
                    let _ = join.join();
                }
            }
            if let Some(ev) = self.activate_event.take() {
                unsafe {
                    let _ = CloseHandle(ev);
                }
            }
            if !self.mutex.is_invalid() && !self.mutex.0.is_null() {
                unsafe {
                    if self.mutex_owned {
                        let _ = ReleaseMutex(self.mutex);
                    }
                    let _ = CloseHandle(self.mutex);
                }
            }
        }
    }

    pub(crate) fn signal_existing_instance(event_name: &str, notify_window_fallback: bool) {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let wide_event = to_wide(event_name);
        if let Ok(ev) =
            unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide_event.as_ptr())) }
        {
            unsafe {
                let _ = SetEvent(ev);
                let _ = CloseHandle(ev);
            }
            return;
        }
        if notify_window_fallback {
            let wide_title = to_wide("CleanDisk");
            if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR(wide_title.as_ptr())) } {
                if !hwnd.0.is_null() {
                    unsafe {
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn blocks_second_instance_and_signals_event_until_first_drops() {
            let suffix = uuid::Uuid::new_v4();
            let mutex_name = format!("Local\\CleanDiskTestSingleInstance-{suffix}");
            let event_name = format!("Local\\CleanDiskTestActivateEvent-{suffix}");

            let first = SingleInstanceGuard::acquire_named(&mutex_name, &event_name, false)
                .expect("first instance must acquire lock");

            // Second instance must be rejected and signal the first instance's activation event.
            let second = SingleInstanceGuard::acquire_named(&mutex_name, &event_name, false);
            assert!(second.is_none(), "second instance must not acquire lock");

            let ev = first.activate_event.expect("activation event created");
            assert_eq!(
                unsafe { WaitForSingleObject(ev, 0) },
                WAIT_OBJECT_0,
                "second instance must signal existing activation event"
            );

            drop(first);

            // After first exits (drops), a new instance can acquire the lock cleanly.
            let reopened = SingleInstanceGuard::acquire_named(&mutex_name, &event_name, false);
            assert!(
                reopened.is_some(),
                "new instance must acquire lock after previous instance exits"
            );
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use tauri::AppHandle;

    pub struct SingleInstanceGuard;

    impl SingleInstanceGuard {
        pub fn acquire_default() -> Option<Self> {
            Some(Self)
        }

        pub fn start_activation_listener(&self, _app: AppHandle) {}
    }
}

pub use imp::SingleInstanceGuard;
