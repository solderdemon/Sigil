//! `sigil-core` — the shared vocabulary of Sigil.
//!
//! Pure data + geometry. No I/O, no GPU, no threads: this crate must compile
//! for every target (native, wasm32) and stay cheap to depend on.
//!
//! All lengths are integer **nanometres** ([`Nm`]), same as KiCad internally.

pub mod board;
pub mod drc;
pub mod geom;
pub mod intent;
pub mod keepout;
pub mod plane;
pub mod quality;
pub mod rules;
pub mod thermal;
pub mod units;

pub use board::{Board, EasyEda, Layer, LayerId, LayerKind, Net, NetId, Pad, PadShape, Track, Via};
pub use geom::{Point, Rect, point_in_polygon, point_segment_distance, segment_distance};
pub use intent::NetRole;
pub use keepout::Keepout;
pub use plane::{Fill, Plane};
pub use rules::{DesignRules, ViaSize};
pub use units::{Nm, mm, to_mm};
