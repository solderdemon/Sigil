use crate::units::{Nm, mm};

/// Board-wide design rules. A [`crate::Net`] may override the track width, the clearance and
/// the via.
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
    /// Minimum gap between a drilled hole and copper of another net. 0 = no such rule, or not
    /// known: a DSN does not carry it.
    #[cfg_attr(feature = "serde", serde(default))]
    pub hole_clearance: Nm,
    /// Minimum via ring: `(diameter - drill) / 2`.
    #[cfg_attr(feature = "serde", serde(default = "default_annular_ring"))]
    pub min_annular_ring: Nm,
    /// Gap between a plane (zone) and copper of other nets, where the nets do not ask for
    /// more. A DSN does not carry it.
    #[cfg_attr(feature = "serde", serde(default = "default_plane_clearance"))]
    pub plane_clearance: Nm,
    /// Gap around a pad of the plane's own net, bridged by thermal spokes.
    #[cfg_attr(feature = "serde", serde(default = "default_thermal_gap"))]
    pub thermal_gap: Nm,
    /// Minimum allowed track width from the board's own rules (e.g. `.kicad_pro`),
    /// used as the default floor for fine-pitch escape neck-down when `RouteOptions::neck_width`
    /// is not set explicitly. A DSN does not carry it.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub min_track_width: Option<Nm>,
}

/// KiCad's default zone clearance. A plane that really has less only connects better.
pub fn default_plane_clearance() -> Nm {
    mm(0.5)
}

/// KiCad's default thermal relief gap.
pub fn default_thermal_gap() -> Nm {
    mm(0.5)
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

/// Copper and hole of a through via.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ViaSize {
    pub diameter: Nm,
    pub drill: Nm,
}

impl DesignRules {
    /// The via of nets that do not ask for another one.
    pub fn via(&self) -> ViaSize {
        ViaSize {
            diameter: self.via_diameter,
            drill: self.via_drill,
        }
    }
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
            hole_clearance: 0,
            min_annular_ring: default_annular_ring(),
            plane_clearance: default_plane_clearance(),
            thermal_gap: default_thermal_gap(),
            min_track_width: None,
        }
    }
}
