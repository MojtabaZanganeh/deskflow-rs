#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;
mod release_notes;
mod topology_ui;
mod tray;
mod ui;
#[cfg(windows)]
mod ui_performance;

use std::time::{Duration, Instant};

use deskflow_rs_core::{service_ctl, startup, EngineCommand, EngineHandle, ServiceIpcCmd};
use deskflow_rs_protocol::{AppConfig, AppRole};
use tray::{TrayHandle, WINDOW_TITLE};
use ui::DeskflowApp;

/// Keep the last complete save while a writer is still replacing the file. Comparing
/// contents also catches rapid successive saves with the same modification time.
fn read_config_change(bytes: Vec<u8>, last_valid: &mut Vec<u8>) -> Option<AppConfig> {
    if bytes == *last_valid {
        return None;
    }
    let config = serde_json::from_slice(&bytes).ok()?;
    *last_valid = bytes;
    Some(config)
}

/// None requires a new engine. An empty command list leaves the session untouched.
fn live_updates(old: &AppConfig, new: &AppConfig) -> Option<Vec<EngineCommand>> {
    let restart = old.role != new.role
        || old.port != new.port
        || old.screen_name != new.screen_name
        || old.clipboard_sync != new.clipboard_sync
        || match new.role {
            AppRole::Server => {
                old.bind_addr != new.bind_addr
                    || old.edge_deadzone_px != new.edge_deadzone_px
                    || old.edge_switch_delay_ms != new.edge_switch_delay_ms
            }
            AppRole::Client => {
                old.server_addr != new.server_addr
                    || old.auto_reconnect != new.auto_reconnect
                    || old.reconnect_interval_ms != new.reconnect_interval_ms
            }
        };
    if restart {
        return None;
    }

    let mut updates = Vec::new();
    if new.role == AppRole::Server {
        if old.language_only != new.language_only {
            updates.push(EngineCommand::SetLanguageOnly(new.language_only));
        }
        if old.client_mouse_speed != new.client_mouse_speed {
            updates.push(EngineCommand::SetMouseSpeed(new.client_mouse_speed));
        }
        if old.layout.nodes != new.layout.nodes {
            updates.push(EngineCommand::UpdateLayout(new.layout.clone()));
        }
    }
    if old.language_sync_mode != new.language_sync_mode
        || old.detect_alt_shift_chord != new.detect_alt_shift_chord
        || old.sync_os_layout_changes != new.sync_os_layout_changes
        || old.sync_server_when_on_client != new.sync_server_when_on_client
        || old.fallback_hotkey_pulse != new.fallback_hotkey_pulse
    {
        updates.push(EngineCommand::UpdateLanguageConfig {
            mode: new.language_sync_mode,
            detect_alt_shift_chord: new.detect_alt_shift_chord,
            sync_os_layout_changes: new.sync_os_layout_changes,
            sync_server_when_on_client: new.sync_server_when_on_client,
            fallback_hotkey_pulse: new.fallback_hotkey_pulse,
        });
    }
    Some(updates)
}

/// Headless always-on background engine launched by `deskflow-rs-service.exe` inside the
/// active console session (works on pre-login Winlogon, Lock Screen, UAC, and Default desktop).
fn run_service_agent() {
    // CRITICAL: headless service agent has no eframe window, so explicitly enable DPI awareness
    // to match WH_MOUSE_LL physical coordinates (fixes 125%/150% mid-screen edge jumps & corner hide).
    deskflow_rs_core::win_input::ensure_dpi_aware();
    let cfg_path = AppConfig::shared_path();
    let status_path = AppConfig::shared_status_path();
    let status_tmp = status_path.with_extension("json.tmp");
    let cmd_path = AppConfig::shared_cmd_path();

    // Ensure shared config exists with sane defaults (migrate from user config if needed)
    if !cfg_path.exists() {
        let fallback = AppConfig::load_from(&AppConfig::user_path());
        let _ = fallback.save_to(&cfg_path);
    }

    let mut last_valid = Vec::new();
    let mut config: Option<AppConfig> = None;
    let mut engine = EngineHandle::new();
    // The first valid config supplies the startup preference unless the GUI has
    // already requested a start or stop. Subsequent saves preserve that choice.
    let mut desired_running = None;

    let mut last_status_write = Instant::now() - Duration::from_secs(1);

    loop {
        let mut start_requested = false;

        // 1. Process commands posted by the GUI (no UAC prompts needed!)
        if let Ok(raw_cmd) = std::fs::read_to_string(&cmd_path) {
            let _ = std::fs::remove_file(&cmd_path);
            if let Ok(cmd) = serde_json::from_str::<ServiceIpcCmd>(&raw_cmd) {
                match cmd {
                    ServiceIpcCmd::Start | ServiceIpcCmd::Restart => {
                        desired_running = Some(true);
                        start_requested = true;
                    }
                    ServiceIpcCmd::Stop => {
                        desired_running = Some(false);
                        engine.stop();
                    }
                    ServiceIpcCmd::TogglePause => {
                        engine.send_command(EngineCommand::TogglePause);
                    }
                    ServiceIpcCmd::ReturnToServer => {
                        engine.send_command(EngineCommand::ReturnToServer);
                    }
                    ServiceIpcCmd::CycleLanguage => {
                        engine.send_command(EngineCommand::CycleLanguage);
                    }
                    ServiceIpcCmd::SetLanguage(id) => {
                        engine.trigger_language_switch(id);
                    }
                    ServiceIpcCmd::ClearLogs => {
                        engine.clear_logs();
                    }
                }
            }
        }

        // 2. Read one complete configuration for both explicit starts and live updates.
        if let Some(new_cfg) = std::fs::read(&cfg_path)
            .ok()
            .and_then(|bytes| read_config_change(bytes, &mut last_valid))
        {
            if *desired_running.get_or_insert(new_cfg.auto_start_engine) && !start_requested {
                match config.as_ref().and_then(|old| live_updates(old, &new_cfg)) {
                    Some(updates) => {
                        for update in updates {
                            engine.send_command(update);
                        }
                    }
                    None => start_requested = true,
                }
            }
            config = Some(new_cfg);
        }
        if start_requested {
            if let Some(saved) = &config {
                engine.start(saved.clone());
            }
        }

        // 3. Publish live status snapshot atomically so the GUI shows real peers, RTT & logs
        if last_status_write.elapsed() >= Duration::from_millis(400) {
            last_status_write = Instant::now();
            let snap = engine.snapshot();
            if let Ok(json) = serde_json::to_string(&snap) {
                if std::fs::write(&status_tmp, json).is_ok() {
                    let _ = std::fs::rename(&status_tmp, &status_path);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn minimized_launch(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--minimized" || arg == "-m")
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    if args.iter().any(|a| a == "--ci-ui-performance") {
        return ui_performance::run();
    }
    #[cfg(windows)]
    if args.iter().any(|a| a == "--ci-update-notes") {
        return release_notes::run_visual_check();
    }

    // Headless Pre-Login Service Agent mode (spawned automatically by DeskflowRSService)
    if args.iter().any(|a| a == "--service-agent") {
        run_service_agent();
        return Ok(());
    }

    let launched_minimized = minimized_launch(&args);
    // A duplicate login launch must preserve the existing window's visibility.
    let _single_instance = match startup::acquire_single_instance() {
        Some(guard) => guard,
        None => {
            if !launched_minimized {
                TrayHandle::bring_main_window_to_front();
            }
            return Ok(());
        }
    };

    let cfg_path = if service_ctl::is_service_running() {
        AppConfig::shared_path()
    } else {
        AppConfig::default_path()
    };
    let config = AppConfig::load_from(&cfg_path);
    let start_hidden = launched_minimized || config.start_minimized;

    let icon = egui::IconData {
        rgba: tray::build_app_icon_rgba(32),
        width: 32,
        height: 32,
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_icon(std::sync::Arc::new(icon))
            .with_inner_size(DeskflowApp::compact_size_for_role(config.role))
            .with_min_inner_size([440.0, 410.0])
            .with_visible(!start_hidden),
        ..Default::default()
    };

    eframe::run_native(
        "Deskflow RS",
        native_options,
        Box::new(move |cc| {
            theme::apply_theme(&cc.egui_ctx);
            let tray = TrayHandle::spawn(cc.egui_ctx.clone());
            let mut app = DeskflowApp::new(config, tray);
            app.set_initial_hidden(start_hidden);
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskflow_rs_protocol::LanguageSyncMode;

    #[test]
    fn login_launches_keep_an_existing_window_hidden() {
        let args = |flag: &str| vec!["deskflow-rs.exe".into(), flag.into()];
        assert!(minimized_launch(&args("--minimized")));
        assert!(minimized_launch(&args("-m")));
        assert!(!minimized_launch(&args("")));
        assert!(!minimized_launch(&args("--service-agent")));
    }

    #[test]
    fn partial_saves_keep_the_last_valid_config_and_retry() {
        let mut last_valid = Vec::new();
        let mut cfg = AppConfig::default();
        cfg.language_only = true;
        let first = serde_json::to_vec(&cfg).unwrap();
        assert!(read_config_change(first.clone(), &mut last_valid).unwrap().language_only);
        assert!(read_config_change(first[..first.len() / 2].to_vec(), &mut last_valid).is_none());
        assert_eq!(last_valid, first);
        assert!(read_config_change(first, &mut last_valid).is_none());
        cfg.language_only = false;
        let next = serde_json::to_vec(&cfg).unwrap();
        assert!(!read_config_change(next, &mut last_valid).unwrap().language_only);
    }

    #[test]
    fn saving_unchanged_or_gui_settings_keeps_the_session() {
        let cfg = AppConfig::default();
        assert!(live_updates(&cfg, &cfg).unwrap().is_empty());
        let new = AppConfig {
            launch_at_startup: true,
            auto_start_engine: false,
            minimize_to_tray: false,
            start_minimized: true,
            auto_check_updates: false,
            github_repo: String::new(),
            ..cfg.clone()
        };
        assert!(live_updates(&cfg, &new).unwrap().is_empty());
    }

    #[test]
    fn one_save_applies_all_live_changes() {
        let cfg = AppConfig::default();
        let mut new = AppConfig {
            language_only: true,
            client_mouse_speed: 1.5,
            language_sync_mode: LanguageSyncMode::ServerToClient,
            detect_alt_shift_chord: false,
            sync_os_layout_changes: false,
            sync_server_when_on_client: false,
            fallback_hotkey_pulse: false,
            ..cfg.clone()
        };
        new.layout.nodes[1].grid_x = -1.0;
        let updates = live_updates(&cfg, &new).unwrap();
        assert!(matches!(updates.as_slice(), [
            EngineCommand::SetLanguageOnly(true),
            EngineCommand::SetMouseSpeed(speed),
            EngineCommand::UpdateLayout(layout),
            EngineCommand::UpdateLanguageConfig {
                mode: LanguageSyncMode::ServerToClient,
                detect_alt_shift_chord: false,
                sync_os_layout_changes: false,
                sync_server_when_on_client: false,
                fallback_hotkey_pulse: false,
            },
        ] if *speed == 1.5 && layout.nodes == new.layout.nodes));
        new.port += 1;
        assert!(live_updates(&cfg, &new).is_none());
    }

    #[test]
    fn client_ignores_server_options_but_applies_its_own_language_settings() {
        let cfg = AppConfig { role: AppRole::Client, ..Default::default() };
        let mut new = AppConfig {
            language_only: true,
            client_mouse_speed: 2.0,
            edge_deadzone_px: 5,
            detect_alt_shift_chord: false,
            ..cfg.clone()
        };
        assert!(matches!(live_updates(&cfg, &new).unwrap().as_slice(), [
            EngineCommand::UpdateLanguageConfig { detect_alt_shift_chord: false, .. },
        ]));
        new.auto_reconnect = false;
        assert!(live_updates(&cfg, &new).is_none());
    }
}
