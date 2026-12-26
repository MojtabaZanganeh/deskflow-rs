//! Pixel-based screen transitions matching Deskflow's mapToNeighbor / avoidJumpZone.
use deskflow_rs_protocol::{Edge, ScreenLayout};
use crate::win_input::ScreenBounds;

/// Check horizontal first, then vertical, so a corner can reach either neighbor.
pub(super) fn edges_at(bounds: ScreenBounds, x: i32, y: i32) -> impl Iterator<Item = Edge> {
    let x = x - bounds.x;
    let y = y - bounds.y;
    let inside = (0..bounds.width).contains(&x) && (0..bounds.height).contains(&y);
    [
        (x == 0).then_some(Edge::Left),
        (x == bounds.width - 1).then_some(Edge::Right),
        (y == 0).then_some(Edge::Top),
        (y == bounds.height - 1).then_some(Edge::Bottom),
    ].into_iter().flatten().filter(move |_| inside)
}

// Map the center of the source pixel to a destination pixel, including corners.
fn fraction(pixel: i32, size: i32) -> f32 {
    (pixel as f32 + 0.5) / size.max(1) as f32
}

fn pixel(fraction: f32, size: i32) -> i32 {
    ((fraction * size as f32) as i32).clamp(0, size - 1)
}

fn wire_coord(position: f64, size: i32) -> f32 {
    let p = position.round() as i32;
    if p == 0 { 0.0 } else if p == size - 1 { 1.0 } else { fraction(p, size) }
}

pub(super) struct RemotePointer {
    edge: Edge,
    width: i32,
    height: i32,
    x: f64,
    y: f64,
}

impl RemotePointer {
    pub(super) fn enter(
        edge: Edge, bounds: ScreenBounds, x: i32, y: i32, width: i32, height: i32,
    ) -> Self {
        let (u, v) = ScreenLayout::entry_coords(
            edge, fraction(x - bounds.x, bounds.width), fraction(y - bounds.y, bounds.height),
        );
        let width = width.max(1);
        let height = height.max(1);
        Self {
            edge, width, height,
            x: pixel(u, width) as f64,
            y: pixel(v, height) as f64,
        }
    }

    pub(super) fn coords(&self) -> (f32, f32) {
        (wire_coord(self.x, self.width), wire_coord(self.y, self.height))
    }

    /// Return only when motion crosses the entry boundary. Keep fractional mouse
    /// speed between packets and carry excess motion onto the server.
    pub(super) fn advance(
        &mut self, dx: i32, dy: i32, speed: f32, bounds: ScreenBounds, inset: i32,
    ) -> Option<(i32, i32)> {
        let x = self.x + dx as f64 * speed as f64;
        let y = self.y + dy as f64 * speed as f64;
        self.x = x.clamp(0.0, (self.width - 1) as f64);
        self.y = y.clamp(0.0, (self.height - 1) as f64);
        let excess = match self.edge {
            Edge::Right => -x,
            Edge::Left => x - (self.width - 1) as f64,
            Edge::Bottom => -y,
            Edge::Top => y - (self.height - 1) as f64,
        };
        if excess <= 0.0 {
            return None;
        }
        let distance = (excess.round() as i32 - 1).max(inset.clamp(1, 100));
        let sx = pixel(fraction(self.x.round() as i32, self.width), bounds.width);
        let sy = pixel(fraction(self.y.round() as i32, self.height), bounds.height);
        let (rx, ry) = match self.edge {
            Edge::Right => (bounds.width - 1 - distance, sy),
            Edge::Left => (distance, sy),
            Edge::Bottom => (sx, bounds.height - 1 - distance),
            Edge::Top => (sx, distance),
        };
        Some((
            bounds.x + rx.clamp(0, bounds.width - 1),
            bounds.y + ry.clamp(0, bounds.height - 1),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_uses_only_the_outer_pixel_and_checks_both_corner_edges() {
        let b = ScreenBounds::default();
        assert_eq!(edges_at(b, 1918, 540).next(), None);
        assert_eq!(edges_at(b, 1, 1).next(), None);
        assert_eq!(edges_at(b, 1919, 0).collect::<Vec<_>>(), [Edge::Right, Edge::Top]);
    }

    #[test]
    fn first_pixel_and_immediate_return_on_every_side() {
        let b = ScreenBounds::default();
        for (edge, x, y, dx, dy, entry, back) in [
            (Edge::Right, 1919, 0, -1, 0, (0.0, 0.0), (1918, 0)),
            (Edge::Left, 0, 1079, 1, 0, (1.0, 1.0), (1, 1079)),
            (Edge::Top, 0, 0, 0, 1, (0.0, 1.0), (0, 1)),
            (Edge::Bottom, 1919, 1079, 0, -1, (1.0, 0.0), (1919, 1078)),
        ] {
            let mut p = RemotePointer::enter(edge, b, x, y, 1920, 1080);
            assert_eq!(p.coords(), entry);
            assert_eq!(p.advance(dx, dy, 1.0, b, 1), Some(back));
        }
    }

    #[test]
    fn scales_parallel_coordinate_and_preserves_subpixel_motion() {
        let b = ScreenBounds { x: -3840, y: -500, width: 3840, height: 2160 };
        let mut p = RemotePointer::enter(Edge::Right, b, -1, 580, 1920, 1080);
        assert_eq!(p.coords(), (0.0, fraction(540, 1080)));
        for _ in 0..4 {
            assert_eq!(p.advance(1, 0, 0.25, b, 1), None);
        }
        assert_eq!(p.coords().0, fraction(1, 1920));
        assert_eq!(p.advance(-1, 0, 1.0, b, 1), None);
        assert_eq!(p.advance(-6, 0, 1.0, b, 1), Some((-6, 581)));
    }
}
