use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::messages::DEFAULT_PORT;
use crate::topology::ScreenLayout;

/// Application operating role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppRole {
    Server,
    Client,
}

impl Default for AppRole {
    fn default() -> Self {
        Self::Server
    }
}

/// Strategy for keyboard language synchronization across Server and Client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LanguageSyncMode {
    /// Sync whenever Alt+Shift (or layout) changes on either Server OR Client.
    Bidirectional,
    /// Classic Deskflow style: only propagate Server layout changes to Clients.
    ServerToClient,
    /// Only propagate Client layout changes back to Server.
    ClientToServer,
    /// Disable automatic language syncing.
    Disabled,
}

impl Default for LanguageSyncMode {
    fn default() -> Self {
        Self::Bidirectional
    }
}

impl LanguageSyncMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bidirectional => "Bidirectional (Both Ways)",
            Self::ServerToClient => "Server -> Client Only",
            Self::ClientToServer => "Client -> Server Only",
            Self::Disabled => "Disabled",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Bidirectional => {
                "Pressing Alt+Shift on either Server or Client switches language on BOTH PCs."
            }
            Self::ServerToClient => {
                "Only Server layout switches are pushed to connected Clients."
            }
            Self::ClientToServer => {
                "Only Client layout switches are pushed back to the Server."
            }
            Self::Disabled => "Each computer keeps its keyboard language independently.",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_mouse_speed() -> f32 {
    1.0
}

fn default_github_repo() -> String {
    "MojtabaZanganeh/deskflow-rs".to_string()
}

/// Persistent user configuration for Deskflow RS.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub role: AppRole,
    pub screen_name: String,
    pub bind_addr: String,
    pub server_addr: String,
    pub port: u16,
    pub auto_reconnect: bool,
    pub reconnect_interval_ms: u64,
    pub clipboard_sync: bool,
    /// Server policy. Keep the connection and language sync, suppress other sharing.
    #[serde(default)]
    pub language_only: bool,
    pub edge_deadzone_px: i32,
    pub edge_switch_delay_ms: u64,
    pub language_sync_mode: LanguageSyncMode,
    /// Detect Alt+Shift chord directly in the low-level keyboard hook for instant sync.
    pub detect_alt_shift_chord: bool,
    /// Also poll foreground window layout to sync taskbar / Win+Space switches.
    pub sync_os_layout_changes: bool,
    /// If Windows ignores WM_INPUTLANGCHANGEREQUEST, pulse a synthetic Alt+Shift fallback.
    pub fallback_hotkey_pulse: bool,
    /// Also switch the server's own layout when Alt+Shift is pressed while controlling a client.
    pub sync_server_when_on_client: bool,
    /// Register Deskflow RS in Windows startup (`HKCU\...\Run`).
    #[serde(default)]
    pub launch_at_startup: bool,
    /// Automatically start the Server or connect Client when Deskflow RS launches.
    #[serde(default = "default_true")]
    pub auto_start_engine: bool,
    /// Start hidden inside the Windows System Tray.
    #[serde(default)]
    pub start_minimized: bool,
    /// Clicking the window close (X) button hides to System Tray instead of quitting.
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    /// Mouse cursor speed multiplier applied when controlling a client screen (`0.25..=3.0`).
    #[serde(default = "default_mouse_speed")]
    pub client_mouse_speed: f32,
    /// Automatically check GitHub Releases for updates when the app launches.
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    /// GitHub repository (`owner/repo`) queried for release updates.
    #[serde(default = "default_github_repo")]
    pub github_repo: String,
    /// Screen layout graph used by the Server for edge switching and the topology canvas.
    pub layout: ScreenLayout,
}

impl Default for AppConfig {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "MY-PC".to_string());

        Self {
            role: AppRole::Server,
            screen_name: host.clone(),
            bind_addr: "0.0.0.0".to_string(),
            server_addr: "192.168.1.10".to_string(),
            port: DEFAULT_PORT,
            auto_reconnect: true,
            reconnect_interval_ms: 2000,
            clipboard_sync: true,
            language_only: false,
            edge_deadzone_px: 1,
            edge_switch_delay_ms: 0,
            language_sync_mode: LanguageSyncMode::Bidirectional,
            detect_alt_shift_chord: true,
            sync_os_layout_changes: true,
            fallback_hotkey_pulse: true,
            sync_server_when_on_client: true,
            launch_at_startup: false,
            auto_start_engine: true,
            start_minimized: false,
            minimize_to_tray: true,
            client_mouse_speed: 1.0,
            auto_check_updates: true,
            github_repo: default_github_repo(),
            layout: ScreenLayout::default_pair(&host, "CLIENT-PC"),
        }
    }
}

impl AppConfig {
    pub fn share_clipboard(&self) -> bool {
        self.clipboard_sync && !self.language_only
    }

    /// System-wide shared config path used by the Pre-Login Windows Service (`%PROGRAMDATA%\DeskflowRS\config.json`).
    pub fn shared_path() -> PathBuf {
        if let Ok(pd) = std::env::var("PROGRAMDATA") {
            PathBuf::from(pd).join("DeskflowRS").join("config.json")
        } else {
            PathBuf::from(r"C:\ProgramData\DeskflowRS\config.json")
        }
    }

    /// System-wide live status snapshot written by the always-on service agent for the GUI.
    pub fn shared_status_path() -> PathBuf {
        Self::shared_path().with_file_name("status.json")
    }

    /// System-wide command mailbox read by the always-on service agent (no UAC needed!).
    pub fn shared_cmd_path() -> PathBuf {
        Self::shared_path().with_file_name("cmd.json")
    }

    /// Per-user config path under `%APPDATA%\DeskflowRS\config.json`.
    pub fn user_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            PathBuf::from(appdata).join("DeskflowRS").join("config.json")
        } else {
            PathBuf::from("deskflow-rs-config.json")
        }
    }

    /// Returns the active config path: prefers `%PROGRAMDATA%\DeskflowRS\config.json` when
    /// it exists (service mode), otherwise uses the per-user `%APPDATA%` path.
    pub fn default_path() -> PathBuf {
        let shared = Self::shared_path();
        if shared.exists() {
            shared
        } else {
            Self::user_path()
        }
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_only_preserves_settings_and_defaults_off_for_old_configs() {
        let mut json = serde_json::to_value(AppConfig::default()).unwrap();
        json.as_object_mut().unwrap().remove("language_only");
        let mut config: AppConfig = serde_json::from_value(json).unwrap();
        assert!(!config.language_only);
        assert!(config.share_clipboard());
        config.language_only = true;
        assert!(!config.share_clipboard());
        assert_eq!(config.language_sync_mode, LanguageSyncMode::Bidirectional);
        let mut saved: AppConfig = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(saved.language_only);
        saved.language_only = false;
        assert!(saved.share_clipboard());
        saved.clipboard_sync = false;
        assert!(!saved.share_clipboard());
    }
}
