use crate::{
    geom::{Point, Rect},
    rules::DesignRules,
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
    /// Power/ground plane — not routed through by default.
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
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum PadShape {
    Rect { w: Nm, h: Nm },
    Circle { d: Nm },
}

impl PadShape {
    pub fn bbox(&self, at: Point) -> Rect {
        match *self {
            PadShape::Rect { w, h } => Rect::from_center(at, w, h),
            PadShape::Circle { d } => Rect::from_center(at, d, d),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Pad {
    pub at: Point,
    pub shape: PadShape,
    /// Layers the pad exists on. SMD = one layer, THT = all copper layers.
    pub layers: Vec<LayerId>,
    pub net: Option<NetId>,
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
    pub outline: Rect,
    pub layers: Vec<Layer>,
    pub nets: Vec<Net>,
    pub pads: Vec<Pad>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub tracks: Vec<Track>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub vias: Vec<Via>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub rules: DesignRules,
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
}
