use deskflow_rs_core::{
    layout_display_name, layout_short_code, startup, EngineCommand, EngineHandle, EngineSnapshot,
    LogLevel, RunState,
};
use deskflow_rs_protocol::{AppConfig, AppRole, LanguageSyncMode, ScreenLayout};
use egui::{CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, TextEdit, Ui, Vec2};

use crate::theme::{
    card, card_accent, draw_logo, keycap, metric_card, primary_button, status_pill, toggle_switch,
    Palette,
};
use crate::topology_ui::draw_topology_canvas;
use crate::tray::{TrayEvent, TrayHandle};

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

    fn icon(self) -> &'static str {
        match self {
            Self::Overview => "◈",
            Self::Screens => "⊞",
            Self::Language => "⇄",
            Self::Settings => "⚙",
            Self::Logs => "≡",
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

pub struct DeskflowApp {
    config: AppConfig,
    engine: EngineHandle,
    tray: TrayHandle,
    allow_quit: bool,
    tab: NavTab,
    port_text: String,
    log_filter: LogFilter,
    log_search: String,
    auto_scroll_logs: bool,
    save_toast: Option<(String, f64)>,
}

impl DeskflowApp {
    pub fn new(mut config: AppConfig, tray: TrayHandle) -> Self {
        // Keep UI toggle synchronized with the real Windows Registry Run key
        config.launch_at_startup = startup::is_startup_enabled();
        let port_text = config.port.to_string();
        let mut engine = EngineHandle::new();

        // Automatically start Server or connect Client on launch, matching Deskflow
        if config.auto_start_engine {
            engine.start(config.clone());
        }

        Self {
            config,
            engine,
            tray,
            allow_quit: false,
            tab: NavTab::Overview,
            port_text,
            log_filter: LogFilter::All,
            log_search: String::new(),
            auto_scroll_logs: true,
            save_toast: None,
        }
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

    fn save_config(&mut self, ctx: &egui::Context) {
        if let Ok(p) = self.port_text.trim().parse::<u16>() {
            if p > 0 {
                self.config.port = p;
            }
        }
        let path = AppConfig::default_path();
        let msg = match self.config.save_to(&path) {
            Ok(()) => "Settings saved".to_string(),
            Err(e) => format!("Save failed: {}", e),
        };
        self.save_toast = Some((msg, ctx.input(|i| i.time) + 2.5));
    }

    fn toggle_engine(&mut self) {
        if self.engine.is_running() {
            self.engine.stop();
        } else {
            if let Ok(p) = self.port_text.trim().parse::<u16>() {
                if p > 0 {
                    self.config.port = p;
                }
            }
            let _ = self.config.save_to(&AppConfig::default_path());
            self.engine.start(self.config.clone());
        }
    }
}

impl eframe::App for DeskflowApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Handle System Tray events (works even while window is hidden)
        while let Ok(ev) = self.tray.rx.try_recv() {
            match ev {
                TrayEvent::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::ToggleEngine => {
                    self.toggle_engine();
                }
                TrayEvent::CycleLanguage => {
                    if self.engine.is_running() {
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
        }

        let now = ctx.input(|i| i.time);
        let pulse_phase = (now * 0.75).fract() as f32;
        let snap = self.engine.snapshot();

        if self.engine.is_running() || snap.run_state.is_active() {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }

        // Expire toast notification
        if let Some((_, expires)) = &self.save_toast {
            if now >= *expires {
                self.save_toast = None;
            }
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
                    RichText::new("v0.1 • Rust Edition")
                        .size(10.5)
                        .color(Palette::TEXT_MUTED),
                );
            });
        });

        ui.add_space(18.0);

        // Live status mini-card
        let state_color = match snap.run_state {
            RunState::Connected | RunState::Listening => Palette::EMERALD,
            RunState::Connecting | RunState::Reconnecting | RunState::Starting => Palette::AMBER,
            RunState::Error => Palette::ROSE,
            RunState::Stopped => Palette::TEXT_MUTED,
        };
        Frame::new()
            .fill(Palette::BG_CARD)
            .corner_radius(CornerRadius::same(12))
            .stroke(Stroke::new(1.0, Palette::BORDER))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                status_pill(
                    ui,
                    snap.run_state.label(),
                    state_color,
                    if snap.run_state.is_active() {
                        pulse_phase
                    } else {
                        -1.0
                    },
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
                        ui.label(RichText::new(nav.icon()).size(14.0).color(text_color));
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
                let running = self.engine.is_running();
                let (btn_label, btn_color) = if running {
                    (
                        match self.config.role {
                            AppRole::Server => "■  Stop Server",
                            AppRole::Client => "■  Disconnect",
                        },
                        Palette::ROSE,
                    )
                } else {
                    (
                        match self.config.role {
                            AppRole::Server => "▶  Start Server",
                            AppRole::Client => "▶  Connect",
                        },
                        Palette::CYAN,
                    )
                };

                if primary_button(ui, btn_label, btn_color, Vec2::new(148.0, 38.0)).clicked() {
                    self.toggle_engine();
                }

                if running && self.config.role == AppRole::Server {
                    if ui.button("Pause").clicked() {
                        self.engine.send_command(EngineCommand::TogglePause);
                    }
                    if snap.active_screen != self.config.screen_name {
                        if ui.button("Return Home").clicked() {
                            self.engine.send_command(EngineCommand::ReturnToServer);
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
                    ui.label(RichText::new("⚠").size(16.0).color(Palette::ROSE));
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
                let running = self.engine.is_running();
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
                                        accent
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

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Screen Name")
                            .size(11.5)
                            .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add(
                        TextEdit::singleline(&mut self.config.screen_name)
                            .desired_width(180.0),
                    );
                });

                ui.add_space(10.0);

                if self.config.role == AppRole::Server {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Listen Address")
                                .size(11.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            TextEdit::singleline(&mut self.config.bind_addr)
                                .desired_width(180.0),
                        );
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Server IP / Hostname")
                                .size(11.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            TextEdit::singleline(&mut self.config.server_addr)
                                .desired_width(180.0),
                        );
                    });
                }

                ui.add_space(10.0);

                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Port")
                            .size(11.5)
                            .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add(TextEdit::singleline(&mut self.port_text).desired_width(86.0));
                });

                ui.add_space(14.0);

                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Language Sync")
                            .size(11.5)
                            .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add_space(2.0);
                    let mode_color = match self.config.language_sync_mode {
                        LanguageSyncMode::Bidirectional => Palette::CYAN,
                        LanguageSyncMode::Disabled => Palette::TEXT_MUTED,
                        _ => Palette::AMBER,
                    };
                    status_pill(ui, self.config.language_sync_mode.label(), mode_color, -1.0);
                });
            });
        });

        ui.add_space(14.0);

        // 4 KPI Metric Cards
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
                "LANG SYNCS",
                &snap.language_syncs.to_string(),
                "Alt+Shift / OS switches",
                Palette::CYAN,
            );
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
                "UTF-8 text syncs",
                Palette::AMBER,
            );
        });

        ui.add_space(14.0);

        // Bidirectional Alt+Shift Quick Control Strip
        card_accent(ui, Palette::CYAN, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                keycap(ui, "Alt", Palette::CYAN);
                ui.label(RichText::new("+").size(16.0).strong().color(Palette::TEXT_MUTED));
                keycap(ui, "Shift", Palette::VIOLET);
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Bidirectional Language Sync")
                            .size(14.5)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(
                            "Press Alt + Shift on either Server or Client to switch BOTH PCs to the exact same language.",
                        )
                        .size(12.0)
                        .color(Palette::TEXT_SECONDARY),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for lang in &snap.local_languages {
                        let is_active = (lang.lang_id & 0x03FF) == (snap.local_active_lang & 0x03FF);
                        let resp = Frame::new()
                            .fill(if is_active {
                                Palette::CYAN
                            } else {
                                Palette::BG_CARD_ALT
                            })
                            .corner_radius(CornerRadius::same(8))
                            .stroke(Stroke::new(
                                1.0,
                                if is_active {
                                    Palette::CYAN
                                } else {
                                    Palette::BORDER
                                },
                            ))
                            .inner_margin(Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(&lang.short_code)
                                        .size(13.0)
                                        .strong()
                                        .color(if is_active {
                                            Palette::BG_BASE
                                        } else {
                                            Palette::TEXT_PRIMARY
                                        }),
                                );
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() {
                            self.engine.trigger_language_switch(lang.lang_id);
                        }
                    }
                });
            });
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
                    if ui.button("Edit Layout →").clicked() {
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
                210.0,
                true,
                pulse_phase,
            ) {
                self.engine
                    .send_command(EngineCommand::UpdateLayout(self.config.layout.clone()));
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
                    if ui.button("Reset Pair").clicked() {
                        self.config.layout =
                            ScreenLayout::default_pair(&self.config.screen_name, "CLIENT-PC");
                        self.engine
                            .send_command(EngineCommand::UpdateLayout(self.config.layout.clone()));
                    }
                    if ui.button("Swap Left / Right").clicked() {
                        for node in &mut self.config.layout.nodes {
                            node.grid_x = 1.0 - node.grid_x;
                        }
                        self.engine
                            .send_command(EngineCommand::UpdateLayout(self.config.layout.clone()));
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
                self.engine
                    .send_command(EngineCommand::UpdateLayout(self.config.layout.clone()));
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
                                        status_pill(
                                            ui,
                                            layout_short_code(peer.active_lang),
                                            Palette::CYAN,
                                            -1.0,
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
        // Hero keycap diagram
        card_accent(ui, Palette::CYAN, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        keycap(ui, "Alt", Palette::CYAN);
                        ui.label(
                            RichText::new("+")
                                .size(18.0)
                                .strong()
                                .color(Palette::TEXT_MUTED),
                        );
                        keycap(ui, "Shift", Palette::VIOLET);
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("⇄")
                                .size(24.0)
                                .strong()
                                .color(Palette::EMERALD),
                        );
                        ui.add_space(12.0);
                        status_pill(
                            ui,
                            layout_short_code(snap.local_active_lang),
                            Palette::CYAN,
                            -1.0,
                        );
                    });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Detects Left/Right Alt+Shift in either press order on BOTH Windows PCs, ignores Alt+Shift+Tab, prevents echo ping-pong loops, and applies WM_INPUTLANGCHANGEREQUEST directly to the focused child window.",
                        )
                        .size(12.0)
                        .color(Palette::TEXT_SECONDARY),
                    );
                });
            });
        });

        ui.add_space(14.0);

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
                            ui.label(
                                RichText::new(if selected { "●" } else { "○" })
                                    .size(14.0)
                                    .color(if selected {
                                        Palette::CYAN
                                    } else {
                                        Palette::TEXT_MUTED
                                    }),
                            );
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

            setting_toggle_row(
                ui,
                "Instant Alt+Shift hook detection",
                "Catch Alt+Shift chord releases immediately on both Server and Client keyboards.",
                &mut self.config.detect_alt_shift_chord,
            );
            setting_toggle_row(
                ui,
                "Also sync taskbar / Win+Space switches",
                "Poll the foreground window HKL every 120 ms with 400 ms echo suppression.",
                &mut self.config.sync_os_layout_changes,
            );
            setting_toggle_row(
                ui,
                "Sync server layout when cursor is on client",
                "Switch the server PC immediately when pressing Alt+Shift while controlling a client.",
                &mut self.config.sync_server_when_on_client,
            );
            setting_toggle_row(
                ui,
                "Fallback synthetic Alt+Shift pulse",
                "If an elevated or UWP app ignores WM_INPUTLANGCHANGEREQUEST, pulse Alt+Shift automatically.",
                &mut self.config.fallback_hotkey_pulse,
            );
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
                    if ui.button("↻ Refresh").clicked() {
                        self.engine.refresh_local_languages();
                    }
                    if ui.button("Test Cycle Both PCs").clicked() {
                        if self.engine.is_running() {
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
                                    RichText::new(format!(
                                        "{} (0x{:04X})",
                                        lang.display_name, lang.lang_id
                                    ))
                                    .size(12.0)
                                    .color(Palette::TEXT_PRIMARY),
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        self.engine.trigger_language_switch(lang.lang_id);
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
                        ui.label(RichText::new("→").color(Palette::CYAN));
                        status_pill(
                            ui,
                            &format!("{} (0x{:04X})", ev.short_code, ev.lang_id),
                            if ev.applied_ok {
                                Palette::EMERALD
                            } else {
                                Palette::AMBER
                            },
                            -1.0,
                        );
                    });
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
            setting_toggle_row(
                ui,
                "Share UTF-8 clipboard text",
                "Bidirectionally sync copied text (supports Persian, English, Unicode).",
                &mut self.config.clipboard_sync,
            );

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Reconnect interval (ms):")
                        .size(12.5)
                        .color(Palette::TEXT_SECONDARY),
                );
                ui.add(
                    egui::Slider::new(&mut self.config.reconnect_interval_ms, 500..=10000)
                        .step_by(250.0),
                );
            });
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Edge return deadzone (px):")
                        .size(12.5)
                        .color(Palette::TEXT_SECONDARY),
                );
                ui.add(egui::Slider::new(&mut self.config.edge_deadzone_px, 2..=40));
            });
        });

        ui.add_space(14.0);

        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Safety & Control Hotkeys")
                    .size(14.5)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                keycap(ui, "Ctrl", Palette::AMBER);
                ui.label("+");
                keycap(ui, "Alt", Palette::AMBER);
                ui.label("+");
                keycap(ui, "Esc", Palette::ROSE);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Emergency return to Server & release all stuck keys")
                        .size(12.5)
                        .color(Palette::TEXT_SECONDARY),
                );
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                keycap(ui, "Scroll", Palette::VIOLET);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Pause or resume cursor crossing to client screens")
                        .size(12.5)
                        .color(Palette::TEXT_SECONDARY),
                );
            });
        });

        ui.add_space(14.0);

        ui.horizontal(|ui| {
            if primary_button(ui, "Save Settings", Palette::CYAN, Vec2::new(140.0, 36.0)).clicked()
            {
                self.save_config(ctx);
            }
            if ui.button("Reset to Defaults").clicked() {
                self.config = AppConfig::default();
                self.port_text = self.config.port.to_string();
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
                    if ui
                        .selectable_label(selected, RichText::new(label).strong())
                        .clicked()
                    {
                        self.log_filter = filter;
                    }
                }
                ui.add_space(8.0);
                ui.add(
                    TextEdit::singleline(&mut self.log_search)
                        .hint_text("Filter logs...")
                        .desired_width(180.0),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
                        self.engine.clear_logs();
                    }
                    ui.checkbox(&mut self.auto_scroll_logs, "Auto-scroll");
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
