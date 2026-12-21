#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;
mod topology_ui;
mod tray;
mod ui;

use std::time::{Duration, SystemTime};

use deskflow_rs_core::{service_ctl, startup, EngineHandle};
use deskflow_rs_protocol::AppConfig;
use tray::{TrayHandle, WINDOW_TITLE};
use ui::DeskflowApp;

/// Headless background engine launched by `deskflow-rs-service.exe` inside the
/// active console session (works on pre-login Winlogon, Lock Screen, UAC, and Default desktop).
fn run_service_agent() {
    // CRITICAL: headless service agent has no eframe window, so explicitly enable DPI awareness
    // to match WH_MOUSE_LL physical coordinates (fixes 125%/150% mid-screen edge jumps & corner hide).
    deskflow_rs_core::win_input::ensure_dpi_aware();

    let cfg_path = AppConfig::shared_path();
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
    engine.start(config.clone());

    loop {
        std::thread::sleep(Duration::from_millis(350));
        let now_mtime = read_mtime();
        if now_mtime != last_mtime {
            last_mtime = now_mtime;
            let new_cfg = AppConfig::load_from(&cfg_path);
            let only_speed_changed = new_cfg.role == config.role
                && new_cfg.bind_addr == config.bind_addr
                && new_cfg.server_addr == config.server_addr
                && new_cfg.port == config.port
                && new_cfg.screen_name == config.screen_name
                && new_cfg.language_sync_mode == config.language_sync_mode
                && (new_cfg.client_mouse_speed - config.client_mouse_speed).abs() > 0.001;

            config = new_cfg;
            if only_speed_changed {
                engine.send_command(deskflow_rs_core::EngineCommand::SetMouseSpeed(
                    config.client_mouse_speed,
                ));
            } else {
                engine.stop();
                engine.start(config.clone());
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Headless Pre-Login Service Agent mode (spawned by DeskflowRSService as LocalSystem)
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

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_icon(std::sync::Arc::new(icon))
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([920.0, 620.0])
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
