use std::collections::BTreeMap;

use crate::{
    geom::{Point, Rect, point_in_polygon, segment_distance},
    keepout::Keepout,
    plane::Plane,
    rules::{DesignRules, ViaSize},
    units::Nm,
};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct LayerId(pub u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct NetId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum LayerKind {
    Signal,
    /// Power/ground plane: vias pass, tracks are not allowed.
    Plane,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Layer {
    pub id: LayerId,
    pub name: String,
    pub kind: LayerKind,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Net {
    pub id: NetId,
    pub name: String,
    /// Net-class override of `DesignRules::track_width`.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub track_width: Option<Nm>,
    /// Net-class override of `DesignRules::clearance`.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub clearance: Option<Nm>,
    /// Net-class override of `DesignRules::via_diameter` and `via_drill`.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub via: Option<ViaSize>,
    /// What the net is for ([`crate::intent`]): supplies get wider tracks where there is room.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "crate::NetRole::is_signal")
    )]
    pub role: crate::NetRole,
}

impl Net {
    pub fn new(id: NetId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            track_width: None,
            clearance: None,
            via: None,
            role: Default::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum PadShape {
    Rect {
        w: Nm,
        h: Nm,
    },
    Circle {
        d: Nm,
    },
    /// Axis-aligned rectangle with corner radius `r` (`0 < r <= min(w, h) / 2`).
    /// Covers KiCad's rounded rectangles and ovals (`r = min(w, h) / 2`).
    RoundRect {
        w: Nm,
        h: Nm,
        r: Nm,
    },
    /// Any other pad: off-centre, turned by odd angles or irregular. `points` (relative to
    /// the pad's position, not empty) are a polygon, closed implicitly; the copper is that
    /// area grown by `grow` with round corners. Two points are an oval, one is a disc.
    Polygon {
        points: Vec<Point>,
        #[cfg_attr(feature = "serde", serde(default))]
        grow: Nm,
    },
}

impl PadShape {
    pub fn bbox(&self, at: Point) -> Rect {
        match self {
            &PadShape::Rect { w, h } | &PadShape::RoundRect { w, h, .. } => {
                Rect::from_center(at, w, h)
            }
            &PadShape::Circle { d } => Rect::from_center(at, d, d),
            PadShape::Polygon { points, grow } => {
                let mut r = match points.first() {
                    Some(&p) => Rect::new(p, p),
                    None => Rect::default(),
                };
                for p in points {
                    r.min = Point::new(r.min.x.min(p.x), r.min.y.min(p.y));
                    r.max = Point::new(r.max.x.max(p.x), r.max.y.max(p.y));
                }
                Rect::new(
                    Point::new(at.x + r.min.x, at.y + r.min.y),
                    Point::new(at.x + r.max.x, at.y + r.max.y),
                )
                .inflate(*grow)
            }
        }
    }

    /// Euclidean distance from `p` to the copper of this shape centred at `at`
    /// (`0` inside).
    pub fn distance(&self, at: Point, p: Point) -> f64 {
        let (w, h, r) = match self {
            &PadShape::Rect { w, h } => (w, h, 0),
            &PadShape::RoundRect { w, h, r } => (w, h, r),
            &PadShape::Circle { d } => (d, d, d / 2),
            PadShape::Polygon { points, grow } => {
                let q = Point::new(p.x - at.x, p.y - at.y);
                if point_in_polygon(q, points) {
                    return 0.0;
                }
                let d = (0..points.len())
                    .map(|i| segment_distance(q, q, points[i], points[(i + 1) % points.len()]))
                    .fold(f64::INFINITY, f64::min);
                return (d - *grow as f64).max(0.0);
            }
        };
        // Distance to the core rectangle (shrunk by r), minus r.
        let dx = ((p.x - at.x).abs() - (w / 2 - r)).max(0) as f64;
        let dy = ((p.y - at.y).abs() - (h / 2 - r)).max(0) as f64;
        (dx.hypot(dy) - r as f64).max(0.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Pad {
    /// `REF-PIN`, e.g. `U1-14`. Optional, for diagnostics and file export.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub name: Option<String>,
    pub at: Point,
    pub shape: PadShape,
    /// Layers the pad exists on. SMD = one layer, THT = all copper layers.
    pub layers: Vec<LayerId>,
    pub net: Option<NetId>,
    /// Diameter of the plated hole of a through-hole pad (the larger side of a slot), if
    /// the input says. A Specctra DSN does not; `.kicad_pcb` does. `None` on SMD pads and
    /// wherever unknown: then the router assumes the largest hole the pad's ring allows.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub drill: Option<Nm>,
    /// Distance that tracks and vias of other nets keep from this pad where that is more than
    /// the nets ask for: a rule of the pad or its footprint, room for the solder mask or for the
    /// hole. A Specctra DSN does not carry it.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub clearance: Option<Nm>,
}

impl Pad {
    /// How far the pad's box reaches from its position in the direction `(dx, dy)` along an
    /// axis (one is 0, the other 1 or -1).
    pub fn reach(&self, (dx, dy): (Nm, Nm)) -> Nm {
        let b = self.shape.bbox(self.at);
        match (dx, dy) {
            (1.., _) => b.max.x - self.at.x,
            (..=-1, _) => self.at.x - b.min.x,
            (_, 1..) => b.max.y - self.at.y,
            _ => self.at.y - b.min.y,
        }
    }

    /// The largest [`Self::reach`] of the four directions.
    pub fn max_reach(&self) -> Nm {
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .map(|d| self.reach(d))
            .into_iter()
            .fold(0, Nm::max)
    }

    /// Centre distance below which a via with a `via_drill` hole is closer than
    /// `hole_to_hole` to this pad's hole; `None` if the pad's drill is unknown.
    pub fn hole_reach(&self, via_drill: Nm, hole_to_hole: Nm) -> Option<Nm> {
        self.drill.map(|d| (d + via_drill) / 2 + hole_to_hole)
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Track {
    pub start: Point,
    pub end: Point,
    pub width: Nm,
    pub layer: LayerId,
    pub net: NetId,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Via {
    pub at: Point,
    pub diameter: Nm,
    pub drill: Nm,
    /// Through-hole vias span all layers; blind/buried come later.
    pub from: LayerId,
    pub to: LayerId,
    pub net: NetId,
}

/// The whole routing problem + (partial) solution.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Board {
    #[cfg_attr(feature = "serde", serde(default))]
    pub name: String,
    /// Bounding box of the board.
    pub outline: Rect,
    /// Exact board edge polygon (closed implicitly). Empty = use `outline`.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub boundary: Vec<Point>,
    /// Additional disjoint board edge polygons (e.g. panels with multiple outlines).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub extra_boundaries: Vec<Vec<Point>>,
    pub layers: Vec<Layer>,
    pub nets: Vec<Net>,
    pub pads: Vec<Pad>,
    /// Areas closed to tracks and / or vias.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub keepouts: Vec<Keepout>,
    /// Areas filled with copper of a net (zones). On a [`LayerKind::Plane`] layer the
    /// router connects the net to them; on a signal layer they only count in the DRC.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub planes: Vec<Plane>,
    /// Routed copper. What is here before routing is fixed: the router keeps it, routes
    /// around it and uses it to connect its own net.
    #[cfg_attr(feature = "serde", serde(default))]
    pub tracks: Vec<Track>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub vias: Vec<Via>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub rules: DesignRules,
    /// Set if the board came from EasyEDA, which wants its session written differently.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub easyeda: Option<EasyEda>,
}

/// What a session for EasyEDA needs besides the routing: lengths are in units of 10 mil, and
/// vias are called what they are called in the design.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct EasyEda {
    /// The round padstacks of the design that are vias, by name.
    pub vias: BTreeMap<String, ViaSize>,
}

impl Board {
    /// Empty board with `n` signal layers named F.Cu, In1.Cu, …, B.Cu.
    pub fn with_signal_layers(outline: Rect, n: u8) -> Self {
        assert!(n >= 1, "a board needs at least one copper layer");
        let layers = (0..n)
            .map(|i| Layer {
                id: LayerId(i),
                name: match i {
                    0 => "F.Cu".to_string(),
                    i if i == n - 1 => "B.Cu".to_string(),
                    i => format!("In{i}.Cu"),
                },
                kind: LayerKind::Signal,
            })
            .collect();
        Self {
            outline,
            layers,
            ..Default::default()
        }
    }

    pub fn pads_of(&self, net: NetId) -> impl Iterator<Item = &Pad> {
        self.pads.iter().filter(move |p| p.net == Some(net))
    }

    pub fn copper_layer_count(&self) -> usize {
        self.layers.len()
    }

    pub fn net(&self, id: NetId) -> Option<&Net> {
        self.nets.iter().find(|n| n.id == id)
    }

    pub fn track_width_of(&self, id: NetId) -> Nm {
        self.net(id)
            .and_then(|n| n.track_width)
            .unwrap_or(self.rules.track_width)
    }

    pub fn clearance_of(&self, id: NetId) -> Nm {
        self.net(id)
            .and_then(|n| n.clearance)
            .unwrap_or(self.rules.clearance)
    }

    /// The distance that copper of other nets keeps from `pad`, if it does not ask for more.
    pub fn pad_clearance(&self, pad: &Pad) -> Nm {
        pad.net
            .map_or(self.rules.clearance, |n| self.clearance_of(n))
            .max(pad.clearance.unwrap_or(0))
            .max(self.room_for_hole(pad))
    }

    /// What `hole_clearance` asks for around the copper of a pad with a round hole. Of a slot only
    /// the longer side is known: 0.
    fn room_for_hole(&self, pad: &Pad) -> Nm {
        let Some(drill) = pad.drill.filter(|_| self.rules.hole_clearance > 0) else {
            return 0;
        };
        let b = pad.shape.bbox(pad.at);
        let ring = (b.width().min(b.height()) - drill) / 2;
        if ring < 0 {
            0
        } else {
            self.rules.hole_clearance - ring
        }
    }

    /// The distance that copper of other nets keeps from `via`, if it does not ask for more.
    pub fn via_clearance(&self, via: &Via) -> Nm {
        let ring = (via.diameter - via.drill) / 2;
        self.clearance_of(via.net)
            .max(self.rules.hole_clearance - ring)
    }

    /// The via that the router uses for this net.
    pub fn via_of(&self, id: NetId) -> ViaSize {
        self.net(id).and_then(|n| n.via).unwrap_or(self.rules.via())
    }

    /// Total routed track length.
    pub fn track_length(&self) -> Nm {
        tracks_length(&self.tracks)
    }

    /// All board edge polygons (closed implicitly). Falls back to the 4 corners of `outline`
    /// when `boundary` has fewer than 3 vertices.
    pub fn boundaries(&self) -> Vec<Vec<Point>> {
        if self.boundary.len() >= 3 {
            let mut out = Vec::with_capacity(1 + self.extra_boundaries.len());
            out.push(self.boundary.clone());
            for b in &self.extra_boundaries {
                if b.len() >= 3 {
                    out.push(b.clone());
                }
            }
            out
        } else {
            let o = self.outline;
            vec![vec![
                o.min,
                Point::new(o.max.x, o.min.y),
                o.max,
                Point::new(o.min.x, o.max.y),
            ]]
        }
    }

    /// Whether `p` lies inside the board (any of its outline polygons, or `outline` if none).
    pub fn contains_point(&self, p: Point) -> bool {
        if self.boundary.len() >= 3 {
            crate::geom::point_in_polygon(p, &self.boundary)
                || self
                    .extra_boundaries
                    .iter()
                    .any(|b| b.len() >= 3 && crate::geom::point_in_polygon(p, b))
        } else {
            self.outline.contains(p)
        }
    }
}

/// Total length of `tracks`.
pub fn tracks_length(tracks: &[Track]) -> Nm {
    tracks
        .iter()
        .map(|t| {
            let (dx, dy) = ((t.end.x - t.start.x) as f64, (t.end.y - t.start.y) as f64);
            dx.hypot(dy).round() as Nm
        })
        .sum()
}
