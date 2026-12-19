#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;
mod topology_ui;
mod ui;

use ui::DeskflowApp;

fn main() -> eframe::Result<()> {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Deskflow RS — Dual-PC Control & Bidirectional Language Sync")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([920.0, 620.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Deskflow RS",
        native_options,
        Box::new(|cc| {
            theme::apply_theme(&cc.egui_ctx);
            Ok(Box::new(DeskflowApp::new()))
        }),
    )
}
