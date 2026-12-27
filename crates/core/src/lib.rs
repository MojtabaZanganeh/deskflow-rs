pub mod clipboard;
pub mod client;
pub mod events;
pub mod language;
pub mod server;
pub mod service_ctl;
pub mod startup;
mod transport;
pub mod updater;
pub mod win_input;

pub use events::{
    EngineCommand, EngineSnapshot, LanguageInfo, LanguageSyncEvent, LogEntry, LogLevel, PeerInfo,
    RunState, ServiceIpcCmd,
};
pub use language::{AltShiftTracker, LanguageGuard, layout_short_code, layout_display_name};

use std::sync::{Arc, Mutex};
use std::thread;

use deskflow_rs_protocol::{AppConfig, AppRole};

/// Returns local IPv4 LAN addresses sorted so primary home/office LAN IPs
/// (e.g., `192.168.1.x`) appear first and loopback/link-local addresses are skipped.
pub fn get_local_lan_ips() -> Vec<String> {
    use std::net::{IpAddr, ToSocketAddrs, UdpSocket};

    let mut ips: Vec<String> = Vec::new();
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();

    if !host.is_empty() {
        if let Ok(addrs) = (host.as_str(), 0u16).to_socket_addrs() {
            for addr in addrs {
                if let IpAddr::V4(v4) = addr.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() {
                        let s = v4.to_string();
                        if !ips.contains(&s) {
                            ips.push(s);
                        }
                    }
                }
            }
        }
    }

    // Fallback probe (sends zero packets) in case hostname resolution missed an adapter
    if ips.is_empty() {
        for target in ["192.168.1.1:80", "192.168.0.1:80", "8.8.8.8:80"] {
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
                if sock.connect(target).is_ok() {
                    if let Ok(local) = sock.local_addr() {
                        if let IpAddr::V4(v4) = local.ip() {
                            if !v4.is_loopback() && !v4.is_link_local() {
                                let s = v4.to_string();
                                if !ips.contains(&s) {
                                    ips.push(s);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Sort so real LAN addresses (192.168.x.x except VirtualBox .56.x) come first
    ips.sort_by_key(|ip| {
        if ip.starts_with("192.168.") && !ip.starts_with("192.168.56.") {
            0
        } else if ip.starts_with("172.") {
            1
        } else if ip.starts_with("10.") {
            2
        } else {
            3
        }
    });

    ips
}

/// Thread-safe handle driving either the Server or Client engine from the GUI.
pub struct EngineHandle {
    state: Arc<Mutex<EngineSnapshot>>,
    stop_flag: Arc<std::sync::atomic::AtomicBool>,
    cmd_tx: Option<std::sync::mpsc::Sender<EngineCommand>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl EngineHandle {
    pub fn new() -> Self {
        let mut snap = EngineSnapshot::default();
        snap.local_languages = language::get_installed_languages();
        snap.local_active_lang = language::get_active_lang_id();
        Self {
            state: Arc::new(Mutex::new(snap)),
            stop_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cmd_tx: None,
            worker: None,
        }
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn is_running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }

    pub fn start(&mut self, config: AppConfig) {
        self.stop();

        self.stop_flag
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel::<EngineCommand>();
        self.cmd_tx = Some(tx);

        let state = Arc::clone(&self.state);
        let stop_flag = Arc::clone(&self.stop_flag);

        {
            let mut snap = state.lock().unwrap();
            snap.role = config.role;
            snap.run_state = RunState::Starting;
            snap.active_screen = config.screen_name.clone();
            snap.local_languages = language::get_installed_languages();
            snap.local_active_lang = language::get_active_lang_id();
            snap.peers.clear();
            snap.is_paused = false;
            snap.error_message = None;
            snap.push_log(
                LogLevel::Info,
                format!(
                    "Starting Deskflow RS in {:?} mode (lang sync: {:?})...",
                    config.role, config.language_sync_mode
                ),
            );
        }

        let handle = thread::Builder::new()
            .name("deskflow-rs-engine".to_string())
            .spawn(move || match config.role {
                AppRole::Server => server::run_server(config, state, stop_flag, rx),
                AppRole::Client => client::run_client(config, state, stop_flag, rx),
            })
            .expect("failed to spawn engine thread");

        self.worker = Some(handle);
    }

    pub fn stop(&mut self) {
        self.stop_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(EngineCommand::Stop);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Ok(mut snap) = self.state.lock() {
            snap.run_state = RunState::Stopped;
            snap.is_paused = false;
            snap.peers.clear();
        }
    }

    pub fn send_command(&self, cmd: EngineCommand) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    pub fn refresh_local_languages(&self) {
        if let Ok(mut snap) = self.state.lock() {
            snap.local_languages = language::get_installed_languages();
            snap.local_active_lang = language::get_active_lang_id();
        }
    }

    /// Manually switches the local language and broadcasts the change if running.
    pub fn trigger_language_switch(&self, lang_id: u16) {
        if self.is_running() {
            self.send_command(EngineCommand::SetLanguage(lang_id));
        } else {
            let ok = language::apply_language_id(lang_id, false);
            let actual = language::get_active_lang_id();
            if let Ok(mut snap) = self.state.lock() {
                if actual != 0 {
                    snap.local_active_lang = actual;
                }
                snap.record_language_event("Local", lang_id, ok);
            }
        }
    }

    pub fn clear_logs(&self) {
        if let Ok(mut snap) = self.state.lock() {
            snap.logs.clear();
        }
    }
}

impl Default for EngineHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
