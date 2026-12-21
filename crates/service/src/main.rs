//! Native Windows Service (`DeskflowRSService`) that runs as `LocalSystem` in Session 0
//! and launches `deskflow-rs.exe --service-agent` inside the active interactive console session
//! so Deskflow RS works BEFORE login (Winlogon screen), on the Lock Screen (`Win+L`),
//! across UAC Secure Desktop prompts, and inside elevated Administrator windows.

#[cfg(windows)]
mod win_service {
    use std::ffi::c_void;
    use std::mem;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
    };
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows_sys::Win32::System::Services::{
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE,
        SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess,
        WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        STARTUPINFOW,
    };

    const SERVICE_NAME: &str = "DeskflowRSService";
    const NO_SESSION: u32 = 0xFFFF_FFFF;
    // STANDARD_RIGHTS_REQUIRED | TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE |
    // TOKEN_QUERY | TOKEN_QUERY_SOURCE | TOKEN_ADJUST_PRIVILEGES | TOKEN_ADJUST_GROUPS |
    // TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID
    const TOKEN_ALL_ACCESS_MASK: u32 = 0x000F_01FF;

    static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
    static SESSION_CHANGED: AtomicBool = AtomicBool::new(false);
    static mut STATUS_HANDLE: SERVICE_STATUS_HANDLE = ptr::null_mut();

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn report_status(state: u32, wait_hint_ms: u32) {
        if STATUS_HANDLE.is_null() {
            return;
        }
        let controls = if state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING {
            0
        } else {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint_ms,
        };
        SetServiceStatus(STATUS_HANDLE, &status);
    }

    unsafe extern "system" fn control_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                STOP_REQUESTED.store(true, Ordering::SeqCst);
                report_status(SERVICE_STOP_PENDING, 5000);
                0
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                SESSION_CHANGED.store(true, Ordering::SeqCst);
                0
            }
            SERVICE_CONTROL_INTERROGATE => 0,
            _ => 0,
        }
    }

    unsafe fn spawn_agent_in_session(session_id: u32) -> Option<HANDLE> {
        let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        let agent_exe = exe_dir.join("deskflow-rs.exe");
        if !agent_exe.exists() {
            return None;
        }

        let mut self_token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS_MASK, &mut self_token) == 0 {
            return None;
        }

        let mut dup_token: HANDLE = ptr::null_mut();
        let dup_ok = DuplicateTokenEx(
            self_token,
            TOKEN_ALL_ACCESS_MASK,
            ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut dup_token,
        );
        CloseHandle(self_token);
        if dup_ok == 0 || dup_token.is_null() {
            return None;
        }

        // Move the duplicated LocalSystem primary token into the active console session
        let sid = session_id;
        if SetTokenInformation(
            dup_token,
            TokenSessionId,
            &sid as *const u32 as *const c_void,
            mem::size_of::<u32>() as u32,
        ) == 0
        {
            CloseHandle(dup_token);
            return None;
        }

        let mut env_block: *mut c_void = ptr::null_mut();
        CreateEnvironmentBlock(&mut env_block, dup_token, 0);

        // Launch on winsta0\Winlogon first — the agent itself dynamically attaches to
        // OpenInputDesktop() (Winlogon or Default) so it tracks lock/unlock/UAC live.
        let mut desktop = to_wide("winsta0\\Winlogon");
        let mut cmd_line = to_wide(&format!("\"{}\" --service-agent", agent_exe.display()));
        let work_dir = to_wide(&exe_dir.to_string_lossy());

        let mut si: STARTUPINFOW = mem::zeroed();
        si.cb = mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();

        let mut pi: PROCESS_INFORMATION = mem::zeroed();
        let flags = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;

        let ok = CreateProcessAsUserW(
            dup_token,
            ptr::null(),
            cmd_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            flags,
            env_block,
            work_dir.as_ptr(),
            &si,
            &mut pi,
        );

        if !env_block.is_null() {
            DestroyEnvironmentBlock(env_block);
        }
        CloseHandle(dup_token);

        if ok == 0 {
            return None;
        }
        if !pi.hThread.is_null() {
            CloseHandle(pi.hThread);
        }
        Some(pi.hProcess)
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        let name = to_wide(SERVICE_NAME);
        STATUS_HANDLE = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), ptr::null_mut());
        if STATUS_HANDLE.is_null() {
            return;
        }

        report_status(SERVICE_START_PENDING, 3000);
        STOP_REQUESTED.store(false, Ordering::SeqCst);
        SESSION_CHANGED.store(false, Ordering::SeqCst);
        report_status(SERVICE_RUNNING, 0);

        let mut child_handle: Option<HANDLE> = None;
        let mut child_session: u32 = NO_SESSION;

        while !STOP_REQUESTED.load(Ordering::SeqCst) {
            let active_session = WTSGetActiveConsoleSessionId();
            let session_changed = SESSION_CHANGED.swap(false, Ordering::SeqCst);

            // Check if current child exited
            if let Some(h) = child_handle {
                if WaitForSingleObject(h, 0) == WAIT_OBJECT_0 {
                    CloseHandle(h);
                    child_handle = None;
                    child_session = NO_SESSION;
                }
            }

            // If active console session changed, restart the agent inside the new session
            if (session_changed || active_session != child_session) && active_session != NO_SESSION {
                if let Some(h) = child_handle.take() {
                    TerminateProcess(h, 0);
                    WaitForSingleObject(h, 2000);
                    CloseHandle(h);
                }
                child_session = NO_SESSION;
            }

            // Launch agent in the active console session (pre-login Winlogon OR logged-in user)
            if child_handle.is_none() && active_session != NO_SESSION {
                if let Some(h) = spawn_agent_in_session(active_session) {
                    child_handle = Some(h);
                    child_session = active_session;
                }
            }

            std::thread::sleep(Duration::from_millis(800));
        }

        // Clean shutdown: terminate spawned agent cleanly
        if let Some(h) = child_handle.take() {
            TerminateProcess(h, 0);
            WaitForSingleObject(h, 2000);
            CloseHandle(h);
        }

        report_status(SERVICE_STOPPED, 0);
    }

    pub fn run() {
        let mut name = to_wide(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name.as_mut_ptr(),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: ptr::null_mut(),
                lpServiceProc: None,
            },
        ];

        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr());
        }
    }
}

fn main() {
    #[cfg(windows)]
    win_service::run();
}
