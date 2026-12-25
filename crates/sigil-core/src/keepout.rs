//! Keep-out areas: regions where tracks and / or vias are not allowed.

use crate::{
    board::LayerId,
    geom::{Point, Rect, point_in_polygon, segment_distance},
    rules::DesignRules,
    units::Nm,
};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// An area routed copper must stay out of, with the board's default clearance (as
/// Freerouting treats DSN keep-outs) or, around a cut-out, the edge clearance, around a hole the
/// hole clearance. Pads are placement and are not affected.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Keepout {
    /// Polygon, closed implicitly. Two points are a segment and one is a point: with
    /// `grow` these make a capsule and a disc.
    pub outline: Vec<Point>,
    /// Polygons cut out of the area (copper is allowed inside them).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub holes: Vec<Vec<Point>>,
    /// The area is grown by this much on all sides.
    #[cfg_attr(feature = "serde", serde(default))]
    pub grow: Nm,
    /// Layers it applies to; empty = all.
    #[cfg_attr(feature = "serde", serde(default))]
    pub layers: Vec<LayerId>,
    /// Keeps tracks out.
    #[cfg_attr(feature = "serde", serde(default = "yes"))]
    pub tracks: bool,
    /// Keeps vias out.
    #[cfg_attr(feature = "serde", serde(default = "yes"))]
    pub vias: bool,
    /// The area is a hole in the board (a cut-out): copper keeps the edge clearance from it.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    pub cutout: bool,
    /// The area is a drilled hole without copper: `hole_clearance` counts, where it is known, and
    /// at least this much, which the hole asks for itself (0 = nothing).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub hole: Option<Nm>,
}

#[cfg(feature = "serde")]
fn yes() -> bool {
    true
}

impl Keepout {
    /// The distance that tracks and vias keep from the area.
    pub fn clearance(&self, rules: &DesignRules) -> Nm {
        if self.cutout {
            rules.edge_clearance
        } else if let Some(own) = self.hole.filter(|_| rules.hole_clearance > 0) {
            rules.hole_clearance.max(own)
        } else {
            rules.clearance.max(self.hole.unwrap_or(0))
        }
    }

    pub fn on_layer(&self, l: LayerId) -> bool {
        self.layers.is_empty() || self.layers.contains(&l)
    }

    /// Bounding box, `grow` included. `None` if the outline is empty.
    pub fn bbox(&self) -> Option<Rect> {
        let &first = self.outline.first()?;
        let mut r = Rect::new(first, first);
        for p in &self.outline {
            r.min = Point::new(r.min.x.min(p.x), r.min.y.min(p.y));
            r.max = Point::new(r.max.x.max(p.x), r.max.y.max(p.y));
        }
        Some(r.inflate(self.grow))
    }

    /// Distance from the segment `a`–`b` (`a == b`: a point) to the area; `<= 0` if they
    /// touch, infinite for an empty outline.
    pub fn distance(&self, a: Point, b: Point) -> f64 {
        let inside = point_in_polygon(a, &self.outline)
            && !self.holes.iter().any(|h| point_in_polygon(a, h));
        // If `a` is outside the area, the segment reaches it only across an edge.
        let d = if inside {
            0.0
        } else {
            std::iter::once(&self.outline)
                .chain(&self.holes)
                .flat_map(|ring| (0..ring.len()).map(|i| (ring[i], ring[(i + 1) % ring.len()])))
                .map(|(c, d)| segment_distance(a, b, c, d))
                .fold(f64::INFINITY, f64::min)
        };
        d - self.grow as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(lo: Nm, hi: Nm) -> Vec<Point> {
        vec![
            Point::new(lo, lo),
            Point::new(hi, lo),
            Point::new(hi, hi),
            Point::new(lo, hi),
        ]
    }

    #[test]
    fn distances() {
        let mut k = Keepout {
            outline: square(0, 100),
            holes: vec![square(20, 80)],
            grow: 0,
            layers: vec![],
            tracks: true,
            vias: true,
            cutout: false,
            hole: None,
        };
        let p = Point::new;
        assert_eq!(k.distance(p(10, 10), p(10, 10)), 0.0);
        assert_eq!(k.distance(p(50, 50), p(50, 50)), 30.0);
        assert_eq!(k.distance(p(130, 50), p(130, 50)), 30.0);
        // Both ends outside, the middle crosses it.
        assert_eq!(k.distance(p(-50, 10), p(150, 10)), 0.0);
        k.grow = 5;
        assert_eq!(k.distance(p(130, 50), p(130, 50)), 25.0);
        // One point + grow = a disc.
        (k.outline, k.holes, k.grow) = (vec![p(0, 0)], vec![], 10);
        assert_eq!(k.distance(p(30, 40), p(30, 40)), 40.0);
    }
}
