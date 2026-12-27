use serde::{Deserialize, Serialize};

/// Cardinal edge of a screen where the cursor can cross into a neighbor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Top => "Top",
            Self::Bottom => "Bottom",
        }
    }
}

/// A screen positioned on the logical grid (grid coordinates are in monitor units,
/// e.g. Server at `(0.0, 0.0)` and Client to its right at `(1.0, 0.0)`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenNode {
    pub name: String,
    pub is_server: bool,
    pub grid_x: f32,
    pub grid_y: f32,
    pub width: i32,
    pub height: i32,
}

/// Collection of arranged screens and neighbor resolution logic.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScreenLayout {
    pub nodes: Vec<ScreenNode>,
}

impl ScreenLayout {
    /// Creates a clean side-by-side layout with Server on the left and Client on the right.
    pub fn default_pair(server_name: &str, client_name: &str) -> Self {
        Self {
            nodes: vec![
                ScreenNode {
                    name: server_name.to_string(),
                    is_server: true,
                    grid_x: 0.0,
                    grid_y: 0.0,
                    width: 1920,
                    height: 1080,
                },
                ScreenNode {
                    name: client_name.to_string(),
                    is_server: false,
                    grid_x: 1.0,
                    grid_y: 0.0,
                    width: 1920,
                    height: 1080,
                },
            ],
        }
    }

    /// Ensures a node exists for `name`.
    ///
    /// If the default offline `"CLIENT-PC"` placeholder node is still present,
    /// it is seamlessly renamed/replaced in place so the very first real client
    /// immediately sits directly adjacent to the server at `(1.0, 0.0)`.
    pub fn ensure_client(&mut self, name: &str, width: i32, height: i32) {
        if let Some(node) = self.nodes.iter_mut().find(|n| !n.is_server && n.name.eq_ignore_ascii_case(name)) {
            node.name = name.to_owned();
            node.width = width;
            node.height = height;
            return;
        }
        if let Some(placeholder) = self
            .nodes
            .iter_mut()
            .find(|n| !n.is_server && n.name == "CLIENT-PC")
        {
            placeholder.name = name.to_string();
            placeholder.width = width;
            placeholder.height = height;
            return;
        }
        let max_x = self
            .nodes
            .iter()
            .map(|n| n.grid_x)
            .fold(0.0f32, f32::max);
        self.nodes.push(ScreenNode {
            name: name.to_string(),
            is_server: false,
            grid_x: max_x + 1.0,
            grid_y: 0.0,
            width,
            height,
        });
    }

    /// Updates or inserts the server node metadata.
    pub fn ensure_server(&mut self, name: &str, width: i32, height: i32) {
        if let Some(node) = self.nodes.iter_mut().find(|n| n.is_server) {
            node.name = name.to_string();
            node.width = width;
            node.height = height;
            return;
        }
        self.nodes.insert(
            0,
            ScreenNode {
                name: name.to_string(),
                is_server: true,
                grid_x: 0.0,
                grid_y: 0.0,
                width,
                height,
            },
        );
    }

    /// Finds the closest neighbor screen off `edge` from `from_name`.
    pub fn neighbor(&self, from_name: &str, edge: Edge) -> Option<&ScreenNode> {
        self.neighbor_matching(from_name, edge, |_| true)
    }

    /// Finds the closest neighbor screen off `edge` from `from_name` that satisfies `predicate`.
    /// Used by the server to skip offline placeholder nodes and route straight to connected clients.
    pub fn neighbor_matching<F>(
        &self,
        from_name: &str,
        edge: Edge,
        mut predicate: F,
    ) -> Option<&ScreenNode>
    where
        F: FnMut(&ScreenNode) -> bool,
    {
        let origin = self.nodes.iter().find(|n| n.name == from_name)?;

        self.nodes
            .iter()
            .filter(|n| n.name != from_name && predicate(n))
            .filter_map(|candidate| {
                let dx = candidate.grid_x - origin.grid_x;
                let dy = candidate.grid_y - origin.grid_y;
                let score = match edge {
                    Edge::Right if dx > 0.35 && dy.abs() < 0.75 => Some(dx + dy.abs() * 0.5),
                    Edge::Left if dx < -0.35 && dy.abs() < 0.75 => Some((-dx) + dy.abs() * 0.5),
                    Edge::Bottom if dy > 0.35 && dx.abs() < 0.75 => Some(dy + dx.abs() * 0.5),
                    Edge::Top if dy < -0.35 && dx.abs() < 0.75 => Some((-dy) + dx.abs() * 0.5),
                    _ => None,
                }?;
                Some((score, candidate))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, node)| node)
    }

    /// Finds which edge of `origin` connects to `target`, if adjacent.
    pub fn edge_between(&self, origin_name: &str, target_name: &str) -> Option<Edge> {
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            if let Some(n) = self.neighbor(origin_name, edge) {
                if n.name == target_name {
                    return Some(edge);
                }
            }
        }
        None
    }

    /// Maps a normalized crossing coordinate `(norm_x, norm_y)` cleanly onto the entry edge.
    pub fn entry_coords(exit_edge: Edge, norm_x: f32, norm_y: f32) -> (f32, f32) {
        let x = norm_x.clamp(0.0, 1.0);
        let y = norm_y.clamp(0.0, 1.0);
        match exit_edge {
            Edge::Right => (0.0, y),
            Edge::Left => (1.0, y),
            Edge::Bottom => (x, 0.0),
            Edge::Top => (x, 1.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_horizontal_neighbors() {
        let layout = ScreenLayout::default_pair("SERVER", "CLIENT");
        assert_eq!(layout.neighbor("SERVER", Edge::Right).unwrap().name, "CLIENT");
        assert_eq!(layout.neighbor("CLIENT", Edge::Left).unwrap().name, "SERVER");
        assert!(layout.neighbor("SERVER", Edge::Left).is_none());
    }

    #[test]
    fn replaces_default_placeholder_and_skips_offline_nodes() {
        let mut layout = ScreenLayout::default_pair("SERVER", "CLIENT-PC");
        layout.ensure_client("LAPTOP-1", 1920, 1080);
        assert_eq!(layout.nodes.len(), 2);
        assert_eq!(
            layout.neighbor("SERVER", Edge::Right).unwrap().name,
            "LAPTOP-1"
        );

        let mut layout2 = ScreenLayout::default_pair("SERVER", "OFFLINE-BOX");
        layout2.ensure_client("LIVE-PC", 1920, 1080);
        let online = layout2
            .neighbor_matching("SERVER", Edge::Right, |n| n.name == "LIVE-PC")
            .unwrap();
        assert_eq!(online.name, "LIVE-PC");
    }
}
