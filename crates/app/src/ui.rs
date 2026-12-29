use std::sync::{Arc, Mutex};

use deskflow_rs_core::service_ctl::{self, ServiceStatus};
use deskflow_rs_core::updater::{self, ReleaseInfo, UpdateCheckOutcome};
use deskflow_rs_core::{
    layout_display_name, layout_short_code, startup, EngineCommand, EngineHandle, EngineSnapshot,
    LogLevel, RunState, ServiceIpcCmd,
};
use deskflow_rs_protocol::{AppConfig, AppRole, LanguageSyncMode, ScreenLayout};
use egui::{CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, Ui, Vec2};

use crate::theme::{
    card, card_accent, compact_badge, draw_logo, draw_nav_icon, ghost_button, metric_card,
    primary_button, secondary_button, status_pill, styled_input, styled_input_with_hint,
    styled_slider, toggle_switch, Palette,
};
use crate::topology_ui::draw_topology_canvas;
use crate::tray::{TrayEvent, TrayHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowMode {
    Compact,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavTab {
    Overview,
    Screens,
    Language,
    Settings,
    Logs,
}

impl NavTab {
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Screens => "Screens",
            Self::Language => "Language Sync",
            Self::Settings => "Settings",
            Self::Logs => "Live Logs",
        }
    }

    fn icon_kind(self) -> u8 {
        match self {
            Self::Overview => 0,
            Self::Screens => 1,
            Self::Language => 2,
            Self::Settings => 3,
            Self::Logs => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFilter {
    All,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
enum UpdateUiState {
    Idle,
    Checking,
    UpToDate(String),
    Available(ReleaseInfo),
    Installing,
    ReadyToRestartForInstall,
    Error(String),
}

pub struct DeskflowApp {
    config: AppConfig,
    engine: EngineHandle,
    tray: TrayHandle,
    allow_quit: bool,
    hidden: bool,
    window_mode: WindowMode,
    tab: NavTab,
    port_text: String,
    log_filter: LogFilter,
    log_search: String,
    auto_scroll_logs: bool,
    save_toast: Option<(String, f64)>,
    restarting_until: Option<f64>,
    update_state: Arc<Mutex<UpdateUiState>>,
    service_status: ServiceStatus,
    last_service_poll: f64,
    cached_service_snap: EngineSnapshot,
    last_status_read: f64,
    local_ips: Vec<String>,
}

fn connection_status(
    snap: &EngineSnapshot,
    restarting: bool,
    language_only: bool,
) -> (&'static str, egui::Color32, bool) {
    if restarting {
        return ("Restarting", Palette::AMBER, true);
    }
    if snap.is_paused && snap.run_state.is_active() {
        return ("Paused", Palette::AMBER, false);
    }
    match snap.run_state {
        RunState::Listening if snap.peers.is_empty() => ("Waiting for client", Palette::AMBER, true),
        RunState::Listening if language_only => ("Mouse off", Palette::AMBER, false),
        RunState::Listening | RunState::Connected => ("Connected", Palette::EMERALD, true),
        RunState::Connecting | RunState::Reconnecting | RunState::Starting => {
            (snap.run_state.label(), Palette::AMBER, true)
        }
        RunState::Error => ("Error", Palette::ROSE, false),
        RunState::Stopped => ("Offline", Palette::TEXT_MUTED, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_server_fits_while_waiting_and_connected() {
        let config = AppConfig {
            role: AppRole::Server,
            auto_start_engine: false,
            auto_check_updates: false,
            ..Default::default()
        };
        let mut app = DeskflowApp::new(config, TrayHandle::disconnected());
        app.local_ips = vec!["192.168.100.100".to_owned()];
        app.service_status = ServiceStatus::Running;
        let connected = EngineSnapshot {
            run_state: RunState::Listening,
            peers: vec![deskflow_rs_core::PeerInfo {
                name: "CLIENT".into(), addr: "192.168.100.101".into(),
                width: 1920, height: 1080, active_lang: 0x0409,
                installed_langs: vec![0x0409], rtt_ms: Some(12), is_focused: false,
            }],
            ..Default::default()
        };
        let waiting = EngineSnapshot { run_state: RunState::Listening, ..Default::default() };
        assert_eq!(connection_status(&waiting, false, true).0, "Waiting for client");
        assert_eq!(connection_status(&connected, false, true).0, "Mouse off");
        assert_eq!(connection_status(&connected, false, false).0, "Connected");
        assert_eq!(connection_status(&connected, true, false).0, "Restarting");
        let size = DeskflowApp::compact_size_for_role(AppRole::Server);
        let mut measurements = Vec::new();
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let ctx = egui::Context::default();
            crate::theme::apply_theme(&ctx);
            for language_only in [false, true] {
                app.config.language_only = language_only;
                for snap in [&waiting, &connected] {
                    let mut input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                    let _ = ctx.run(input, |ctx| {
                        let scroll = app.render_compact(ctx, snap, 0.0);
                        let content = scroll.content_size.y;
                        let height = scroll.inner_rect.height();
                        measurements.push((scale, language_only, snap.peers.len(), content, height - content));
                    });
                }
            }
        }
        // The panel already supplies a 16 pt bottom margin. Leave at most
        // one extra line of spacing for rounding across Windows scale factors.
        assert!(
            measurements.iter().all(|&(_, _, _, _, gap)| (0.0..=10.0).contains(&gap)),
            "Compact server (scale, language_only, peers, content height, remaining space): {measurements:?}"
        );
    }
}

impl DeskflowApp {
    pub fn new(mut config: AppConfig, tray: TrayHandle) -> Self {
        // Keep UI toggle synchronized with the real Windows Registry Run key
        config.launch_at_startup = startup::is_startup_enabled();
        let port_text = config.port.to_string();
        let mut engine = EngineHandle::new();
        let service_status = service_ctl::query_service_status();

        // The integrated background service owns the engine whenever it is running
        // (working seamlessly on Login screen, Lock screen, UAC, and Desktop).
        if config.auto_start_engine && service_status != ServiceStatus::Running {
            engine.start(config.clone());
        }

        let mut cached_service_snap = engine.snapshot();
        if service_status == ServiceStatus::Running {
            if let Some(live) = read_service_snapshot() {
                cached_service_snap = live;
            }
        }

        let update_state = Arc::new(Mutex::new(UpdateUiState::Idle));

        let mut app = Self {
            config,
            engine,
            tray,
            allow_quit: false,
            hidden: false,
            window_mode: WindowMode::Compact,
            tab: NavTab::Overview,
            port_text,
            log_filter: LogFilter::All,
            log_search: String::new(),
            auto_scroll_logs: true,
            save_toast: None,
            restarting_until: None,
            update_state,
            service_status,
            last_service_poll: 0.0,
            cached_service_snap,
            last_status_read: 0.0,
            local_ips: deskflow_rs_core::get_local_lan_ips(),
        };

        if app.config.auto_check_updates {
            app.start_update_check(None);
        }

        app
    }

    pub fn set_initial_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
    }

    fn start_update_check(&mut self, ctx: Option<egui::Context>) {
        if let Ok(mut st) = self.update_state.lock() {
            if matches!(*st, UpdateUiState::Checking | UpdateUiState::Installing) {
                return;
            }
            *st = UpdateUiState::Checking;
        }
        let repo = self.config.github_repo.clone();
        let current = env!("CARGO_PKG_VERSION").to_string();
        let state = Arc::clone(&self.update_state);

        std::thread::Builder::new()
            .name("deskflow-rs-update-check".to_string())
            .spawn(move || {
                let next = match updater::check_latest_release(&repo, &current) {
                    Ok(UpdateCheckOutcome::UpToDate { latest, .. }) => {
                        UpdateUiState::UpToDate(latest)
                    }
                    Ok(UpdateCheckOutcome::UpdateAvailable(info)) => {
                        UpdateUiState::Available(info)
                    }
                    Err(err) => UpdateUiState::Error(err),
                };
                if let Ok(mut st) = state.lock() {
                    *st = next;
                }
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            })
            .ok();
    }

    fn start_update_install(&mut self, info: ReleaseInfo, ctx: egui::Context) {
        if let Ok(mut st) = self.update_state.lock() {
            *st = UpdateUiState::Installing;
        }
        let state = Arc::clone(&self.update_state);
        self.save_toast = Some(("Downloading update...".to_string(), ctx.input(|i| i.time) + 15.0));

        std::thread::Builder::new()
            .name("deskflow-rs-update-install".to_string())
            .spawn(move || {
                let next = match updater::download_and_launch_update(&info) {
                    Ok(_) => UpdateUiState::ReadyToRestartForInstall,
                    Err(err) => UpdateUiState::Error(err),
                };
                if let Ok(mut st) = state.lock() {
                    *st = next;
                }
                ctx.request_repaint();
            })
            .ok();
    }

    fn apply_startup_setting(&mut self, ctx: &egui::Context) {
        let msg = match startup::set_startup_enabled(self.config.launch_at_startup) {
            Ok(()) => {
                if self.config.launch_at_startup {
                    "Added to Windows startup".to_string()
                } else {
                    "Removed from Windows startup".to_string()
                }
            }
            Err(e) => {
                self.config.launch_at_startup = startup::is_startup_enabled();
                format!("Startup error: {}", e)
            }
        };
        let _ = self.config.save_to(&AppConfig::default_path());
        self.save_toast = Some((msg, ctx.input(|i| i.time) + 3.0));
    }

    fn service_running(&self) -> bool {
        self.service_status == ServiceStatus::Running
    }

    fn send_service_cmd(&self, cmd: &ServiceIpcCmd) {
        let path = AppConfig::shared_cmd_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(cmd) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    fn is_active_running(&self, snap: &EngineSnapshot) -> bool {
        if self.service_running() {
            snap.run_state.is_active() || snap.run_state == RunState::Starting
        } else {
            self.engine.is_running()
        }
    }

    fn sync_port_from_text(&mut self) {
        if let Ok(p) = self.port_text.trim().parse::<u16>() {
            if p > 0 {
                self.config.port = p;
            }
        }
    }

    fn active_config_path(&self) -> std::path::PathBuf {
        if self.service_running() {
            AppConfig::shared_path()
        } else {
            AppConfig::default_path()
        }
    }

    fn save_config(&mut self, ctx: &egui::Context) {
        self.sync_port_from_text();
        let path = self.active_config_path();
        let msg = match self.config.save_to(&path) {
            Ok(()) => "Settings saved".to_string(),
            Err(e) => format!("Save failed: {}", e),
        };
        self.save_toast = Some((msg, ctx.input(|i| i.time) + 2.8));
    }

    fn set_input_sharing(&mut self, enabled: bool, ctx: &egui::Context) {
        self.config.language_only = !enabled;
        if let Err(err) = self.config.save_to(&self.active_config_path()) {
            self.config.language_only = enabled;
            self.save_toast = Some((format!("Save failed: {err}"), ctx.input(|i| i.time) + 3.0));
            return;
        }
        if !self.service_running() {
            self.engine.send_command(EngineCommand::SetLanguageOnly(!enabled));
        }
    }

    fn toggle_engine(&mut self, ctx: &egui::Context, snap: &EngineSnapshot) {
        self.restarting_until = None;
        let now = ctx.input(|i| i.time);
        if self.service_running() {
            if self.is_active_running(snap) {
                self.send_service_cmd(&ServiceIpcCmd::Stop);
                self.cached_service_snap.run_state = RunState::Stopped;
                self.cached_service_snap.is_paused = false;
                self.cached_service_snap.peers.clear();
                self.last_status_read = now + 0.55;
            } else {
                self.sync_port_from_text();
                let _ = self.config.save_to(&AppConfig::shared_path());
                self.send_service_cmd(&ServiceIpcCmd::Start);
                self.cached_service_snap.run_state = RunState::Starting;
                self.cached_service_snap.error_message = None;
                self.last_status_read = now + 0.55;
            }
            return;
        }
        if self.engine.is_running() {
            self.engine.stop();
        } else {
            self.start_engine_with_saved_port();
        }
    }

    fn restart_engine(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if self.service_running() {
            self.sync_port_from_text();
            let _ = self.config.save_to(&AppConfig::shared_path());
            self.send_service_cmd(&ServiceIpcCmd::Restart);
            self.cached_service_snap.run_state = RunState::Starting;
            self.cached_service_snap.error_message = None;
            self.last_status_read = now + 0.7;
            self.restarting_until = Some(now + 0.7);
            self.save_toast = Some(("Restarting...".to_string(), now + 1.5));
            return;
        }
        self.engine.stop();
        self.restarting_until = Some(now + 0.7);
        self.save_toast = Some(("Restarting...".to_string(), now + 1.5));
    }

    fn start_engine_with_saved_port(&mut self) {
        self.sync_port_from_text();
        let _ = self.config.save_to(&self.active_config_path());
        if self.service_running() {
            return;
        }
        self.engine.start(self.config.clone());
    }

    pub(crate) fn compact_size_for_role(role: AppRole) -> Vec2 {
        match role {
            AppRole::Server => Vec2::new(476.0, 594.0),
            AppRole::Client => Vec2::new(476.0, 480.0),
        }
    }

    fn set_window_mode(&mut self, ctx: &egui::Context, mode: WindowMode) {
        self.window_mode = mode;
        match mode {
            WindowMode::Compact => {
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(Vec2::new(440.0, 410.0)));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                    Self::compact_size_for_role(self.config.role),
                ));
            }
            WindowMode::Full => {
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(Vec2::new(920.0, 620.0)));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(1180.0, 760.0)));
            }
        }
    }

    fn apply_language_config(&mut self, ctx: &egui::Context, label: &str) {
        if let Err(err) = self.config.save_to(&self.active_config_path()) {
            self.save_toast = Some((format!("Save failed: {err}"), ctx.input(|i| i.time) + 3.0));
            return;
        }
        if !self.service_running() {
            self.engine.send_command(EngineCommand::UpdateLanguageConfig {
                mode: self.config.language_sync_mode,
                detect_alt_shift_chord: self.config.detect_alt_shift_chord,
                sync_os_layout_changes: self.config.sync_os_layout_changes,
                sync_server_when_on_client: self.config.sync_server_when_on_client,
                fallback_hotkey_pulse: self.config.fallback_hotkey_pulse,
            });
        }
        self.save_toast = Some((label.to_string(), ctx.input(|i| i.time) + 2.4));
    }

    fn send_layout_update(&self) {
        let _ = self.config.save_to(&self.active_config_path());
        if !self.service_running() {
            self.engine
                .send_command(EngineCommand::UpdateLayout(self.config.layout.clone()));
        }
    }
}

impl eframe::App for DeskflowApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = ctx.input(|i| i.time);

        // Handle System Tray events (works even while window is hidden)
        while let Ok(ev) = self.tray.rx.try_recv() {
            match ev {
                TrayEvent::Show => {
                    self.hidden = false;
                    self.set_window_mode(ctx, WindowMode::Compact);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::ToggleEngine => {
                    let cur = if self.service_running() {
                        self.cached_service_snap.clone()
                    } else {
                        self.engine.snapshot()
                    };
                    self.toggle_engine(ctx, &cur);
                }
                TrayEvent::CycleLanguage => {
                    if self.service_running() {
                        self.send_service_cmd(&ServiceIpcCmd::CycleLanguage);
                    } else if self.engine.is_running() {
                        self.engine.send_command(EngineCommand::CycleLanguage);
                    }
                }
                TrayEvent::Quit => {
                    self.allow_quit = true;
                    self.engine.stop();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        // Intercept window close (X) to minimize to System Tray just like Deskflow
        if ctx.input(|i| i.viewport().close_requested())
            && self.config.minimize_to_tray
            && !self.allow_quit
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden = true;
        }

        // When the silent installer finishes launching, exit cleanly so files can be replaced.
        let should_exit_for_update = self
            .update_state
            .lock()
            .map(|st| matches!(*st, UpdateUiState::ReadyToRestartForInstall))
            .unwrap_or(false);
        if should_exit_for_update {
            self.allow_quit = true;
            self.engine.stop();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if now - self.last_service_poll >= 3.0 {
            self.last_service_poll = now;
            let prev = self.service_status;
            self.service_status = service_ctl::query_service_status();
            if prev != ServiceStatus::Running && self.service_status == ServiceStatus::Running {
                // Ensure the in-process engine releases the port if the background service came online
                if self.engine.is_running() {
                    self.engine.stop();
                }
                self.last_status_read = 0.0;
            }
        }

        // Complete visual restart transition after brief pause
        if let Some(until) = self.restarting_until {
            if now >= until {
                self.restarting_until = None;
                if !self.service_running() {
                    self.start_engine_with_saved_port();
                }
                self.save_toast = Some(("Restarted".to_string(), now + 2.2));
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(40));
            }
        }

        if self.hidden || ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
            // The sharing engine runs separately. Hidden UI needs only tray,
            // update-completion and service-state handling, with no rendering.
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
            return;
        }

        let pulse_phase = (now * 0.75).fract() as f32;
        let snap = if self.service_running() {
            if now >= self.last_status_read {
                self.last_status_read = now + 0.35;
                if let Some(live) = read_service_snapshot() {
                    self.cached_service_snap = live;
                }
            }
            self.cached_service_snap.clone()
        } else {
            self.engine.snapshot()
        };

        // Automatically replace the offline "CLIENT-PC" placeholder in the visual topology
        // with the real connected client name so edge arrangement matches what the user sees.
        if self.config.role == AppRole::Server {
            let mut layout_changed = false;
            for peer in &snap.peers {
                let already_exists = self.config.layout.nodes.iter().any(|n| n.name == peer.name);
                if !already_exists {
                    self.config
                        .layout
                        .ensure_client(&peer.name, peer.width, peer.height);
                    layout_changed = true;
                }
            }
            if layout_changed {
                self.send_layout_update();
            }
        }

        let is_updating = self
            .update_state
            .lock()
            .map(|st| matches!(*st, UpdateUiState::Checking | UpdateUiState::Installing))
            .unwrap_or(false);
        if self.service_running()
            || self.engine.is_running()
            || snap.run_state.is_active()
            || self.restarting_until.is_some()
            || is_updating
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(
                if self.restarting_until.is_some() || is_updating {
                    100
                } else {
                    250
                },
            ));
        }

        // Expire toast notification
        if let Some((_, expires)) = &self.save_toast {
            if now >= *expires {
                self.save_toast = None;
            }
        }

        if self.window_mode == WindowMode::Compact {
            self.render_compact(ctx, &snap, pulse_phase);
            return;
        }

        // Sleek left sidebar
        egui::SidePanel::left("sidebar")
            .exact_width(228.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(Palette::BG_SIDEBAR)
                    .inner_margin(Margin::symmetric(14, 16))
                    .stroke(Stroke::new(1.0, Palette::BORDER_SOFT)),
            )
            .show(ctx, |ui| {
                self.render_sidebar(ui, &snap, pulse_phase);
            });

        // Main workspace canvas
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Palette::BG_BASE)
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ctx, |ui| {
                self.render_header(ui, &snap, pulse_phase);
                ui.add_space(16.0);

                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        NavTab::Overview => self.render_overview(ui, &snap, pulse_phase),
                        NavTab::Screens => self.render_screens(ui, &snap, pulse_phase),
                        NavTab::Language => self.render_language(ui, &snap),
                        NavTab::Settings => self.render_settings(ui, ctx),
                        NavTab::Logs => self.render_logs(ui, &snap),
                    });
            });
    }
}

impl DeskflowApp {
    fn render_compact(&mut self, ctx: &egui::Context, snap: &EngineSnapshot, pulse_phase: f32)
        -> egui::scroll_area::ScrollAreaOutput<()>
    {
        let running = self.is_active_running(snap);
        let restarting = self.restarting_until.is_some();

        let (state_label, state_color, is_pulsing) =
            connection_status(snap, restarting, self.config.language_only);

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Palette::BG_BASE)
                    .inner_margin(Margin::symmetric(18, 16)),
            )
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Top brand & live status header
                        ui.horizontal(|ui| {
                            draw_logo(ui, 30.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Deskflow RS")
                                        .size(16.0)
                                        .strong()
                                        .color(Palette::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                                        .size(10.5)
                                        .color(Palette::TEXT_MUTED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    status_pill(
                                        ui,
                                        state_label,
                                        state_color,
                                        if is_pulsing { pulse_phase } else { -1.0 },
                                    );
                                },
                            );
                        });

                        ui.add_space(12.0);

                        // Error banner (compact)
                        if let Some(err) = &snap.error_message {
                            card_accent(ui, Palette::ROSE, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(err).size(11.5).strong().color(Palette::ROSE),
                                );
                            });
                            ui.add_space(10.0);
                        }

                        // Compact connection card
                        card(ui, |ui| {
                            ui.set_width(ui.available_width());

                            // Role switch row
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("MODE")
                                        .size(10.5)
                                        .strong()
                                        .color(Palette::TEXT_MUTED),
                                );
                                ui.add_space(6.0);
                                ui.add_enabled_ui(!running, |ui| {
                                    for (role, label, accent) in [
                                        (AppRole::Server, "Server", Palette::VIOLET),
                                        (AppRole::Client, "Client", Palette::CYAN),
                                    ] {
                                        let active = self.config.role == role;
                                        let resp = Frame::new()
                                            .fill(if active {
                                                egui::Color32::from_rgba_unmultiplied(
                                                    accent.r(),
                                                    accent.g(),
                                                    accent.b(),
                                                    44,
                                                )
                                            } else {
                                                Palette::BG_CARD_ALT
                                            })
                                            .corner_radius(CornerRadius::same(8))
                                            .stroke(Stroke::new(
                                                if active { 1.3 } else { 1.0 },
                                                if active { accent } else { Palette::BORDER },
                                            ))
                                            .inner_margin(Margin::symmetric(14, 6))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(label)
                                                        .size(12.0)
                                                        .strong()
                                                        .color(if active {
                                                            Palette::TEXT_PRIMARY
                                                        } else {
                                                            Palette::TEXT_SECONDARY
                                                        }),
                                                );
                                            })
                                            .response
                                            .interact(egui::Sense::click());
                                        if resp.clicked() {
                                            self.config.role = role;
                                            let _ = self.config.save_to(&self.active_config_path());
                                            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                                                Self::compact_size_for_role(role),
                                            ));
                                        }
                                    }
                                });
                            });

                            ui.add_space(12.0);

                            // Screen Name
                            let inner_w = ui.available_width();
                            ui.label(
                                RichText::new("Screen Name")
                                    .size(11.5)
                                    .strong()
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            ui.add_space(3.0);
                            centered_input(ui, &mut self.config.screen_name, inner_w);

                            ui.add_space(10.0);

                            // IP / Hostname + Port row
                            let port_w = 96.0;
                            let ip_w = (inner_w - port_w - 10.0).max(120.0);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    let ip_label = if self.config.role == AppRole::Server {
                                        "Listen Address"
                                    } else {
                                        "Server IP / Hostname"
                                    };
                                    ui.label(
                                        RichText::new(ip_label)
                                            .size(11.5)
                                            .strong()
                                            .color(Palette::TEXT_SECONDARY),
                                    );
                                    ui.add_space(3.0);
                                    if self.config.role == AppRole::Server {
                                        centered_input(ui, &mut self.config.bind_addr, ip_w);
                                    } else {
                                        centered_input(ui, &mut self.config.server_addr, ip_w);
                                    }
                                });
                                ui.add_space(10.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new("Port")
                                            .size(11.5)
                                            .strong()
                                            .color(Palette::TEXT_SECONDARY),
                                    );
                                    ui.add_space(3.0);
                                    centered_input(ui, &mut self.port_text, port_w);
                                });
                            });

                            // Compact endpoint strip (consistent style on BOTH Server and Client)
                            let endpoint_row = if self.config.role == AppRole::Server {
                                self.local_ips.first().cloned().map(|ip| {
                                    (
                                        "LAN IP:",
                                        format!("{}:{}", ip, self.config.port),
                                        ip,
                                        Palette::CYAN,
                                    )
                                })
                            } else {
                                let target = self.config.server_addr.trim().to_string();
                                if target.is_empty() {
                                    None
                                } else {
                                    Some((
                                        "Target:",
                                        format!("{}:{}", target, self.config.port),
                                        target,
                                        Palette::VIOLET,
                                    ))
                                }
                            };
                            if let Some((label, endpoint, copy_val, accent)) = endpoint_row {
                                ui.add_space(10.0);
                                Frame::new()
                                    .fill(Palette::BG_INPUT)
                                    .corner_radius(CornerRadius::same(8))
                                    .stroke(Stroke::new(1.0, Palette::BORDER_SOFT))
                                    .inner_margin(Margin::symmetric(10, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(label)
                                                    .size(11.5)
                                                    .color(Palette::TEXT_MUTED),
                                            );
                                            ui.label(
                                                RichText::new(endpoint)
                                                    .size(11.5)
                                                    .strong()
                                                    .monospace()
                                                    .color(accent),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ghost_button(ui, "Copy").clicked() {
                                                        ui.ctx().copy_text(copy_val.clone());
                                                        self.save_toast = Some((
                                                            format!("Copied {}", copy_val),
                                                            ui.ctx().input(|i| i.time) + 2.2,
                                                        ));
                                                    }
                                                },
                                            );
                                        });
                                    });
                            }

                            ui.add_space(10.0);

                            if self.config.role == AppRole::Server {
                                ui.horizontal(|ui| {
                                    let mut enabled = !self.config.language_only;
                                    if toggle_switch(ui, &mut enabled).changed() {
                                        self.set_input_sharing(enabled, ctx);
                                    }
                                    ui.label(RichText::new("Share mouse & keyboard")
                                        .size(12.0).color(Palette::TEXT_PRIMARY));
                                    if self.config.language_only {
                                        compact_badge(ui, "Language only", Palette::AMBER);
                                    }
                                });
                                ui.add_space(8.0);
                            }

                            // Live peers / RTT / active language summary strip
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{} peer(s)", snap.peers.len()))
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                if let Some(rtt) = snap.peers.iter().filter_map(|p| p.rtt_ms).next()
                                {
                                    ui.label(
                                        RichText::new(format!("· {} ms", rtt))
                                            .size(11.5)
                                            .color(Palette::EMERALD),
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        compact_badge(
                                            ui,
                                            layout_short_code(snap.local_active_lang),
                                            Palette::CYAN,
                                        );
                                        ui.label(
                                            RichText::new("Lang:")
                                                .size(11.0)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                    },
                                );
                            });
                        });

                        ui.add_space(12.0);

                        // Primary action buttons
                        ui.horizontal(|ui| {
                            if restarting {
                                status_pill(ui, "RESTARTING...", Palette::AMBER, pulse_phase);
                            } else {
                                let (btn_label, btn_color) = if running {
                                    (
                                        match self.config.role {
                                            AppRole::Server => "Stop Server",
                                            AppRole::Client => "Disconnect",
                                        },
                                        Palette::ROSE,
                                    )
                                } else {
                                    (
                                        match self.config.role {
                                            AppRole::Server => "Start Server",
                                            AppRole::Client => "Connect",
                                        },
                                        Palette::CYAN,
                                    )
                                };
                                if primary_button(ui, btn_label, btn_color, Vec2::new(136.0, 38.0))
                                    .clicked()
                                {
                                    self.toggle_engine(ctx, snap);
                                }
                                if secondary_button(ui, "Restart", Palette::CYAN, Vec2::new(92.0, 38.0))
                                    .clicked()
                                {
                                    self.restart_engine(ctx);
                                }
                                if running && self.config.role == AppRole::Server {
                                    let (pause_lbl, pause_accent) = if snap.is_paused {
                                        ("Resume", Palette::EMERALD)
                                    } else {
                                        ("Pause", Palette::AMBER)
                                    };
                                    if secondary_button(
                                        ui,
                                        pause_lbl,
                                        pause_accent,
                                        Vec2::new(86.0, 38.0),
                                    )
                                    .clicked()
                                    {
                                        if self.service_running() {
                                            self.send_service_cmd(&ServiceIpcCmd::TogglePause);
                                        } else {
                                            self.engine.send_command(EngineCommand::TogglePause);
                                        }
                                    }
                                }
                            }
                        });

                        ui.add_space(12.0);

                        // Footer: toast + open full main window
                        ui.horizontal(|ui| {
                            if let Some((msg, _)) = &self.save_toast {
                                status_pill(ui, msg, Palette::EMERALD, -1.0);
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if secondary_button(
                                        ui,
                                        "Open Main Window",
                                        Palette::VIOLET,
                                        Vec2::new(150.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        self.set_window_mode(ctx, WindowMode::Full);
                                    }
                                },
                            );
                        });
                    })
            }).inner
    }

    fn render_sidebar(&mut self, ui: &mut Ui, snap: &EngineSnapshot, pulse_phase: f32) {
        // Brand mark
        ui.horizontal(|ui| {
            draw_logo(ui, 36.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Deskflow RS")
                        .size(16.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                        .size(11.0)
                        .color(Palette::TEXT_MUTED),
                );
            });
        });

        ui.add_space(18.0);

        // Live status mini-card
        let (state_label, state_color, is_pulsing) =
            connection_status(snap, self.restarting_until.is_some(), self.config.language_only);
        Frame::new()
            .fill(Palette::BG_CARD)
            .corner_radius(CornerRadius::same(12))
            .stroke(Stroke::new(1.0, Palette::BORDER))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                status_pill(
                    ui,
                    state_label,
                    state_color,
                    if is_pulsing { pulse_phase } else { -1.0 },
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Role:").size(11.5).color(Palette::TEXT_MUTED));
                    ui.label(
                        RichText::new(match self.config.role {
                            AppRole::Server => "Server (Primary)",
                            AppRole::Client => "Client (Secondary)",
                        })
                        .size(11.5)
                        .strong()
                        .color(if self.config.role == AppRole::Server {
                            Palette::VIOLET
                        } else {
                            Palette::CYAN
                        }),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Peers:").size(11.5).color(Palette::TEXT_MUTED));
                    ui.label(
                        RichText::new(format!("{} online", snap.peers.len()))
                            .size(11.5)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                    );
                });
                if self.config.role == AppRole::Server {
                    if let Some(ip) = self.local_ips.first() {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("IP:").size(11.5).color(Palette::TEXT_MUTED));
                            ui.label(
                                RichText::new(ip)
                                    .size(11.5)
                                    .strong()
                                    .monospace()
                                    .color(Palette::CYAN),
                            );
                        });
                    }
                }
            });

        ui.add_space(18.0);
        ui.label(
            RichText::new("NAVIGATION")
                .size(10.0)
                .strong()
                .color(Palette::TEXT_MUTED),
        );
        ui.add_space(4.0);

        for nav in [
            NavTab::Overview,
            NavTab::Screens,
            NavTab::Language,
            NavTab::Settings,
            NavTab::Logs,
        ] {
            let selected = self.tab == nav;
            let fill = if selected {
                Palette::CYAN_DIM
            } else {
                egui::Color32::TRANSPARENT
            };
            let stroke = if selected {
                Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(34, 211, 238, 95),
                )
            } else {
                Stroke::NONE
            };
            let text_color = if selected {
                Palette::CYAN
            } else {
                Palette::TEXT_SECONDARY
            };

            let resp = Frame::new()
                .fill(fill)
                .corner_radius(CornerRadius::same(9))
                .stroke(stroke)
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        draw_nav_icon(ui, nav.icon_kind(), text_color);
                        ui.add_space(4.0);
                        ui.label(RichText::new(nav.label()).size(13.0).strong().color(text_color));
                    });
                })
                .response
                .interact(egui::Sense::click());

            if resp.clicked() {
                self.tab = nav;
            }
            ui.add_space(2.0);
        }

        // Bottom active language badge card
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            Frame::new()
                .fill(Palette::BG_CARD)
                .corner_radius(CornerRadius::same(12))
                .stroke(Stroke::new(1.0, Palette::BORDER))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        Frame::new()
                            .fill(Palette::CYAN_DIM)
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(8, 5))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(layout_short_code(snap.local_active_lang))
                                        .size(13.0)
                                        .strong()
                                        .color(Palette::CYAN),
                                );
                            });
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Active Language")
                                    .size(10.5)
                                    .color(Palette::TEXT_MUTED),
                            );
                            ui.label(
                                RichText::new(layout_display_name(snap.local_active_lang))
                                    .size(12.0)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                        });
                    });
                });

            if let Some((msg, _)) = &self.save_toast {
                ui.add_space(6.0);
                status_pill(ui, msg, Palette::EMERALD, -1.0);
            }

            ui.add_space(6.0);
            if ghost_button(ui, "Compact View").clicked() {
                let ctx = ui.ctx().clone();
                self.set_window_mode(&ctx, WindowMode::Compact);
            }
        });
    }

    fn render_header(&mut self, ui: &mut Ui, snap: &EngineSnapshot, _pulse_phase: f32) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(self.tab.label())
                        .size(24.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                let subtitle = match self.tab {
                    NavTab::Overview => "Monitor sharing, live status & one-click controls",
                    NavTab::Screens => "Drag monitors to align cursor edge transitions",
                    NavTab::Language => "Bidirectional Alt+Shift sync across Server & Client",
                    NavTab::Settings => "Network, clipboard, edge switching & safety hotkeys",
                    NavTab::Logs => "Real-time diagnostics and language sync activity",
                };
                ui.label(RichText::new(subtitle).size(12.5).color(Palette::TEXT_SECONDARY));
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let running = self.is_active_running(snap);
                let restarting = self.restarting_until.is_some();

                if restarting {
                    status_pill(ui, "RESTARTING", Palette::AMBER, _pulse_phase);
                } else {
                    let (btn_label, btn_color) = if running {
                        (
                            match self.config.role {
                                AppRole::Server => "Stop Server",
                                AppRole::Client => "Disconnect",
                            },
                            Palette::ROSE,
                        )
                    } else {
                        (
                            match self.config.role {
                                AppRole::Server => "Start Server",
                                AppRole::Client => "Connect",
                            },
                            Palette::CYAN,
                        )
                    };

                    if primary_button(ui, btn_label, btn_color, Vec2::new(132.0, 38.0)).clicked() {
                        self.toggle_engine(ui.ctx(), snap);
                    }

                    if running {
                        if secondary_button(ui, "Restart", Palette::CYAN, Vec2::new(88.0, 38.0))
                            .clicked()
                        {
                            self.restart_engine(ui.ctx());
                        }

                        if self.config.role == AppRole::Server {
                            let (pause_lbl, pause_accent) = if snap.is_paused {
                                ("Resume", Palette::EMERALD)
                            } else {
                                ("Pause", Palette::AMBER)
                            };
                            if secondary_button(ui, pause_lbl, pause_accent, Vec2::new(84.0, 38.0))
                                .clicked()
                            {
                                if self.service_running() {
                                    self.send_service_cmd(&ServiceIpcCmd::TogglePause);
                                } else {
                                    self.engine.send_command(EngineCommand::TogglePause);
                                }
                            }

                            if snap.is_paused {
                                status_pill(ui, "PAUSED", Palette::AMBER, -1.0);
                            } else if !snap.active_screen.is_empty()
                                && snap.active_screen != self.config.screen_name
                            {
                                if secondary_button(
                                    ui,
                                    "Home",
                                    Palette::VIOLET,
                                    Vec2::new(72.0, 38.0),
                                )
                                .clicked()
                                {
                                    if self.service_running() {
                                        self.send_service_cmd(&ServiceIpcCmd::ReturnToServer);
                                    } else {
                                        self.engine.send_command(EngineCommand::ReturnToServer);
                                    }
                                }
                            }
                        }
                    }
                }
            });
        });
    }

    fn render_overview(&mut self, ui: &mut Ui, snap: &EngineSnapshot, pulse_phase: f32) {
        // Error banner if present
        if let Some(err) = &snap.error_message {
            card_accent(ui, Palette::ROSE, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("!").size(16.0).strong().color(Palette::ROSE));
                    ui.label(RichText::new(err).color(Palette::ROSE).strong());
                });
            });
            ui.add_space(12.0);
        }

        // Connection Setup Hero Card
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("MODE")
                        .size(11.0)
                        .strong()
                        .color(Palette::TEXT_MUTED),
                );
                ui.add_space(6.0);
                let running = self.is_active_running(snap);
                ui.add_enabled_ui(!running, |ui| {
                    for (role, label, accent) in [
                        (AppRole::Server, "Server (Share Mouse/KB)", Palette::VIOLET),
                        (AppRole::Client, "Client (Receive Control)", Palette::CYAN),
                    ] {
                        let active = self.config.role == role;
                        let resp = Frame::new()
                            .fill(if active {
                                egui::Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    44,
                                )
                            } else {
                                Palette::BG_CARD_ALT
                            })
                            .corner_radius(CornerRadius::same(9))
                            .stroke(Stroke::new(
                                if active { 1.4 } else { 1.0 },
                                if active { accent } else { Palette::BORDER },
                            ))
                            .inner_margin(Margin::symmetric(14, 7))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(label).size(12.5).strong().color(if active {
                                        Palette::TEXT_PRIMARY
                                    } else {
                                        Palette::TEXT_SECONDARY
                                    }),
                                );
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() {
                            self.config.role = role;
                        }
                    }
                });
            });

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Screen Name")
                            .size(12.0)
                            .strong()
                            .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add_space(4.0);
                    centered_input(ui, &mut self.config.screen_name, 240.0);
                });

                ui.add_space(14.0);

                if self.config.role == AppRole::Server {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Listen Address")
                                .size(12.0)
                                .strong()
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        centered_input(ui, &mut self.config.bind_addr, 220.0);
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Server IP / Hostname")
                                .size(12.0)
                                .strong()
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        centered_input(ui, &mut self.config.server_addr, 220.0);
                    });
                }

                ui.add_space(14.0);

                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Port")
                            .size(12.0)
                            .strong()
                            .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add_space(4.0);
                    centered_input(ui, &mut self.port_text, 110.0);
                });
            });

            if self.config.role == AppRole::Server && !self.local_ips.is_empty() {
                ui.add_space(14.0);
                Frame::new()
                    .fill(Palette::BG_INPUT)
                    .corner_radius(CornerRadius::same(10))
                    .stroke(Stroke::new(1.0, Palette::BORDER_SOFT))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Server LAN IP:")
                                    .size(12.0)
                                    .strong()
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            ui.add_space(4.0);
                            for ip in &self.local_ips {
                                let endpoint = format!("{}:{}", ip, self.config.port);
                                Frame::new()
                                    .fill(Palette::CYAN_DIM)
                                    .corner_radius(CornerRadius::same(7))
                                    .stroke(Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgba_unmultiplied(56, 224, 248, 100),
                                    ))
                                    .inner_margin(Margin::symmetric(10, 5))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(endpoint)
                                                .size(12.0)
                                                .strong()
                                                .monospace()
                                                .color(Palette::CYAN),
                                        );
                                    });
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ghost_button(ui, "Refresh").clicked() {
                                        self.local_ips = deskflow_rs_core::get_local_lan_ips();
                                    }
                                    if let Some(primary_ip) = self.local_ips.first().cloned() {
                                        if ghost_button(ui, "Copy IP").clicked() {
                                            ui.ctx().copy_text(primary_ip.clone());
                                            self.save_toast = Some((
                                                format!("Copied {}", primary_ip),
                                                ui.ctx().input(|i| i.time) + 2.2,
                                            ));
                                        }
                                    }
                                },
                            );
                        });
                    });
            }
        });

        ui.add_space(14.0);

        // 3 KPI Metric Cards
        let avg_rtt = snap
            .peers
            .iter()
            .filter_map(|p| p.rtt_ms)
            .next()
            .map(|ms| format!("{} ms", ms))
            .unwrap_or_else(|| "—".to_string());

        ui.horizontal(|ui| {
            metric_card(ui, "LATENCY", &avg_rtt, "LAN keep-alive RTT", Palette::EMERALD);
            metric_card(
                ui,
                "INPUT SENT",
                &snap.packets_sent.to_string(),
                "Low-latency frames",
                Palette::VIOLET,
            );
            metric_card(
                ui,
                "CLIPBOARD",
                &snap.clipboard_syncs.to_string(),
                "Text, images & files",
                Palette::AMBER,
            );
        });

        ui.add_space(14.0);

        // Mini screen topology preview
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Screen Arrangement")
                        .size(14.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "Edit Layout").clicked() {
                        self.tab = NavTab::Screens;
                    }
                });
            });
            ui.add_space(10.0);
            if draw_topology_canvas(
                ui,
                &mut self.config.layout,
                snap,
                &self.config.screen_name,
                270.0,
                true,
                pulse_phase,
            ) {
                self.send_layout_update();
            }
        });
    }

    fn render_screens(&mut self, ui: &mut Ui, snap: &EngineSnapshot, pulse_phase: f32) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Interactive Monitor Canvas")
                        .size(15.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "Reset Pair").clicked() {
                        self.config.layout =
                            ScreenLayout::default_pair(&self.config.screen_name, "CLIENT-PC");
                        self.send_layout_update();
                    }
                    if ghost_button(ui, "Swap Left / Right").clicked() {
                        for node in &mut self.config.layout.nodes {
                            node.grid_x = 1.0 - node.grid_x;
                        }
                        self.send_layout_update();
                    }
                });
            });
            ui.add_space(10.0);

            if draw_topology_canvas(
                ui,
                &mut self.config.layout,
                snap,
                &self.config.screen_name,
                340.0,
                true,
                pulse_phase,
            ) {
                self.send_layout_update();
            }
        });

        ui.add_space(14.0);

        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Connected Peers")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            if snap.peers.is_empty() {
                ui.label(
                    RichText::new(
                        "No remote peers connected yet. Start the Server on your primary PC and connect from the Client PC.",
                    )
                    .size(12.5)
                    .color(Palette::TEXT_MUTED),
                );
            } else {
                for peer in &snap.peers {
                    Frame::new()
                        .fill(Palette::BG_CARD_ALT)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0, Palette::BORDER))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                status_pill(ui, "ONLINE", Palette::EMERALD, -1.0);
                                ui.label(
                                    RichText::new(&peer.name)
                                        .size(13.5)
                                        .strong()
                                        .color(Palette::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(&peer.addr)
                                        .size(12.0)
                                        .color(Palette::TEXT_MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        compact_badge(
                                            ui,
                                            layout_short_code(peer.active_lang),
                                            Palette::CYAN,
                                        );
                                        if let Some(rtt) = peer.rtt_ms {
                                            ui.label(
                                                RichText::new(format!("{} ms", rtt))
                                                    .size(12.0)
                                                    .color(Palette::EMERALD),
                                            );
                                        }
                                        ui.label(
                                            RichText::new(format!(
                                                "{}×{}",
                                                peer.width, peer.height
                                            ))
                                            .size(12.0)
                                            .color(Palette::TEXT_SECONDARY),
                                        );
                                    },
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
            }
        });
    }

    fn render_language(&mut self, ui: &mut Ui, snap: &EngineSnapshot) {
        // Mode selector cards
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Sync Direction Mode")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            for mode in [
                LanguageSyncMode::Bidirectional,
                LanguageSyncMode::ServerToClient,
                LanguageSyncMode::ClientToServer,
                LanguageSyncMode::Disabled,
            ] {
                let selected = self.config.language_sync_mode == mode;
                let border = if selected {
                    Palette::CYAN
                } else {
                    Palette::BORDER
                };
                let resp = Frame::new()
                    .fill(if selected {
                        Palette::CYAN_DIM
                    } else {
                        Palette::BG_CARD_ALT
                    })
                    .corner_radius(CornerRadius::same(10))
                    .stroke(Stroke::new(if selected { 1.4 } else { 1.0 }, border))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot_r, _) =
                                ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                            if selected {
                                ui.painter()
                                    .circle_filled(dot_r.center(), 5.0, Palette::CYAN);
                            } else {
                                ui.painter().circle_stroke(
                                    dot_r.center(),
                                    5.0,
                                    Stroke::new(1.5, Palette::TEXT_MUTED),
                                );
                            }
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(mode.label())
                                        .size(13.0)
                                        .strong()
                                        .color(Palette::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(mode.description())
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click());
                if resp.clicked() {
                    self.config.language_sync_mode = mode;
                    let ctx = ui.ctx().clone();
                    self.apply_language_config(&ctx, &format!("Language sync: {}", mode.label()));
                }
                ui.add_space(6.0);
            }
        });

        ui.add_space(14.0);

        // Fine-grained toggles
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Detection & Reliability Options")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(8.0);

            if setting_toggle_row_changed(
                ui,
                "Instant Alt+Shift hook detection",
                "Catch Alt+Shift chord releases immediately on both Server and Client keyboards.",
                &mut self.config.detect_alt_shift_chord,
            ) {
                let ctx = ui.ctx().clone();
                self.apply_language_config(&ctx, "Language options updated");
            }
            if setting_toggle_row_changed(
                ui,
                "Also sync taskbar / Win+Space switches",
                "Sync verified foreground layout changes, including taskbar and Win+Space.",
                &mut self.config.sync_os_layout_changes,
            ) {
                let ctx = ui.ctx().clone();
                self.apply_language_config(&ctx, "Language options updated");
            }
            if setting_toggle_row_changed(
                ui,
                "Sync server layout when cursor is on client",
                "Apply layout changes from the active client to the server in bidirectional mode.",
                &mut self.config.sync_server_when_on_client,
            ) {
                let ctx = ui.ctx().clone();
                self.apply_language_config(&ctx, "Language options updated");
            }
            if setting_toggle_row_changed(
                ui,
                "Fallback synthetic Alt+Shift pulse",
                "If an elevated or UWP app ignores WM_INPUTLANGCHANGEREQUEST, pulse Alt+Shift automatically.",
                &mut self.config.fallback_hotkey_pulse,
            ) {
                let ctx = ui.ctx().clone();
                self.apply_language_config(&ctx, "Language options updated");
            }
        });

        ui.add_space(14.0);

        // Installed layouts & quick test buttons
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Installed Windows Keyboard Layouts")
                        .size(14.5)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "Refresh").clicked() {
                        if self.service_running() {
                            if let Some(live) = read_service_snapshot() {
                                self.cached_service_snap = live;
                            }
                        } else {
                            self.engine.refresh_local_languages();
                        }
                    }
                    if ghost_button(ui, "Test Cycle Both PCs").clicked() {
                        if self.service_running() {
                            if snap.run_state.is_active() {
                                self.send_service_cmd(&ServiceIpcCmd::CycleLanguage);
                            } else if let Some(first) = snap
                                .local_languages
                                .iter()
                                .find(|l| l.lang_id != snap.local_active_lang)
                            {
                                self.send_service_cmd(&ServiceIpcCmd::SetLanguage(first.lang_id));
                            }
                        } else if self.engine.is_running() {
                            self.engine.send_command(EngineCommand::CycleLanguage);
                        } else if let Some(first) = snap
                            .local_languages
                            .iter()
                            .find(|l| l.lang_id != snap.local_active_lang)
                        {
                            self.engine.trigger_language_switch(first.lang_id);
                        }
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for lang in &snap.local_languages {
                    let active = (lang.lang_id & 0x03FF) == (snap.local_active_lang & 0x03FF);
                    let resp = Frame::new()
                        .fill(if active {
                            Palette::CYAN_DIM
                        } else {
                            Palette::BG_CARD_ALT
                        })
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(
                            1.0,
                            if active {
                                Palette::CYAN
                            } else {
                                Palette::BORDER
                            },
                        ))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&lang.short_code)
                                        .size(13.0)
                                        .strong()
                                        .color(Palette::CYAN),
                                );
                                ui.label(
                                    RichText::new(&lang.display_name)
                                        .size(12.5)
                                        .color(Palette::TEXT_PRIMARY),
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        if self.service_running() {
                            self.send_service_cmd(&ServiceIpcCmd::SetLanguage(lang.lang_id));
                        } else {
                            self.engine.trigger_language_switch(lang.lang_id);
                        }
                    }
                }
            });
        });

        ui.add_space(14.0);

        // Live sync timeline
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Recent Language Sync Events")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            if snap.language_history.is_empty() {
                ui.label(
                    RichText::new("Press Alt + Shift on either PC to see real-time sync events here.")
                        .size(12.0)
                        .color(Palette::TEXT_MUTED),
                );
            } else {
                for ev in snap.language_history.iter().rev().take(12) {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&ev.timestamp)
                                .size(11.5)
                                .monospace()
                                .color(Palette::TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new(format!("from {}", ev.source))
                                .size(12.0)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.label(RichText::new("->").color(Palette::CYAN));
                        compact_badge(
                            ui,
                            &ev.short_code,
                            if ev.applied_ok {
                                Palette::EMERALD
                            } else {
                                Palette::AMBER
                            },
                        );
                    });
                    ui.add_space(3.0);
                }
            }
        });
    }

    fn render_settings(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        card_accent(ui, Palette::VIOLET, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Startup & System Tray (Like Original Deskflow)")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(10.0);

            if setting_toggle_row_changed(
                ui,
                "Launch at Windows startup",
                "Registers Deskflow RS in HKCU\\...\\Run with --minimized (no admin required).",
                &mut self.config.launch_at_startup,
            ) {
                self.apply_startup_setting(ctx);
            }
            setting_toggle_row(
                ui,
                "Auto-start Server / Client on launch",
                "Immediately begin sharing or connecting as soon as Deskflow RS opens.",
                &mut self.config.auto_start_engine,
            );
            setting_toggle_row(
                ui,
                "Minimize to System Tray on close (X)",
                "Keep sharing and Alt+Shift sync running silently in the notification area.",
                &mut self.config.minimize_to_tray,
            );
            setting_toggle_row(
                ui,
                "Always start minimized in tray",
                "Hide the main window on every launch (double-click tray icon to open).",
                &mut self.config.start_minimized,
            );
        });

        ui.add_space(14.0);

        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("General & Connection")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(10.0);

            setting_toggle_row(
                ui,
                "Auto-reconnect (Client mode)",
                "Automatically retry connecting to the Server if the LAN drops.",
                &mut self.config.auto_reconnect,
            );
            if self.config.role == AppRole::Server {
                let mut enabled = !self.config.language_only;
                if setting_toggle_row_changed(
                    ui,
                    "Share mouse & keyboard",
                    "Turn off for language sync only. Clipboard sharing also pauses until you turn this back on.",
                    &mut enabled,
                ) {
                    self.set_input_sharing(enabled, ctx);
                }
            }
            ui.add_enabled_ui(self.config.role != AppRole::Server || !self.config.language_only, |ui| {
                setting_toggle_row(
                    ui,
                    "Share clipboard (text, images & videos/files)",
                    "Sync copied text, screenshots, images and files between computers.",
                    &mut self.config.clipboard_sync,
                );
            });

            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Client mouse speed")
                        .size(13.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Controls cursor sensitivity while moving the mouse on the client screen (updates live).")
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                );
                ui.add_space(5.0);
                let speed_resp = styled_slider(
                    ui,
                    &mut self.config.client_mouse_speed,
                    0.25,
                    3.0,
                    0.05,
                    |v| format!("{:.2}x", v),
                );
                if speed_resp.changed() && !self.service_running() {
                    self.engine
                        .send_command(EngineCommand::SetMouseSpeed(self.config.client_mouse_speed));
                }
                if speed_resp.drag_stopped() || speed_resp.clicked() {
                    let _ = self.config.save_to(&self.active_config_path());
                }
            });

            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Return cursor distance from edge")
                        .size(13.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Minimum return distance inside the server screen. Set to 1 px for Deskflow's standard edge behavior.")
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                );
                ui.add_space(5.0);
                let mut edge_f = self.config.edge_deadzone_px as f32;
                if styled_slider(ui, &mut edge_f, 1.0, 80.0, 1.0, |v| {
                    format!("{} px", v.round() as i32)
                })
                .changed()
                {
                    self.config.edge_deadzone_px = edge_f.round() as i32;
                }
            });

            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Reconnect interval")
                        .size(13.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.add_space(5.0);
                let mut rec_f = self.config.reconnect_interval_ms as f32;
                if styled_slider(ui, &mut rec_f, 500.0, 10000.0, 250.0, |v| {
                    format!("{} ms", v.round() as u64)
                })
                .changed()
                {
                    self.config.reconnect_interval_ms = rec_f.round() as u64;
                }
            });
        });

        ui.add_space(14.0);

        let update_snapshot = self
            .update_state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(UpdateUiState::Idle);
        let current_ver = env!("CARGO_PKG_VERSION");

        card_accent(ui, Palette::CYAN, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Software Updates")
                        .size(14.5)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    compact_badge(ui, &format!("v{}", current_ver), Palette::VIOLET);
                });
            });
            ui.add_space(8.0);

            setting_toggle_row(
                ui,
                "Automatically check for updates on launch",
                "Checks GitHub Releases in the background when Deskflow RS starts.",
                &mut self.config.auto_check_updates,
            );

            ui.add_space(4.0);
            ui.horizontal(|ui| match &update_snapshot {
                UpdateUiState::Idle => {
                    if secondary_button(
                        ui,
                        "Check for Updates",
                        Palette::CYAN,
                        Vec2::new(146.0, 34.0),
                    )
                    .clicked()
                    {
                        self.start_update_check(Some(ctx.clone()));
                    }
                }
                UpdateUiState::Checking => {
                    status_pill(ui, "Checking...", Palette::AMBER, 0.5);
                }
                UpdateUiState::UpToDate(latest) => {
                    status_pill(ui, &format!("Up to date (v{})", latest), Palette::EMERALD, -1.0);
                    if secondary_button(ui, "Check Again", Palette::CYAN, Vec2::new(112.0, 32.0))
                        .clicked()
                    {
                        self.start_update_check(Some(ctx.clone()));
                    }
                }
                UpdateUiState::Available(info) => {
                    status_pill(
                        ui,
                        &format!("v{} available", info.version),
                        Palette::EMERALD,
                        0.4,
                    );
                    if primary_button(
                        ui,
                        &format!("Download & Install v{}", info.version),
                        Palette::EMERALD,
                        Vec2::new(210.0, 34.0),
                    )
                    .clicked()
                    {
                        self.start_update_install(info.clone(), ctx.clone());
                    }
                }
                UpdateUiState::Installing => {
                    status_pill(ui, "Downloading & Installing...", Palette::CYAN, 0.5);
                }
                UpdateUiState::ReadyToRestartForInstall => {
                    status_pill(ui, "Launching installer...", Palette::EMERALD, 0.5);
                }
                UpdateUiState::Error(err) => {
                    status_pill(ui, "Check failed", Palette::ROSE, -1.0);
                    if secondary_button(ui, "Retry", Palette::CYAN, Vec2::new(82.0, 32.0)).clicked()
                    {
                        self.start_update_check(Some(ctx.clone()));
                    }
                    ui.label(RichText::new(err).size(11.0).color(Palette::TEXT_MUTED));
                }
            });

            if let UpdateUiState::Available(info) = &update_snapshot {
                if !info.notes.trim().is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&info.notes)
                            .size(11.5)
                            .color(Palette::TEXT_SECONDARY),
                    );
                }
            }
        });

        ui.add_space(14.0);

        ui.horizontal(|ui| {
            if primary_button(ui, "Save Settings", Palette::CYAN, Vec2::new(140.0, 36.0)).clicked()
            {
                self.save_config(ctx);
            }
            if ghost_button(ui, "Reset to Defaults").clicked() {
                let keep_role = self.config.role;
                let keep_screen_name = self.config.screen_name.clone();
                let keep_bind_addr = self.config.bind_addr.clone();
                let keep_server_addr = self.config.server_addr.clone();
                let keep_port = self.config.port;
                let keep_layout = self.config.layout.clone();

                self.config = AppConfig::default();
                self.config.role = keep_role;
                self.config.screen_name = keep_screen_name;
                self.config.bind_addr = keep_bind_addr;
                self.config.server_addr = keep_server_addr;
                self.config.port = keep_port;
                self.config.layout = keep_layout;
                self.port_text = self.config.port.to_string();

                let _ = self.config.save_to(&self.active_config_path());
                if !self.service_running() {
                    self.engine
                        .send_command(EngineCommand::SetMouseSpeed(self.config.client_mouse_speed));
                }
                self.save_toast = Some((
                    "Defaults restored (role & connection kept)".to_string(),
                    ctx.input(|i| i.time) + 2.5,
                ));
            }
        });
    }

    fn render_logs(&mut self, ui: &mut Ui, snap: &EngineSnapshot) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                for (filter, label) in [
                    (LogFilter::All, "All"),
                    (LogFilter::Info, "Info"),
                    (LogFilter::Warn, "Warn"),
                    (LogFilter::Error, "Error"),
                ] {
                    let selected = self.log_filter == filter;
                    let clicked = if selected {
                        secondary_button(ui, label, Palette::CYAN, Vec2::new(56.0, 29.0)).clicked()
                    } else {
                        ghost_button(ui, label).clicked()
                    };
                    if clicked {
                        self.log_filter = filter;
                    }
                }
                ui.add_space(8.0);
                styled_input_with_hint(ui, &mut self.log_search, 210.0, "Filter logs...", 12.5, 6);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "Clear").clicked() {
                        if self.service_running() {
                            self.send_service_cmd(&ServiceIpcCmd::ClearLogs);
                            self.cached_service_snap.logs.clear();
                        } else {
                            self.engine.clear_logs();
                        }
                    }
                    ui.horizontal(|ui| {
                        toggle_switch(ui, &mut self.auto_scroll_logs);
                        ui.label(
                            RichText::new("Auto-scroll")
                                .size(12.0)
                                .color(Palette::TEXT_SECONDARY),
                        );
                    });
                });
            });
        });

        ui.add_space(10.0);

        Frame::new()
            .fill(Palette::BG_INPUT)
            .corner_radius(CornerRadius::same(12))
            .stroke(Stroke::new(1.0, Palette::BORDER))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(420.0);
                ScrollArea::vertical()
                    .stick_to_bottom(self.auto_scroll_logs)
                    .show(ui, |ui| {
                        let needle = self.log_search.to_lowercase();
                        for entry in &snap.logs {
                            let match_level = match self.log_filter {
                                LogFilter::All => true,
                                LogFilter::Info => {
                                    matches!(entry.level, LogLevel::Info | LogLevel::Success)
                                }
                                LogFilter::Warn => entry.level == LogLevel::Warn,
                                LogFilter::Error => entry.level == LogLevel::Error,
                            };
                            if !match_level {
                                continue;
                            }
                            if !needle.is_empty() && !entry.message.to_lowercase().contains(&needle)
                            {
                                continue;
                            }
                            let (badge, color) = match entry.level {
                                LogLevel::Info => ("INFO", Palette::CYAN),
                                LogLevel::Success => (" OK ", Palette::EMERALD),
                                LogLevel::Warn => ("WARN", Palette::AMBER),
                                LogLevel::Error => ("ERR ", Palette::ROSE),
                            };
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&entry.timestamp)
                                        .monospace()
                                        .size(11.5)
                                        .color(Palette::TEXT_MUTED),
                                );
                                ui.label(
                                    RichText::new(format!("[{}]", badge))
                                        .monospace()
                                        .size(11.5)
                                        .strong()
                                        .color(color),
                                );
                                ui.label(
                                    RichText::new(&entry.message)
                                        .monospace()
                                        .size(11.5)
                                        .color(Palette::TEXT_PRIMARY),
                                );
                            });
                        }
                    });
            });
    }
}

fn read_service_snapshot() -> Option<EngineSnapshot> {
    let raw = std::fs::read_to_string(AppConfig::shared_status_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

fn centered_input(ui: &mut Ui, text: &mut String, width: f32) {
    let _ = styled_input(ui, text, width);
}

fn setting_toggle_row(ui: &mut Ui, title: &str, desc: &str, value: &mut bool) {
    let _ = setting_toggle_row_changed(ui, title, desc, value);
}

fn setting_toggle_row_changed(ui: &mut Ui, title: &str, desc: &str, value: &mut bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        if toggle_switch(ui, value).changed() {
            changed = true;
        }
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.label(
                RichText::new(title)
                    .size(13.0)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(desc)
                    .size(11.5)
                    .color(Palette::TEXT_SECONDARY),
            );
        });
    });
    ui.add_space(6.0);
    changed
}
