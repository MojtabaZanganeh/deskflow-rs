#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;
mod topology_ui;
mod tray;
mod ui;

use deskflow_rs_core::startup;
use deskflow_rs_protocol::AppConfig;
use tray::{TrayHandle, WINDOW_TITLE};
use ui::DeskflowApp;

fn main() -> eframe::Result<()> {
    // Enforce single running instance (prevents duplicate keyboard/mouse hooks)
    let _single_instance = match startup::acquire_single_instance() {
        Some(guard) => guard,
        None => {
            TrayHandle::bring_main_window_to_front();
            return Ok(());
        }
    };

    let launched_minimized = std::env::args().any(|a| a == "--minimized" || a == "-m");
    let config = AppConfig::load_from(&AppConfig::default_path());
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
