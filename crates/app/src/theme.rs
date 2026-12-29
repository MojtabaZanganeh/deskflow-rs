use egui::{
    Align2, Color32, CornerRadius, FontId, Frame, Margin, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

/// Deep obsidian + electric aurora design palette.
pub struct Palette;

impl Palette {
    pub const BG_BASE: Color32 = Color32::from_rgb(10, 14, 23); // #0A0E17
    pub const BG_SIDEBAR: Color32 = Color32::from_rgb(13, 18, 30); // #0D121E
    pub const BG_CARD: Color32 = Color32::from_rgb(18, 25, 40); // #121928
    pub const BG_CARD_ALT: Color32 = Color32::from_rgb(24, 33, 52); // #182134
    pub const BG_INPUT: Color32 = Color32::from_rgb(12, 17, 28); // #0C111C

    pub const BORDER: Color32 = Color32::from_rgb(50, 65, 92); // #32415C
    pub const BORDER_SOFT: Color32 = Color32::from_rgb(36, 48, 70); // #243046

    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(250, 252, 255); // #FAFCFF
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(203, 213, 225); // #CBD5E1
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(156, 170, 192); // #9CAAC0

    pub const CYAN: Color32 = Color32::from_rgb(56, 224, 248); // #38E0F8
    pub const CYAN_DIM: Color32 = Color32::from_rgba_premultiplied(8, 36, 40, 44);
    pub const VIOLET: Color32 = Color32::from_rgb(167, 139, 250); // #A78BFA
    pub const VIOLET_DIM: Color32 = Color32::from_rgba_premultiplied(28, 22, 46, 44);
    pub const EMERALD: Color32 = Color32::from_rgb(52, 211, 153); // #34D399
    pub const EMERALD_DIM: Color32 = Color32::from_rgba_premultiplied(8, 34, 24, 44);
    pub const AMBER: Color32 = Color32::from_rgb(251, 191, 36); // #FBBF24
    pub const AMBER_DIM: Color32 = Color32::from_rgba_premultiplied(44, 30, 6, 44);
    pub const ROSE: Color32 = Color32::from_rgb(251, 113, 133); // #FB7185
    pub const ROSE_DIM: Color32 = Color32::from_rgba_premultiplied(44, 14, 20, 44);
}

/// Applies the custom obsidian dark theme globally to the `egui::Context`.
pub fn apply_theme(ctx: &egui::Context) {
    install_system_font_fallback(ctx);
    let mut style = (*ctx.style()).clone();
    let mut visuals = egui::Visuals::dark();

    visuals.panel_fill = Palette::BG_BASE;
    visuals.window_fill = Palette::BG_CARD;
    visuals.extreme_bg_color = Palette::BG_INPUT;
    visuals.faint_bg_color = Palette::BG_CARD_ALT;
    visuals.override_text_color = Some(Palette::TEXT_PRIMARY);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0, Palette::BORDER);

    visuals.selection.bg_fill = Color32::from_rgb(28, 76, 102);
    visuals.selection.stroke = Stroke::new(1.0, Palette::CYAN);

    visuals.widgets.noninteractive.bg_fill = Palette::BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Palette::BORDER_SOFT);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, Palette::TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(10);

    visuals.widgets.inactive.bg_fill = Palette::BG_CARD_ALT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Palette::BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, Palette::TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(31, 43, 68);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.2, Palette::CYAN);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, Palette::TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

    visuals.widgets.active.bg_fill = Color32::from_rgb(26, 62, 86);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, Palette::CYAN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);

    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(13.0, 7.0);
    style.spacing.interact_size = Vec2::new(40.0, 30.0);
    style.spacing.slider_width = 240.0;
    style.spacing.slider_rail_height = 6.0;
    style.spacing.scroll.floating = false;
    style.spacing.scroll.bar_width = 7.0;
    style.spacing.scroll.handle_min_length = 28.0;
    style.spacing.scroll.bar_inner_margin = 3.0;
    style.spacing.scroll.bar_outer_margin = 2.0;

    ctx.set_style(style);
}

fn install_system_font_fallback(ctx: &egui::Context) {
    #[cfg(windows)]
    {
        // Use the user's Windows font in memory. Do not redistribute system
        // fonts or replace the existing Latin UI fonts. Read only at startup.
        let windows = std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("C:/Windows"));
        for name in ["tahoma.ttf", "segoeui.ttf"] {
            let Ok(bytes) = std::fs::read(windows.join("Fonts").join(name)) else {
                continue;
            };
            let mut fonts = egui::FontDefinitions::default();
            let key = "windows-persian-fallback".to_string();
            fonts.font_data.insert(
                key.clone(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push(key.clone());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
    #[cfg(not(windows))]
    let _ = ctx;
}

/// Elevated glass-style card container.
pub fn card(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(Palette::BG_CARD)
        .corner_radius(CornerRadius::same(14))
        .stroke(Stroke::new(1.0, Palette::BORDER))
        .inner_margin(Margin::same(16))
        .show(ui, add_contents);
}

/// Accent-outlined card container.
pub fn card_accent(ui: &mut Ui, accent: Color32, add_contents: impl FnOnce(&mut Ui)) {
    let border = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110);
    Frame::new()
        .fill(Palette::BG_CARD)
        .corner_radius(CornerRadius::same(14))
        .stroke(Stroke::new(1.2, border))
        .inner_margin(Margin::same(16))
        .show(ui, add_contents);
}

/// Draws a compact inline pill badge (no pulsing dot, tight height for table/timeline rows).
pub fn compact_badge(ui: &mut Ui, label: &str, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 38);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 120);
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .stroke(Stroke::new(1.0, border))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(11.0).strong().color(color));
        });
}

/// Crisp vector navigation icon rendered via `egui::Painter` (never shows missing-glyph boxes).
pub fn draw_nav_icon(ui: &mut Ui, kind: u8, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let stroke = Stroke::new(1.5, color);

    match kind {
        0 => {
            // Overview: 2x2 rounded grid tiles
            let s = 5.0;
            let g = 1.5;
            for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let r = Rect::from_center_size(
                    egui::pos2(c.x + dx * (s * 0.5 + g * 0.5), c.y + dy * (s * 0.5 + g * 0.5)),
                    Vec2::splat(s),
                );
                p.rect_stroke(r, CornerRadius::same(1), stroke, StrokeKind::Inside);
            }
        }
        1 => {
            // Screens: two side-by-side monitors
            let l = Rect::from_center_size(egui::pos2(c.x - 3.6, c.y - 0.5), Vec2::new(6.2, 8.2));
            let r = Rect::from_center_size(egui::pos2(c.x + 3.6, c.y + 0.5), Vec2::new(6.2, 8.2));
            p.rect_stroke(l, CornerRadius::same(1), stroke, StrokeKind::Inside);
            p.rect_stroke(r, CornerRadius::same(1), stroke, StrokeKind::Inside);
        }
        2 => {
            // Language Sync: bidirectional arrows
            let y1 = c.y - 2.6;
            let y2 = c.y + 2.6;
            p.line_segment([egui::pos2(rect.left() + 2.0, y1), egui::pos2(rect.right() - 2.0, y1)], stroke);
            p.line_segment([egui::pos2(rect.right() - 4.6, y1 - 2.2), egui::pos2(rect.right() - 2.0, y1)], stroke);
            p.line_segment([egui::pos2(rect.left() + 2.0, y2), egui::pos2(rect.right() - 2.0, y2)], stroke);
            p.line_segment([egui::pos2(rect.left() + 4.6, y2 + 2.2), egui::pos2(rect.left() + 2.0, y2)], stroke);
        }
        3 => {
            // Settings: crisp gear-like ring + horizontal slider notches
            p.circle_stroke(c, 5.2, stroke);
            p.circle_filled(c, 2.0, color);
        }
        _ => {
            // Logs: three horizontal bars
            for dy in [-3.8, 0.0, 3.8] {
                p.line_segment(
                    [egui::pos2(rect.left() + 2.0, c.y + dy), egui::pos2(rect.right() - 2.0, c.y + dy)],
                    Stroke::new(1.7, color),
                );
            }
        }
    }
}

/// Sleek Obsidian Aurora rounded single-line input box with cyan focus/hover border.
pub fn styled_input(ui: &mut Ui, text: &mut String, width: f32) -> Response {
    styled_input_with_hint(ui, text, width, "", 13.5, 9)
}

/// Sleek Obsidian Aurora rounded single-line input box with placeholder hint text.
pub fn styled_input_with_hint(
    ui: &mut Ui,
    text: &mut String,
    width: f32,
    hint: &str,
    font_size: f32,
    vpad: i8,
) -> Response {
    let inner = Frame::new()
        .fill(Palette::BG_INPUT)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, Palette::BORDER))
        .inner_margin(Margin::symmetric(12, vpad))
        .show(ui, |ui| {
            let mut edit = egui::TextEdit::singleline(text)
                .frame(false)
                .desired_width((width - 24.0).max(40.0))
                .font(FontId::proportional(font_size))
                .text_color(Palette::TEXT_PRIMARY);
            if !hint.is_empty() {
                edit = edit.hint_text(
                    RichText::new(hint)
                        .size(font_size)
                        .color(Palette::TEXT_MUTED),
                );
            }
            ui.add(edit)
        });

    let resp = inner.inner;
    if resp.has_focus() {
        ui.painter().rect_stroke(
            inner.response.rect,
            CornerRadius::same(10),
            Stroke::new(1.5, Palette::CYAN),
            StrokeKind::Inside,
        );
    } else if resp.hovered() || inner.response.hovered() {
        ui.painter().rect_stroke(
            inner.response.rect,
            CornerRadius::same(10),
            Stroke::new(1.1, Color32::from_rgba_unmultiplied(56, 224, 248, 130)),
            StrokeKind::Inside,
        );
    }
    resp
}

/// Sleek dark-theme subtle button matching Obsidian Aurora cards (replaces raw `ui.button`).
pub fn ghost_button(ui: &mut Ui, label: &str) -> Response {
    let font = FontId::proportional(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Palette::TEXT_PRIMARY);
    let size = Vec2::new((galley.size().x + 24.0).max(74.0), 31.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hover = resp.hovered();
    let down = resp.is_pointer_button_down_on();

    let fill = if down {
        Color32::from_rgb(20, 48, 66)
    } else if hover {
        Color32::from_rgb(33, 46, 70)
    } else {
        Color32::from_rgb(24, 34, 52)
    };
    let border = if hover || down {
        Palette::CYAN
    } else {
        Palette::BORDER
    };

    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(8), fill);
    p.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        if hover {
            Palette::TEXT_PRIMARY
        } else {
            Palette::TEXT_SECONDARY
        },
    );
    resp
}

/// Custom vector-painted slider with obsidian track, glowing cyan fill, circular thumb,
/// and live formatted value badge right beside it.
pub fn styled_slider(
    ui: &mut Ui,
    value: &mut f32,
    min: f32,
    max: f32,
    step: f32,
    format_val: impl Fn(f32) -> String,
) -> Response {
    let mut changed = false;
    let resp = ui
        .horizontal(|ui| {
            let track_w = 240.0;
            let total_h = 24.0;
            let (rect, mut sresp) =
                ui.allocate_exact_size(Vec2::new(track_w, total_h), Sense::click_and_drag());

            if sresp.clicked() || sresp.dragged() {
                if let Some(pos) = sresp.interact_pointer_pos() {
                    let pad = 9.0;
                    let t = ((pos.x - (rect.left() + pad)) / (rect.width() - pad * 2.0))
                        .clamp(0.0, 1.0);
                    let mut raw = min + t * (max - min);
                    if step > 0.0 {
                        raw = (raw / step).round() * step;
                    }
                    let next = raw.clamp(min, max);
                    if (next - *value).abs() > 0.0001 {
                        *value = next;
                        sresp.mark_changed();
                        changed = true;
                    }
                }
            }

            let pad = 9.0;
            let t = ((*value - min) / (max - min).max(0.0001)).clamp(0.0, 1.0);
            let track_y = rect.center().y;
            let left_x = rect.left() + pad;
            let right_x = rect.right() - pad;
            let thumb_x = egui::lerp(left_x..=right_x, t);

            let p = ui.painter();
            let rail = Rect::from_min_max(
                egui::pos2(left_x, track_y - 3.5),
                egui::pos2(right_x, track_y + 3.5),
            );
            p.rect_filled(rail, CornerRadius::same(4), Color32::from_rgb(36, 48, 70));

            let active_rail = Rect::from_min_max(
                egui::pos2(left_x, track_y - 3.5),
                egui::pos2(thumb_x.max(left_x + 2.0), track_y + 3.5),
            );
            p.rect_filled(active_rail, CornerRadius::same(4), Palette::CYAN);

            let thumb_r = if sresp.dragged() {
                9.5
            } else if sresp.hovered() {
                8.8
            } else {
                7.6
            };
            let thumb_center = egui::pos2(thumb_x, track_y);
            p.circle_filled(
                thumb_center,
                thumb_r + 3.0,
                Color32::from_rgba_unmultiplied(56, 224, 248, 42),
            );
            p.circle_filled(thumb_center, thumb_r, Palette::TEXT_PRIMARY);
            p.circle_stroke(thumb_center, thumb_r, Stroke::new(2.0, Palette::CYAN));

            ui.add_space(6.0);
            compact_badge(ui, &format_val(*value), Palette::CYAN);
            sresp
        })
        .inner;
    let _ = changed;
    resp
}

/// Outlined accent button for secondary actions like Pause/Resume and Restart.
pub fn secondary_button(ui: &mut Ui, label: &str, accent: Color32, min_size: Vec2) -> Response {
    let (rect, resp) = ui.allocate_exact_size(min_size, Sense::click());
    let hover = resp.hovered();
    let fill = if hover {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 52)
    } else {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 26)
    };
    let border = Color32::from_rgba_unmultiplied(
        accent.r(),
        accent.g(),
        accent.b(),
        if hover { 220 } else { 130 },
    );

    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), fill);
    p.rect_stroke(rect, CornerRadius::same(10), Stroke::new(1.2, border), StrokeKind::Inside);
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(13.0),
        Palette::TEXT_PRIMARY,
    );
    resp
}

/// Draws a rounded status pill with a subtle tinted background and colored dot.
pub fn status_pill(ui: &mut Ui, label: &str, color: Color32, pulse_phase: f32) {
    let (bg, fg) = (
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 44),
        color,
    );
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(20))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 125),
        ))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                let center = dot_rect.center();
                if pulse_phase >= 0.0 {
                    let ring_r = 4.0 + pulse_phase * 4.5;
                    let ring_alpha = ((1.0 - pulse_phase) * 140.0) as u8;
                    ui.painter().circle_stroke(
                        center,
                        ring_r,
                        Stroke::new(
                            1.4,
                            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), ring_alpha),
                        ),
                    );
                }
                ui.painter().circle_filled(center, 3.6, fg);
                ui.label(RichText::new(label).size(12.0).strong().color(fg));
            });
        });
}

/// Draws a compact KPI metric card.
pub fn metric_card(ui: &mut Ui, title: &str, value: &str, subtitle: &str, accent: Color32) {
    Frame::new()
        .fill(Palette::BG_CARD)
        .corner_radius(CornerRadius::same(12))
        .stroke(Stroke::new(1.0, Palette::BORDER))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width(210.0);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let (bar, _) = ui.allocate_exact_size(Vec2::new(3.5, 14.0), Sense::hover());
                    ui.painter()
                        .rect_filled(bar, CornerRadius::same(2), accent);
                    ui.label(
                        RichText::new(title)
                            .size(11.5)
                            .strong()
                            .color(Palette::TEXT_SECONDARY),
                    );
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(value)
                        .size(23.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(subtitle)
                        .size(11.5)
                        .color(Palette::TEXT_MUTED),
                );
            });
        });
}

/// Draws a physical-looking glowing keyboard keycap (e.g. `Alt`, `Shift`).
pub fn keycap(ui: &mut Ui, label: &str, accent: Color32) {
    let width = (label.len() as f32 * 9.5 + 26.0).max(52.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::hover());
    let p = ui.painter();

    // Base shadow bevel
    let shadow_rect = Rect::from_min_max(rect.min + Vec2::new(0.0, 3.0), rect.max + Vec2::new(0.0, 3.0));
    p.rect_filled(
        shadow_rect,
        CornerRadius::same(8),
        Color32::from_rgb(7, 10, 17),
    );
    // Keycap body
    p.rect_filled(rect, CornerRadius::same(8), Color32::from_rgb(26, 36, 56));
    p.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(
            1.4,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 180),
        ),
        StrokeKind::Inside,
    );
    // Subtle top sheen
    let sheen = Rect::from_min_max(
        rect.min + Vec2::new(4.0, 2.0),
        egui::pos2(rect.max.x - 4.0, rect.min.y + 8.0),
    );
    p.rect_filled(
        sheen,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(255, 255, 255, 16),
    );
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(14.0),
        Palette::TEXT_PRIMARY,
    );
}

/// Primary colored action button (e.g., `Start Server`, `Connect`).
pub fn primary_button(ui: &mut Ui, label: &str, color: Color32, min_size: Vec2) -> Response {
    let (rect, resp) = ui.allocate_exact_size(min_size, Sense::click());
    let hover = resp.hovered();
    let active = resp.is_pointer_button_down_on();

    let fill = if active {
        Color32::from_rgb(
            color.r().saturating_sub(24),
            color.g().saturating_sub(24),
            color.b().saturating_sub(24),
        )
    } else if hover {
        Color32::from_rgb(
            color.r().saturating_add(18),
            color.g().saturating_add(18),
            color.b().saturating_add(18),
        )
    } else {
        color
    };

    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), fill);
    if hover {
        p.rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 95)),
            StrokeKind::Inside,
        );
    }
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(13.5),
        Color32::from_rgb(10, 14, 23),
    );
    resp
}

/// Sleek iOS/Linear-style animated toggle switch.
pub fn toggle_switch(ui: &mut Ui, on: &mut bool) -> Response {
    let desired = Vec2::new(40.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }

    let t = ui.ctx().animate_bool(resp.id, *on);
    let bg = if *on {
        Palette::CYAN
    } else {
        Color32::from_rgb(42, 54, 76)
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(11), bg);
    let knob_x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
    p.circle_filled(
        egui::pos2(knob_x, rect.center().y),
        8.0,
        if *on {
            Color32::from_rgb(10, 14, 23)
        } else {
            Palette::TEXT_PRIMARY
        },
    );
    resp
}

/// Draws the custom geometric Deskflow RS brand logo mark.
pub fn draw_logo(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), Color32::from_rgb(20, 32, 54));
    p.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.2, Palette::CYAN),
        StrokeKind::Inside,
    );

    let left_box = Rect::from_center_size(
        rect.center() + Vec2::new(-size * 0.18, -size * 0.05),
        Vec2::new(size * 0.34, size * 0.28),
    );
    let right_box = Rect::from_center_size(
        rect.center() + Vec2::new(size * 0.18, size * 0.10),
        Vec2::new(size * 0.34, size * 0.28),
    );
    p.rect_filled(left_box, CornerRadius::same(3), Palette::VIOLET);
    p.rect_filled(right_box, CornerRadius::same(3), Palette::CYAN);
    p.circle_filled(rect.center(), size * 0.08, Color32::WHITE);
}
