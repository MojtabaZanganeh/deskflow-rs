use deskflow_rs_core::{layout_short_code, EngineSnapshot};
use deskflow_rs_protocol::{Edge, ScreenLayout};
use egui::{
    pos2, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::theme::Palette;

/// Renders the interactive drag-and-drop monitor layout canvas.
/// Returns `true` if the user moved a monitor node so the engine/config can update.
pub fn draw_topology_canvas(
    ui: &mut Ui,
    layout: &mut ScreenLayout,
    snapshot: &EngineSnapshot,
    server_name: &str,
    height: f32,
    interactive: bool,
    pulse_phase: f32,
) -> bool {
    let desired = Vec2::new(ui.available_width(), height);
    let (canvas_rect, _canvas_resp) = ui.allocate_exact_size(desired, Sense::hover());
    let p = ui.painter_at(canvas_rect);

    // Canvas backdrop
    p.rect_filled(canvas_rect, CornerRadius::same(14), Palette::BG_INPUT);
    p.rect_stroke(
        canvas_rect,
        CornerRadius::same(14),
        Stroke::new(1.0, Palette::BORDER),
        StrokeKind::Inside,
    );

    // Subtle dotted blueprint grid
    let step = 28.0;
    let mut gx = canvas_rect.left() + step * 0.5;
    while gx < canvas_rect.right() {
        let mut gy = canvas_rect.top() + step * 0.5;
        while gy < canvas_rect.bottom() {
            p.circle_filled(pos2(gx, gy), 1.0, Color32::from_rgb(31, 42, 62));
            gy += step;
        }
        gx += step;
    }

    let cell_w = 186.0;
    let cell_h = 122.0;
    let mon_w = 152.0;
    let mon_h = 92.0;
    let origin = canvas_rect.center() - Vec2::new(cell_w * 0.5, 0.0);

    let node_center = |grid_x: f32, grid_y: f32| -> Pos2 {
        pos2(origin.x + grid_x * cell_w, origin.y + grid_y * cell_h)
    };

    // Draw glowing adjacency link lines between neighboring monitors
    for i in 0..layout.nodes.len() {
        for j in (i + 1)..layout.nodes.len() {
            let a = &layout.nodes[i];
            let b = &layout.nodes[j];
            if let Some(edge) = layout.edge_between(&a.name, &b.name) {
                let ca = node_center(a.grid_x, a.grid_y);
                let cb = node_center(b.grid_x, b.grid_y);
                let (p1, p2) = match edge {
                    Edge::Right => (
                        pos2(ca.x + mon_w * 0.5, ca.y),
                        pos2(cb.x - mon_w * 0.5, cb.y),
                    ),
                    Edge::Left => (
                        pos2(ca.x - mon_w * 0.5, ca.y),
                        pos2(cb.x + mon_w * 0.5, cb.y),
                    ),
                    Edge::Bottom => (
                        pos2(ca.x, ca.y + mon_h * 0.5),
                        pos2(cb.x, cb.y - mon_h * 0.5),
                    ),
                    Edge::Top => (
                        pos2(ca.x, ca.y - mon_h * 0.5),
                        pos2(cb.x, cb.y + mon_h * 0.5),
                    ),
                };

                // Soft outer glow + crisp core line
                p.line_segment(
                    [p1, p2],
                    Stroke::new(6.0, Color32::from_rgba_unmultiplied(34, 211, 238, 36)),
                );
                p.line_segment([p1, p2], Stroke::new(2.0, Palette::CYAN));

                // Animated traveling sync dot across the link bridge
                let mid_t = pulse_phase;
                let dot = pos2(
                    egui::lerp(p1.x..=p2.x, mid_t),
                    egui::lerp(p1.y..=p2.y, mid_t),
                );
                p.circle_filled(dot, 3.2, Color32::WHITE);
            }
        }
    }

    let mut changed = false;

    for idx in 0..layout.nodes.len() {
        let node = &layout.nodes[idx];
        let center = node_center(node.grid_x, node.grid_y);
        let mon_rect = Rect::from_center_size(center, Vec2::new(mon_w, mon_h));
        let id = ui.id().with(("topo_node", idx));

        let resp = if interactive {
            ui.interact(mon_rect, id, Sense::drag())
        } else {
            ui.interact(mon_rect, id, Sense::hover())
        };

        let mut draw_rect = mon_rect;
        if interactive && resp.dragged() {
            draw_rect = mon_rect.translate(resp.drag_delta());
        }

        let is_active_cursor = snapshot.active_screen == node.name
            || (node.is_server && snapshot.active_screen == server_name);
        let is_peer_online = snapshot.peers.iter().any(|peer| peer.name == node.name);
        let is_online = node.is_server || is_peer_online;

        let accent = if node.is_server {
            Palette::VIOLET
        } else if is_peer_online {
            Palette::CYAN
        } else {
            Palette::TEXT_MUTED
        };

        // Monitor stand beneath bezel
        let stand_neck = Rect::from_center_size(
            pos2(draw_rect.center().x, draw_rect.bottom() + 5.0),
            Vec2::new(24.0, 8.0),
        );
        let stand_base = Rect::from_center_size(
            pos2(draw_rect.center().x, draw_rect.bottom() + 10.0),
            Vec2::new(56.0, 4.0),
        );
        p.rect_filled(stand_neck, CornerRadius::same(2), Color32::from_rgb(35, 45, 65));
        p.rect_filled(stand_base, CornerRadius::same(2), Color32::from_rgb(48, 61, 86));

        // Active cursor glow halo
        if is_active_cursor && snapshot.run_state.is_active() {
            let halo = draw_rect.expand(4.0);
            p.rect_stroke(
                halo,
                CornerRadius::same(14),
                Stroke::new(
                    2.0,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 95),
                ),
                StrokeKind::Outside,
            );
        }

        // Monitor body
        p.rect_filled(
            draw_rect,
            CornerRadius::same(11),
            if node.is_server {
                Color32::from_rgb(24, 21, 45)
            } else {
                Color32::from_rgb(16, 26, 42)
            },
        );
        p.rect_stroke(
            draw_rect,
            CornerRadius::same(11),
            Stroke::new(
                if resp.hovered() || is_active_cursor {
                    2.0
                } else {
                    1.2
                },
                accent,
            ),
            StrokeKind::Inside,
        );

        // Role badge top-left
        let role_label = if node.is_server { "SERVER" } else { "CLIENT" };
        let role_rect = Rect::from_min_size(draw_rect.min + Vec2::new(8.0, 8.0), Vec2::new(52.0, 18.0));
        p.rect_filled(
            role_rect,
            CornerRadius::same(5),
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44),
        );
        p.text(
            role_rect.center(),
            Align2::CENTER_CENTER,
            role_label,
            FontId::proportional(9.5),
            accent,
        );

        // Online indicator dot top-right
        let status_color = if is_online && snapshot.run_state.is_active() {
            Palette::EMERALD
        } else {
            Palette::TEXT_MUTED
        };
        p.circle_filled(pos2(draw_rect.right() - 14.0, draw_rect.top() + 17.0), 4.2, status_color);

        // Screen name
        p.text(
            pos2(draw_rect.center().x, draw_rect.center().y - 3.0),
            Align2::CENTER_CENTER,
            &node.name,
            FontId::proportional(13.0),
            Palette::TEXT_PRIMARY,
        );

        // Resolution
        p.text(
            pos2(draw_rect.center().x, draw_rect.center().y + 15.0),
            Align2::CENTER_CENTER,
            format!("{}×{}", node.width, node.height),
            FontId::proportional(10.5),
            Palette::TEXT_MUTED,
        );

        // Active language pill badge bottom-center inside monitor
        let lang_id = if node.is_server {
            snapshot.local_active_lang
        } else {
            snapshot
                .peers
                .iter()
                .find(|peer| peer.name == node.name)
                .map(|peer| peer.active_lang)
                .unwrap_or(snapshot.local_active_lang)
        };
        let lang_rect = Rect::from_center_size(
            pos2(draw_rect.center().x, draw_rect.bottom() - 14.0),
            Vec2::new(40.0, 17.0),
        );
        p.rect_filled(lang_rect, CornerRadius::same(5), Palette::CYAN_DIM);
        p.text(
            lang_rect.center(),
            Align2::CENTER_CENTER,
            layout_short_code(lang_id),
            FontId::proportional(10.0),
            Palette::CYAN,
        );

        if interactive && resp.drag_stopped() {
            let final_center = draw_rect.center();
            let snapped_x = ((final_center.x - origin.x) / cell_w).round().clamp(-2.0, 2.0);
            let snapped_y = ((final_center.y - origin.y) / cell_h).round().clamp(-1.0, 1.0);
            let node_mut = &mut layout.nodes[idx];
            if (node_mut.grid_x - snapped_x).abs() > 0.01
                || (node_mut.grid_y - snapped_y).abs() > 0.01
            {
                node_mut.grid_x = snapped_x;
                node_mut.grid_y = snapped_y;
                changed = true;
            }
        }
    }

    if interactive {
        p.text(
            pos2(canvas_rect.left() + 14.0, canvas_rect.bottom() - 12.0),
            Align2::LEFT_BOTTOM,
            "Drag any monitor to arrange edges • glowing bridge shows active screen link",
            FontId::proportional(11.0),
            Palette::TEXT_MUTED,
        );
    }

    changed
}
