use std::collections::VecDeque;

use chrono::Local;
use deskflow_rs_protocol::{AppRole, LanguageSyncMode, ScreenLayout};
use serde::{Deserialize, Serialize};

use crate::language::{layout_display_name, layout_short_code};

const MAX_LOGS: usize = 300;
const MAX_LANG_HISTORY: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Stopped,
    Starting,
    Listening,
    Connecting,
    Connected,
    Reconnecting,
    Error,
}

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "Offline",
            Self::Starting => "Starting",
            Self::Listening => "Listening",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Reconnecting => "Reconnecting",
            Self::Error => "Error",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Listening | Self::Connected | Self::Connecting | Self::Reconnecting
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageInfo {
    pub lang_id: u16,
    pub hkl: u64,
    pub short_code: String,
    pub display_name: String,
}

impl LanguageInfo {
    pub fn from_hkl(hkl: u64) -> Self {
        let lang_id = (hkl & 0xFFFF) as u16;
        Self {
            lang_id,
            hkl,
            short_code: layout_short_code(lang_id).to_string(),
            display_name: layout_display_name(lang_id).to_string(),
        }
    }

    pub fn from_lang_id(lang_id: u16) -> Self {
        Self {
            lang_id,
            hkl: lang_id as u64,
            short_code: layout_short_code(lang_id).to_string(),
            display_name: layout_display_name(lang_id).to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageSyncEvent {
    pub timestamp: String,
    pub source: String,
    pub lang_id: u16,
    pub short_code: String,
    pub applied_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    pub addr: String,
    pub width: i32,
    pub height: i32,
    pub active_lang: u16,
    pub installed_langs: Vec<u16>,
    pub rtt_ms: Option<u64>,
    pub is_focused: bool,
}

/// Snapshot of runtime state read by the GUI each frame (and persisted by `--service-agent`
/// to `%PROGRAMDATA%\DeskflowRS\status.json` for seamless live display).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub role: AppRole,
    pub run_state: RunState,
    pub active_screen: String,
    pub local_active_lang: u16,
    pub local_languages: Vec<LanguageInfo>,
    pub peers: Vec<PeerInfo>,
    pub language_history: VecDeque<LanguageSyncEvent>,
    pub logs: VecDeque<LogEntry>,
    pub packets_sent: u64,
    pub packets_recv: u64,
    pub language_syncs: u64,
    pub clipboard_syncs: u64,
    pub is_paused: bool,
    pub error_message: Option<String>,
}

impl Default for EngineSnapshot {
    fn default() -> Self {
        Self {
            role: AppRole::Server,
            run_state: RunState::Stopped,
            active_screen: String::new(),
            local_active_lang: 0x0409,
            local_languages: Vec::new(),
            peers: Vec::new(),
            language_history: VecDeque::new(),
            logs: VecDeque::new(),
            packets_sent: 0,
            packets_recv: 0,
            language_syncs: 0,
            clipboard_syncs: 0,
            is_paused: false,
            error_message: None,
        }
    }
}

impl EngineSnapshot {
    pub fn push_log(&mut self, level: LogLevel, message: impl Into<String>) {
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(LogEntry {
            timestamp: Local::now().format("%H:%M:%S").to_string(),
            level,
            message: message.into(),
        });
    }

    pub fn record_language_event(&mut self, source: impl Into<String>, lang_id: u16, applied_ok: bool) {
        if self.language_history.len() >= MAX_LANG_HISTORY {
            self.language_history.pop_front();
        }
        self.language_history.push_back(LanguageSyncEvent {
            timestamp: Local::now().format("%H:%M:%S").to_string(),
            source: source.into(),
            lang_id,
            short_code: layout_short_code(lang_id).to_string(),
            applied_ok,
        });
        self.language_syncs += 1;
    }
}

/// Commands sent from the GUI to the running Server/Client engine thread.
#[derive(Debug, Clone)]
pub enum EngineCommand {
    Stop,
    SetLanguage(u16),
    CycleLanguage,
    UpdateLayout(ScreenLayout),
    ReturnToServer,
    TogglePause,
    SetMouseSpeed(f32),
    SetLanguageOnly(bool),
    UpdateLanguageConfig {
        mode: LanguageSyncMode,
        detect_alt_shift_chord: bool,
        sync_os_layout_changes: bool,
        sync_server_when_on_client: bool,
        fallback_hotkey_pulse: bool,
    },
}

/// Serializable command envelope passed from the GUI to the always-on background service agent
/// via `%PROGRAMDATA%\DeskflowRS\cmd.json` (zero UAC prompts required!).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServiceIpcCmd {
    Start,
    Stop,
    Restart,
    TogglePause,
    ReturnToServer,
    CycleLanguage,
    SetLanguage(u16),
    ClearLogs,
}
