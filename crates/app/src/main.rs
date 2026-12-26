#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;
mod topology_ui;
mod tray;
mod ui;

use std::time::{Duration, Instant, SystemTime};

use deskflow_rs_core::{service_ctl, startup, EngineCommand, EngineHandle, ServiceIpcCmd};
use deskflow_rs_protocol::AppConfig;
use tray::{TrayHandle, WINDOW_TITLE};
use ui::DeskflowApp;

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

    let read_mtime = || -> Option<SystemTime> {
        std::fs::metadata(&cfg_path)
            .and_then(|m| m.modified())
            .ok()
    };

    // Ensure shared config exists with sane defaults (migrate from user config if needed)
    if !cfg_path.exists() {
        let fallback = AppConfig::load_from(&AppConfig::user_path());
        let _ = fallback.save_to(&cfg_path);
    }

    let mut last_mtime = read_mtime();
    let mut config = AppConfig::load_from(&cfg_path);
    let mut engine = EngineHandle::new();
    let mut desired_running = config.auto_start_engine;
    if desired_running {
        engine.start(config.clone());
    }

    let mut last_status_write = Instant::now() - Duration::from_secs(1);

    loop {
        std::thread::sleep(Duration::from_millis(250));

        // 1. Process commands posted by the GUI (no UAC prompts needed!)
        if let Ok(raw_cmd) = std::fs::read_to_string(&cmd_path) {
            let _ = std::fs::remove_file(&cmd_path);
            if let Ok(cmd) = serde_json::from_str::<ServiceIpcCmd>(&raw_cmd) {
                match cmd {
                    ServiceIpcCmd::Start => {
                        config = AppConfig::load_from(&cfg_path);
                        last_mtime = read_mtime();
                        desired_running = true;
                        engine.start(config.clone());
                    }
                    ServiceIpcCmd::Stop => {
                        desired_running = false;
                        engine.stop();
                        deskflow_rs_core::win_input::restore_cursor_to_center();
                    }
                    ServiceIpcCmd::Restart => {
                        config = AppConfig::load_from(&cfg_path);
                        last_mtime = read_mtime();
                        desired_running = true;
                        engine.stop();
                        std::thread::sleep(Duration::from_millis(250));
                        engine.start(config.clone());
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

        // 2. Hot-reload shared config changes immediately when saved by the GUI
        let now_mtime = read_mtime();
        if now_mtime != last_mtime {
            last_mtime = now_mtime;
            let new_cfg = AppConfig::load_from(&cfg_path);
            let core_same = new_cfg.role == config.role
                && new_cfg.bind_addr == config.bind_addr
                && new_cfg.server_addr == config.server_addr
                && new_cfg.port == config.port
                && new_cfg.screen_name == config.screen_name;
            let sharing_changed = new_cfg.language_only != config.language_only;
            let only_speed_changed = core_same
                && new_cfg.language_sync_mode == config.language_sync_mode
                && (new_cfg.client_mouse_speed - config.client_mouse_speed).abs() > 0.001;
            let only_layout_changed = core_same
                && new_cfg.language_sync_mode == config.language_sync_mode
                && (new_cfg.client_mouse_speed - config.client_mouse_speed).abs() <= 0.001
                && new_cfg.layout.nodes != config.layout.nodes;
            let only_lang_changed = core_same
                && (new_cfg.client_mouse_speed - config.client_mouse_speed).abs() <= 0.001
                && new_cfg.layout.nodes == config.layout.nodes
                && (new_cfg.language_sync_mode != config.language_sync_mode
                    || new_cfg.detect_alt_shift_chord != config.detect_alt_shift_chord
                    || new_cfg.sync_os_layout_changes != config.sync_os_layout_changes
                    || new_cfg.sync_server_when_on_client != config.sync_server_when_on_client
                    || new_cfg.fallback_hotkey_pulse != config.fallback_hotkey_pulse);

            config = new_cfg;
            if desired_running {
                if core_same && sharing_changed {
                    engine.send_command(EngineCommand::SetLanguageOnly(config.language_only));
                }
                if only_speed_changed {
                    engine.send_command(EngineCommand::SetMouseSpeed(config.client_mouse_speed));
                } else if only_layout_changed {
                    engine.send_command(EngineCommand::UpdateLayout(config.layout.clone()));
                } else if only_lang_changed {
                    engine.send_command(EngineCommand::UpdateLanguageConfig {
                        mode: config.language_sync_mode,
                        detect_alt_shift_chord: config.detect_alt_shift_chord,
                        sync_os_layout_changes: config.sync_os_layout_changes,
                        sync_server_when_on_client: config.sync_server_when_on_client,
                        fallback_hotkey_pulse: config.fallback_hotkey_pulse,
                    });
                } else if !core_same || !sharing_changed {
                    engine.stop();
                    engine.start(config.clone());
                }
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
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Headless Pre-Login Service Agent mode (spawned automatically by DeskflowRSService)
    if args.iter().any(|a| a == "--service-agent") {
        run_service_agent();
        return Ok(());
    }

    // Enforce single running GUI instance
    let _single_instance = match startup::acquire_single_instance() {
        Some(guard) => guard,
        None => {
            TrayHandle::bring_main_window_to_front();
            return Ok(());
        }
    };

    let launched_minimized = args.iter().any(|a| a == "--minimized" || a == "-m");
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

    let init_size = if config.role == deskflow_rs_protocol::AppRole::Server {
        [476.0, 579.0]
    } else {
        [476.0, 480.0]
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_icon(std::sync::Arc::new(icon))
            .with_inner_size(init_size)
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
            Ok(Box::new(DeskflowApp::new(config, tray)))
        }),
    )
}
