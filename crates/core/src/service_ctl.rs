//! Helpers to query, start, stop, restart, and check status of the
//! `DeskflowRSService` Windows Service (which enables pre-login, Lock Screen, and UAC support).

pub const SERVICE_NAME: &str = "DeskflowRSService";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStatus {
    NotInstalled,
    Stopped,
    Running,
}

impl ServiceStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "Not Installed",
            Self::Stopped => "Stopped",
            Self::Running => "Running (Pre-Login Ready)",
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use super::{ServiceStatus, SERVICE_NAME};

    const CREATE_NO_WINDOW: u32 = 0x08000000;

    fn run_sc(args: &[&str]) -> (bool, String) {
        match Command::new("sc.exe")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(out) => {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                (out.status.success(), text)
            }
            Err(e) => (false, e.to_string()),
        }
    }

    fn is_access_denied(output: &str) -> bool {
        let lower = output.to_lowercase();
        lower.contains("access is denied") || lower.contains("failed 5:")
    }

    /// Elevates a `cmd.exe /c ...` sequence via Windows UAC so a non-admin GUI can
    /// reliably stop, start, or restart the `LocalSystem` `DeskflowRSService`.
    fn run_elevated_cmd(cmd_args: &str) -> Result<(), String> {
        let escaped = cmd_args.replace('\'', "''");
        let ps = format!(
            "Start-Process -FilePath 'cmd.exe' -ArgumentList '/c {}' -Verb RunAs -Wait -WindowStyle Hidden",
            escaped
        );
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to elevate command: {}", e))?;
        if out.status.success() {
            Ok(())
        } else {
            Err("UAC prompt was cancelled or failed.".to_string())
        }
    }

    pub fn query_service_status() -> ServiceStatus {
        let (ok, text) = run_sc(&["query", SERVICE_NAME]);
        if !ok {
            return ServiceStatus::NotInstalled;
        }
        if text.contains("RUNNING") {
            ServiceStatus::Running
        } else {
            ServiceStatus::Stopped
        }
    }

    pub fn is_service_running() -> bool {
        query_service_status() == ServiceStatus::Running
    }

    pub fn restart_service() -> Result<(), String> {
        let (ok_stop, out_stop) = run_sc(&["stop", SERVICE_NAME]);
        if !ok_stop && is_access_denied(&out_stop) {
            run_elevated_cmd(&format!(
                "sc.exe stop {} & timeout /t 2 /nobreak >nul & sc.exe start {}",
                SERVICE_NAME, SERVICE_NAME
            ))?;
            std::thread::sleep(std::time::Duration::from_millis(500));
            return if is_service_running() {
                Ok(())
            } else {
                Err("Service did not return to RUNNING state.".to_string())
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(900));
        let (ok_start, out_start) = run_sc(&["start", SERVICE_NAME]);
        if ok_start || is_service_running() {
            Ok(())
        } else {
            Err(format!("Failed to start service: {}", out_start.trim()))
        }
    }

    pub fn start_service() -> Result<(), String> {
        let (ok, out) = run_sc(&["start", SERVICE_NAME]);
        if ok || is_service_running() {
            return Ok(());
        }
        if is_access_denied(&out) {
            run_elevated_cmd(&format!("sc.exe start {}", SERVICE_NAME))?;
            std::thread::sleep(std::time::Duration::from_millis(500));
            if is_service_running() {
                return Ok(());
            }
        }
        Err(format!("Failed to start service: {}", out.trim()))
    }

    pub fn stop_service() -> Result<(), String> {
        let (ok, out) = run_sc(&["stop", SERVICE_NAME]);
        if ok || !is_service_running() {
            return Ok(());
        }
        if is_access_denied(&out) {
            run_elevated_cmd(&format!("sc.exe stop {}", SERVICE_NAME))?;
            std::thread::sleep(std::time::Duration::from_millis(500));
            if !is_service_running() {
                return Ok(());
            }
        }
        Err(format!("Failed to stop service: {}", out.trim()))
    }
}

#[cfg(not(windows))]
mod platform {
    use super::ServiceStatus;

    pub fn query_service_status() -> ServiceStatus {
        ServiceStatus::NotInstalled
    }
    pub fn is_service_running() -> bool {
        false
    }
    pub fn restart_service() -> Result<(), String> {
        Err("Windows Service is only supported on Windows.".to_string())
    }
    pub fn start_service() -> Result<(), String> {
        Err("Windows Service is only supported on Windows.".to_string())
    }
    pub fn stop_service() -> Result<(), String> {
        Err("Windows Service is only supported on Windows.".to_string())
    }
}

pub use platform::{
    is_service_running, query_service_status, restart_service, start_service, stop_service,
};
