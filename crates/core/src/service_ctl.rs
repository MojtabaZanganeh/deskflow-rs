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
        let _ = run_sc(&["stop", SERVICE_NAME]);
        std::thread::sleep(std::time::Duration::from_millis(800));
        let (ok, out) = run_sc(&["start", SERVICE_NAME]);
        if ok || is_service_running() {
            Ok(())
        } else {
            Err(format!("Failed to restart service (run as Admin): {}", out.trim()))
        }
    }

    pub fn start_service() -> Result<(), String> {
        let (ok, out) = run_sc(&["start", SERVICE_NAME]);
        if ok || is_service_running() {
            Ok(())
        } else {
            Err(format!("Failed to start service (run as Admin): {}", out.trim()))
        }
    }

    pub fn stop_service() -> Result<(), String> {
        let (ok, out) = run_sc(&["stop", SERVICE_NAME]);
        if ok || !is_service_running() {
            Ok(())
        } else {
            Err(format!("Failed to stop service (run as Admin): {}", out.trim()))
        }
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
