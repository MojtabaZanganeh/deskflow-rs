/// Windows auto-start registration (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`)
/// and single-instance mutex guard.
#[cfg(windows)]
mod platform {
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE_NAME: &str = "DeskflowRS";
    const MUTEX_NAME: &str = "Local\\DeskflowRS_SingleInstance_Mutex";

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Guard holding the single-instance Windows mutex for the lifetime of the app.
    pub struct SingleInstanceGuard {
        handle: HANDLE,
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }

    /// Attempts to claim the single-instance mutex.
    /// Returns `None` if another instance of Deskflow RS is already running.
    pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
        let name = to_wide(MUTEX_NAME);
        unsafe {
            let handle = CreateMutexW(ptr::null(), 1, name.as_ptr());
            if handle.is_null() {
                return Some(SingleInstanceGuard { handle });
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return None;
            }
            Some(SingleInstanceGuard { handle })
        }
    }

    /// Returns `true` if `DeskflowRS` is currently registered in `HKCU\...\Run`.
    pub fn is_startup_enabled() -> bool {
        let key_path = to_wide(RUN_KEY);
        let val_name = to_wide(VALUE_NAME);
        unsafe {
            let mut hkey: HKEY = ptr::null_mut();
            let status = RegOpenKeyExW(HKEY_CURRENT_USER, key_path.as_ptr(), 0, KEY_READ, &mut hkey);
            if status != ERROR_SUCCESS {
                return false;
            }
            let mut data_type: u32 = 0;
            let mut data_len: u32 = 0;
            let query = RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                ptr::null_mut(),
                &mut data_type,
                ptr::null_mut(),
                &mut data_len,
            );
            RegCloseKey(hkey);
            query == ERROR_SUCCESS && data_len > 0
        }
    }

    /// Enables or disables automatic launch of Deskflow RS at Windows login.
    /// Launches with `--minimized` so it starts silently inside the System Tray.
    pub fn set_startup_enabled(enabled: bool) -> Result<(), String> {
        let key_path = to_wide(RUN_KEY);
        let val_name = to_wide(VALUE_NAME);

        unsafe {
            let mut hkey: HKEY = ptr::null_mut();
            let status =
                RegOpenKeyExW(HKEY_CURRENT_USER, key_path.as_ptr(), 0, KEY_WRITE, &mut hkey);
            if status != ERROR_SUCCESS {
                return Err(format!("Failed to open Run registry key (code {})", status));
            }

            let result = if enabled {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("Failed to locate executable: {}", e))?;
                let cmd = format!("\"{}\" --minimized", exe.display());
                let wide_cmd = to_wide(&cmd);
                let byte_len = (wide_cmd.len() * std::mem::size_of::<u16>()) as u32;
                let set_status = RegSetValueExW(
                    hkey,
                    val_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide_cmd.as_ptr() as *const u8,
                    byte_len,
                );
                if set_status == ERROR_SUCCESS {
                    Ok(())
                } else {
                    Err(format!("RegSetValueExW failed (code {})", set_status))
                }
            } else {
                let del_status = RegDeleteValueW(hkey, val_name.as_ptr());
                // ERROR_FILE_NOT_FOUND (2) is fine when already disabled
                if del_status == ERROR_SUCCESS || del_status == 2 {
                    Ok(())
                } else {
                    Err(format!("RegDeleteValueW failed (code {})", del_status))
                }
            };

            RegCloseKey(hkey);
            result
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub struct SingleInstanceGuard;

    pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }

    pub fn is_startup_enabled() -> bool {
        false
    }

    pub fn set_startup_enabled(_enabled: bool) -> Result<(), String> {
        Err("Windows startup registration is only supported on Windows.".to_string())
    }
}

pub use platform::{
    acquire_single_instance, is_startup_enabled, set_startup_enabled, SingleInstanceGuard,
};
