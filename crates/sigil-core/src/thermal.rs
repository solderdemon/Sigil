//! How pads are joined to the planes of their net: thermal spokes, counted as KiCad's DRC
//! does ("thermal relief connection to zone incomplete").
//!
//! A pad is *starved* when it is joined to a plane by fewer than [`MIN_SPOKES`]. These count:
//!
//! * the spokes the fill gives it ([`Fill::spokes`]) that end in *live* copper, a part of the
//!   fill that touches anything else of the net. A part with this pad only connects nothing;
//! * spokes that meet a spoke of a neighbouring pad of the net, between pads too close for
//!   the fill to pass;
//! * tracks of the net that touch the pad, *on any layer*, and whose next corner lies on
//!   copper of the fill, live or not ([`counts`]). This is KiCad's shortcut for "well connected anyway":
//!   it looks at the ends of a track only, neither at its layer nor at what it passes over.
//!
//! A pad without any spoke is no case for this rule: it is not meant to be joined there, and
//! whether it is connected at all is checked elsewhere.

use crate::{
    board::{Board, Track},
    drc::part_users,
    geom::{Point, point_segment_distance},
    plane::{Fill, spoke_point},
    units::{NM_PER_MM, Nm},
};

/// Spokes a pad must have (KiCad's default).
pub const MIN_SPOKES: usize = 2;

/// Width of a spoke (KiCad's default).
const SPOKE_WIDTH: Nm = NM_PER_MM / 2;

/// The joints between one pad and one fill of its net.
#[derive(Debug, Clone, PartialEq)]
pub struct Thermal {
    /// Index into `board.pads`.
    pub pad: usize,
    /// Index into the fills.
    pub fill: usize,
    /// Where the spokes into live copper end.
    pub spokes: Vec<Point>,
    /// Spokes into copper that touches nothing but this pad.
    pub dead: usize,
    /// Spokes that meet one of a neighbouring pad.
    pub shared: usize,
    /// Indices (into `board.tracks`) of the tracks that count as spokes.
    pub tracks: Vec<usize>,
}

impl Thermal {
    /// Spokes into live copper. When there are none, the dead ones count, as in KiCad: the pad
    /// is then connected in another way, or the connectivity check reports it.
    pub fn count(&self) -> usize {
        match self.spokes.len() + self.shared + self.tracks.len() {
            0 => self.dead,
            n => n,
        }
    }

    pub fn is_starved(&self) -> bool {
        self.count() < MIN_SPOKES
    }
}

/// How many items (pads, tracks, vias) touch each part of each fill. A part is *live* with
/// more than one.
pub struct Live(Vec<Vec<usize>>);

impl Live {
    pub fn new(board: &Board, fills: &[Fill]) -> Self {
        let mut users = part_users(board, fills).into_iter();
        let parts = |f: &Fill| users.by_ref().take(f.parts()).collect();
        Self(fills.iter().map(parts).collect())
    }

    /// Is there live copper of `fills[fill]` at `p`?
    pub fn at(&self, fills: &[Fill], fill: usize, p: Point) -> bool {
        fills[fill].part_at(p).is_some_and(|k| self.0[fill][k] > 1)
    }

    /// The part of `fills[fill]` at `p`, if anything of the net is on it.
    pub fn used_part(&self, fills: &[Fill], fill: usize, p: Point) -> Option<usize> {
        fills[fill].part_at(p).filter(|&k| self.0[fill][k] > 0)
    }
}

/// Does `t` count as a spoke between the pad `pad` of the board and `fills[fill]`? One end is
/// on the pad, or in its thermal gap so near that the track touches it. The other is on copper
/// of the fill, not just at its edge, where the samples are not exact, and not on a part that
/// nothing is joined to: KiCad removes those.
pub fn counts(
    board: &Board,
    fills: &[Fill],
    live: &Live,
    (pad, fill): (usize, usize),
    t: &Track,
) -> bool {
    let p = &board.pads[pad];
    if p.net != Some(t.net) || !p.layers.contains(&t.layer) {
        return false;
    }
    let gap = board.rules.thermal_gap;
    let near = |q| p.shape.distance(p.at, q);
    let (from, to) = if near(t.start) < gap as f64 / 2.0 {
        (t.start, t.end)
    } else {
        (t.end, t.start)
    };
    near(from) <= (t.width as f64 / 2.0).min(gap as f64 / 2.0)
        && live.used_part(fills, fill, to).is_some()
}

/// How many spokes of `board.pads[pad]` on the layer of `fill` end on a spoke of another pad
/// of the net instead of in the fill.
fn shared(board: &Board, fill: &Fill, pad: usize) -> usize {
    let gap = board.rules.thermal_gap;
    let p = &board.pads[pad];
    let on_spoke = |q: Point| {
        board.pads.iter().enumerate().any(|(k, o)| {
            let near = || o.shape.bbox(o.at).inflate(gap + SPOKE_WIDTH).contains(q);
            let meets = |d| {
                point_segment_distance(q, o.at, spoke_point(o, d, gap)) <= SPOKE_WIDTH as f64 / 2.0
            };
            k != pad
                && o.net == p.net
                && o.layers.contains(&fill.layer)
                && near()
                && (0..4).any(meets)
        })
    };
    (0..4)
        .map(|d| spoke_point(p, d, gap))
        .filter(|&q| !fill.covers(q) && on_spoke(q))
        .count()
}

/// Every pad with at least one spoke into a plane of its net, per plane.
pub fn thermals(board: &Board, fills: &[Fill], live: &Live) -> Vec<Thermal> {
    let mut out = Vec::new();
    for (f, fill) in fills.iter().enumerate() {
        let own: Vec<usize> = (0..board.tracks.len())
            .filter(|&i| board.tracks[i].net == fill.net)
            .collect();
        for (k, pad) in board.pads.iter().enumerate() {
            if pad.net != Some(fill.net) || !pad.layers.contains(&fill.layer) {
                continue;
            }
            let all = fill.spokes(pad, board.rules.thermal_gap);
            if all.is_empty() {
                continue;
            }
            let ends = all.iter().filter(|s| live.0[f][s.0] > 1).map(|s| s.1);
            let spokes: Vec<Point> = ends.collect();
            let joins = |&i: &usize| counts(board, fills, live, (k, f), &board.tracks[i]);
            out.push(Thermal {
                pad: k,
                fill: f,
                dead: all.len() - spokes.len(),
                spokes,
                shared: shared(board, fill, k),
                tracks: own.iter().copied().filter(joins).collect(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Net, NetId, Pad, PadShape, Plane, Rect, board::LayerId, units::mm};

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    fn track(net: u32, a: Point, b: Point) -> Track {
        Track {
            start: a,
            end: b,
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(net),
        }
    }

    /// Two square GND pads in a GND pour, 10 mm apart.
    fn board() -> Board {
        let mut b = Board::with_signal_layers(Rect::new(p(0.0, 0.0), p(20.0, 10.0)), 1);
        b.nets = vec![Net::new(NetId(1), "GND"), Net::new(NetId(2), "A")];
        let side: Nm = mm(1.6);
        b.pads = [5.0, 15.0]
            .map(|x| Pad {
                name: None,
                at: p(x, 5.0),
                shape: PadShape::Rect { w: side, h: side },
                layers: vec![LayerId(0)],
                net: Some(NetId(1)),
                drill: None,
                clearance: None,
            })
            .to_vec();
        b.planes = vec![Plane {
            net: NetId(1),
            layer: LayerId(0),
            outline: vec![p(0.0, 0.0), p(20.0, 0.0), p(20.0, 10.0), p(0.0, 10.0)],
            holes: vec![],
        }];
        b
    }

    fn first(b: &Board) -> Thermal {
        let fills = Fill::all(b);
        thermals(b, &fills, &Live::new(b, &fills)).swap_remove(0)
    }

    #[test]
    fn foreign_tracks_take_spokes_and_own_tracks_give_them() {
        let mut b = board();
        assert_eq!(first(&b).count(), 4);
        // Walls on three sides of the first pad.
        b.tracks = vec![
            track(2, p(3.5, 3.0), p(3.5, 7.0)),
            track(2, p(3.5, 3.0), p(6.5, 3.0)),
            track(2, p(3.5, 7.0), p(6.5, 7.0)),
        ];
        let t = first(&b);
        assert_eq!((t.spokes.len(), t.dead), (1, 0));
        assert!(t.is_starved());
        // A track of the net that passes over live copper counts only if it ends on some.
        b.tracks.push(track(1, p(5.0, 5.0), p(7.5, 5.5)));
        assert!(!first(&b).is_starved());
        b.tracks[3].end = p(15.0, 2.0);
        b.tracks.push(track(2, p(15.0, 1.0), p(15.0, 3.0)));
        assert!(first(&b).is_starved());
        // Nor if its end is near the pad and does not touch it.
        b.tracks.truncate(3);
        b.tracks.push(track(1, p(5.95, 5.0), p(7.5, 5.5)));
        assert!(first(&b).is_starved());
    }

    #[test]
    fn neighbours_share_a_spoke() {
        let mut b = board();
        b.pads[1].at = p(7.5, 5.0);
        let t = first(&b);
        assert_eq!((t.spokes.len(), t.shared), (3, 1));
    }

    #[test]
    fn copper_around_one_pad_only_is_dead() {
        let mut b = board();
        let c = [p(2.5, 2.5), p(7.5, 2.5), p(7.5, 7.5), p(2.5, 7.5)];
        b.tracks = (0..4).map(|i| track(2, c[i], c[(i + 1) % 4])).collect();
        let t = first(&b);
        assert_eq!((t.spokes.len(), t.dead, t.count()), (0, 4, 4));
    }
}
