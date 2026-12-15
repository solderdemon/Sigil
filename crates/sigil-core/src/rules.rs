use crate::units::{Nm, mm};

/// Board-wide design rules. Per-net-class rules come later (see ROADMAP).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DesignRules {
    pub track_width: Nm,
    pub clearance: Nm,
    pub via_diameter: Nm,
    pub via_drill: Nm,
    /// Minimum gap from routed copper (tracks, vias) to the board edge.
    #[cfg_attr(feature = "serde", serde(default = "default_edge_clearance"))]
    pub edge_clearance: Nm,
    /// Minimum gap between the walls of two drilled holes (vias), any nets.
    #[cfg_attr(feature = "serde", serde(default = "default_hole_to_hole"))]
    pub hole_to_hole: Nm,
    /// Minimum via ring: `(diameter - drill) / 2`.
    #[cfg_attr(feature = "serde", serde(default = "default_annular_ring"))]
    pub min_annular_ring: Nm,
}

/// Copper to board edge. Specctra DSN has no such rule; 0.3 mm is the usual minimum of
/// low-cost fabs for routed (milled) edges, KiCad's default is 0.5 mm.
pub fn default_edge_clearance() -> Nm {
    mm(0.3)
}

/// Drill wall to drill wall; low-cost fabs ask for 0.2–0.25 mm.
pub fn default_hole_to_hole() -> Nm {
    mm(0.25)
}

/// Via annular ring; low-cost fabs ask for 0.1–0.15 mm.
pub fn default_annular_ring() -> Nm {
    mm(0.1)
}

impl Default for DesignRules {
    /// Conservative values most fabs accept.
    fn default() -> Self {
        Self {
            track_width: mm(0.2),
            clearance: mm(0.2),
            via_diameter: mm(0.6),
            via_drill: mm(0.3),
            edge_clearance: default_edge_clearance(),
            hole_to_hole: default_hole_to_hole(),
            min_annular_ring: default_annular_ring(),
        }
    }
}
