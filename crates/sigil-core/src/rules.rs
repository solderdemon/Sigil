use crate::units::{Nm, mm};

/// Board-wide design rules. Per-net-class rules come later (see ROADMAP).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DesignRules {
    pub track_width: Nm,
    pub clearance: Nm,
    pub via_diameter: Nm,
    pub via_drill: Nm,
}

impl Default for DesignRules {
    /// Conservative values most fabs accept.
    fn default() -> Self {
        Self {
            track_width: mm(0.2),
            clearance: mm(0.2),
            via_diameter: mm(0.6),
            via_drill: mm(0.3),
        }
    }
}
