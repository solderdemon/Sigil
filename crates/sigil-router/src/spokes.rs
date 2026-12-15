//! Post-pass: spokes for pads that other copper has cut off from a pour of their net.
//!
//! A pour on a signal layer is filled around the tracks, which may take the thermal spokes of
//! a pad ([`sigil_core::thermal`]). Where a pad is left with too few, its net gets what a
//! designer would draw:
//!
//! * a track that already leaves the pad across the pour is cut where it enters the copper.
//!   Nothing changes but that the joint has an end there, which is what KiCad looks for;
//! * else a short track from the pad into the pour, in a direction that is still free. It
//!   gets through gaps that the fill does not: the clearance of a track is smaller, and it
//!   can leave at any angle;
//! * where the copper around the pad is an island that tracks have cut off, a *bridge*: a
//!   short track from the pad across the island to the next copper of the pour that is
//!   joined to something, around corners if need be.
//!
//! Only copper of the pad's own net is added, and not where it would push back the pour of
//! another net, so no fill changes. A pad that cannot get all the spokes it needs is left
//! as it is: mostly on an island that foreign tracks close completely.

use std::collections::{HashMap, VecDeque};

use sigil_core::{
    Board, Fill, Nm, Point, Rect, Track, Via,
    board::tracks_length,
    drc::ClearanceIndex,
    mm,
    plane::MIN_FILL_WIDTH,
    thermal::{self, Live, MIN_SPOKES, Thermal},
};

/// Directions tried for a new spoke.
const DIRECTIONS: usize = 16;
/// Two spokes in directions closer than this (degrees) are one.
const MIN_ANGLE: f64 = 40.0;

/// Steps of the lattice on which bridges are searched.
const STEPS: [(i64, i64); 8] = [
    (1, 0),
    (0, 1),
    (-1, 0),
    (0, -1),
    (1, 1),
    (-1, 1),
    (-1, -1),
    (1, -1),
];

/// How far from the edge of the pad a new spoke may end: not a long track for a spoke.
fn max_reach() -> Nm {
    mm(2.5)
}

/// The same for a bridge.
fn max_bridge() -> Nm {
    mm(10.0)
}

/// Give the starved pads of `board` with `tracks` and `vias` their spokes; returns how many
/// pads that fixed. `board` holds the pads and the copper from before routing.
pub fn add_spokes(board: &Board, tracks: &mut Vec<Track>, vias: &[Via]) -> usize {
    if board.planes.iter().all(|p| board.is_plane_layer(p.layer)) {
        return 0;
    }
    let mut routed = board.clone();
    let before = routed.tracks.len();
    routed.tracks.extend(tracks.iter().cloned());
    routed.vias.extend(vias.iter().cloned());
    let fills = Fill::all(&routed);
    let live = Live::new(&routed, &fills);
    let mut index = ClearanceIndex::new(&routed);
    let mut fixed = 0;
    for t in thermal::thermals(&routed, &fills, &live) {
        // No tracks on a plane layer, not even these.
        if !t.is_starved() || board.is_plane_layer(fills[t.fill].layer) {
            continue;
        }
        let view = View {
            board: &routed,
            before,
            fills: &fills,
            live: &live,
            index: &index,
        };
        let Some((cuts, new)) = view.spokes_for(&t) else {
            continue;
        };
        for (i, p) in cuts {
            let (old, now) = (&routed.tracks[i], &mut tracks[i - before]);
            // Not if it was cut already, for the pad at its other end.
            if (now.start, now.end) == (old.start, old.end) {
                now.end = p;
                tracks.push(Track {
                    start: p,
                    ..old.clone()
                });
            }
        }
        for s in new {
            index.insert_track(&s);
            tracks.push(s);
        }
        fixed += 1;
    }
    fixed
}

/// The routed board while spokes are looked for.
struct View<'a> {
    board: &'a Board,
    /// The first tracks, so many, were there before routing and stay whole.
    before: usize,
    fills: &'a [Fill],
    live: &'a Live,
    index: &'a ClearanceIndex<'a>,
}

/// Tracks to cut, with the point, and new tracks.
type Change = (Vec<(usize, Point)>, Vec<Track>);

impl View<'_> {
    /// What gives the pad of `t` the spokes it needs.
    fn spokes_for(&self, t: &Thermal) -> Option<Change> {
        let Self { board, fills, .. } = *self;
        let fill = &fills[t.fill];
        let pad = &board.pads[t.pad];
        let on_pad = |p: Point| self.on_pad(t, p);
        let live = |p: Point| self.live.at(fills, t.fill, p);
        let angle = |p: Point| ((p.y - pad.at.y) as f64).atan2((p.x - pad.at.x) as f64);
        // Directions in which the pad has copper on this layer.
        let mut taken: Vec<f64> = t.spokes.iter().map(|&p| angle(p)).collect();
        let mut have = t.spokes.len() + t.shared + t.tracks.len();
        let mut cuts = Vec::new();
        for (i, track) in board.tracks.iter().enumerate() {
            if track.net != fill.net || track.layer != fill.layer {
                continue;
            }
            let (from, to) = match (on_pad(track.start), on_pad(track.end)) {
                (true, false) => (track.start, track.end),
                (false, true) => (track.end, track.start),
                _ => continue,
            };
            taken.push(angle(to));
            if i < self.before || t.tracks.contains(&i) {
                continue;
            }
            let entry = along(from, to, fill.step()).find(|&p| !on_pad(p) && live(p));
            if let Some(p) = entry {
                cuts.push((i, p));
                have += 1;
            }
        }
        if have >= MIN_SPOKES {
            return Some((cuts, Vec::new()));
        }

        let reach = half_side(pad) + max_reach();
        let mut free: Vec<(Nm, Track)> = Vec::new();
        for k in 0..DIRECTIONS {
            let a = std::f64::consts::TAU * k as f64 / DIRECTIONS as f64;
            let far = Point::new(
                pad.at.x + (a.cos() * reach as f64).round() as Nm,
                pad.at.y + (a.sin() * reach as f64).round() as Nm,
            );
            let end = along(pad.at, far, fill.step()).find(|&p| !on_pad(p) && live(p));
            if let Some(stub) = end.map(|end| self.track(t, pad.at, end)) {
                if self.fits(&stub) {
                    free.push((tracks_length(std::slice::from_ref(&stub)), stub));
                }
            }
        }
        free.sort_by_key(|f| f.0);
        let mut stubs = Vec::new();
        for (_, stub) in free {
            if have >= MIN_SPOKES {
                break;
            }
            let a = angle(stub.end);
            let apart = |&b: &f64| {
                let d = (a - b).abs();
                d.min(std::f64::consts::TAU - d) >= MIN_ANGLE.to_radians()
            };
            if taken.iter().all(apart) {
                taken.push(a);
                stubs.push(stub);
                have += 1;
            }
        }
        if have >= MIN_SPOKES {
            return Some((cuts, stubs));
        }

        if t.dead == 0 {
            return None;
        }
        // The island comes alive with the bridge, and so do the spokes into it.
        let (bridge, spoke) = self.bridge(t)?;
        let now = t.spokes.len() + t.shared + t.tracks.len() + t.dead + spoke as usize;
        (now >= MIN_SPOKES).then_some((Vec::new(), bridge))
    }

    /// Is `p` on the pad of `t` or in the near half of its thermal gap?
    fn on_pad(&self, t: &Thermal, p: Point) -> bool {
        let pad = &self.board.pads[t.pad];
        pad.shape.distance(pad.at, p) < self.board.rules.thermal_gap as f64 / 2.0
    }

    /// A track of the net of `t` on the layer of its fill.
    fn track(&self, t: &Thermal, start: Point, end: Point) -> Track {
        let fill = &self.fills[t.fill];
        Track {
            start,
            end,
            width: self.board.track_width_of(fill.net),
            layer: fill.layer,
            net: fill.net,
        }
    }

    /// Does `s` keep its clearance, and is it too far from the pours of other nets to push
    /// them back?
    fn fits(&self, s: &Track) -> bool {
        let r = &self.board.rules;
        let reach = s.width / 2 + r.plane_clearance.max(r.clearance) + MIN_FILL_WIDTH;
        let others = || {
            let foreign = |f: &&Fill| f.layer == s.layer && f.net != s.net;
            self.fills.iter().filter(foreign).any(|f| {
                let near = |p: Point| {
                    let area = Rect::from_center(p, 0, 0).inflate(reach);
                    !f.parts_in(area, |_| 0.0).is_empty()
                };
                near(s.start) || near(s.end) || along(s.start, s.end, reach).any(near)
            })
        };
        self.index.track_fits(s) && !others()
    }

    /// The shortest way from the pad of `t` across its island to another part of the fill that
    /// touches something, on a lattice, straightened; and whether it counts as a spoke of the pad itself.
    fn bridge(&self, t: &Thermal) -> Option<(Vec<Track>, bool)> {
        let fill = &self.fills[t.fill];
        let pad = &self.board.pads[t.pad];
        let reach = half_side(pad) + max_bridge();
        let step = 2 * fill.step();
        let point = |(x, y): (i64, i64)| Point::new(pad.at.x + x * step, pad.at.y + y * step);
        let mut from: HashMap<(i64, i64), (i64, i64)> = HashMap::from([((0, 0), (0, 0))]);
        let mut queue = VecDeque::from([(0, 0)]);
        let mut goal = None;
        let spokes = fill.spokes(pad, self.board.rules.thermal_gap);
        let island: Vec<usize> = spokes.into_iter().map(|s| s.0).collect();
        // Breadth first, straight steps before diagonal ones: near enough to the shortest
        // way, which is straightened anyway.
        while let Some(at) = queue.pop_front() {
            let p = point(at);
            let part = self.live.used_part(self.fills, t.fill, p);
            if part.is_some_and(|k| !island.contains(&k)) {
                goal = Some(at);
                break;
            }
            for (dx, dy) in STEPS {
                let next = (at.0 + dx, at.1 + dy);
                let q = point(next);
                let far = (q.x - pad.at.x).abs().max((q.y - pad.at.y).abs());
                if far > reach || from.contains_key(&next) || !self.fits(&self.track(t, p, q)) {
                    continue;
                }
                from.insert(next, at);
                queue.push_back(next);
            }
        }
        let mut at = goal?;
        let mut way = vec![point(at)];
        while at != (0, 0) {
            at = from[&at];
            way.push(point(at));
        }
        way.reverse();

        // From each corner straight to the farthest point of the way that can be reached
        // without a turn sharper than 90°.
        let mut corners = vec![way[0]];
        let mut k = 0;
        while k + 1 < way.len() {
            let last = corners.len().checked_sub(2).map(|i| corners[i]);
            let ok = |&j: &usize| {
                let (p, q) = (way[k], way[j]);
                let turn = last.is_none_or(|a| {
                    let x = (p.x - a.x) as i128 * (q.x - p.x) as i128;
                    x + (p.y - a.y) as i128 * (q.y - p.y) as i128 >= 0
                });
                turn && self.fits(&self.track(t, p, q))
            };
            k = (k + 1..way.len()).rev().find(ok)?;
            corners.push(way[k]);
        }
        // An end where the first piece enters the copper: what KiCad takes for a spoke.
        let entry = along(corners[0], corners[1], fill.step())
            .find(|&p| !self.on_pad(t, p) && fill.covers(p));
        let spoke = entry.is_some() || fill.covers(corners[1]);
        if let Some(p) = entry {
            corners.insert(1, p);
        }
        let tracks = corners.windows(2).map(|w| self.track(t, w[0], w[1]));
        Some((tracks.collect(), spoke))
    }
}

/// Half of the longer side of a pad.
fn half_side(pad: &sigil_core::Pad) -> Nm {
    let b = pad.shape.bbox(pad.at);
    b.width().max(b.height()) / 2
}

/// Points from `a` to `b`, at most `step` apart, without the ends.
fn along(a: Point, b: Point, step: Nm) -> impl Iterator<Item = Point> {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let n = (dx.hypot(dy) / step as f64).ceil() as i64;
    (1..n).map(move |i| {
        let f = i as f64 / n as f64;
        Point::new(a.x + (dx * f).round() as Nm, a.y + (dy * f).round() as Nm)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{LayerId, Net, NetId, Pad, PadShape, Plane};

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    fn wall(a: Point, b: Point) -> Track {
        Track {
            start: a,
            end: b,
            width: mm(0.2),
            layer: LayerId(0),
            net: NetId(2),
        }
    }

    /// A GND pad and a second one far away in a GND pour.
    fn board() -> Board {
        let mut b = Board::with_signal_layers(Rect::new(p(0.0, 0.0), p(30.0, 20.0)), 1);
        b.nets = vec![Net::new(NetId(1), "GND"), Net::new(NetId(2), "A")];
        b.pads = [(10.0, 10.0), (25.0, 10.0)]
            .map(|(x, y)| Pad {
                name: None,
                at: p(x, y),
                shape: PadShape::Rect {
                    w: mm(1.6),
                    h: mm(1.6),
                },
                layers: vec![LayerId(0)],
                net: Some(NetId(1)),
            })
            .to_vec();
        b.planes = vec![Plane {
            net: NetId(1),
            layer: LayerId(0),
            outline: vec![p(0.0, 0.0), p(30.0, 0.0), p(30.0, 20.0), p(0.0, 20.0)],
            holes: vec![],
        }];
        b
    }

    // Dangling walls are errors here, so the tests look at violations and warnings only.
    #[test]
    fn a_free_corner_gets_a_spoke() {
        // Three sides closed, the corners open.
        let walls = vec![
            wall(p(8.6, 9.5), p(8.6, 10.5)),
            wall(p(9.5, 8.6), p(10.5, 8.6)),
            wall(p(9.5, 11.4), p(10.5, 11.4)),
        ];
        let b = board();
        let mut tracks = walls.clone();
        assert_eq!(add_spokes(&b, &mut tracks, &[]), 1);
        assert_eq!(tracks.len(), walls.len() + 1);
        let mut routed = b;
        routed.tracks = tracks;
        let r = sigil_core::drc::check(&routed);
        assert!(r.violations.is_empty());
        assert_eq!(r.warnings(), 0, "{:?}", r.issues);
    }

    /// A ring of copper with a gap that a track fits through, but not the fill.
    fn ring(gap: f64) -> Vec<Track> {
        let (lo, hi) = (7.5, 12.5);
        vec![
            wall(p(lo, lo), p(hi, lo)),
            wall(p(hi, lo), p(hi, hi)),
            wall(p(hi, hi), p(lo + gap, hi)),
            wall(p(lo, hi), p(lo, lo)),
        ]
    }

    #[test]
    fn an_island_gets_a_bridge_through_a_gap() {
        let b = board();
        // Walls inside the ring leave the pad one spoke.
        let inner = [
            wall(p(8.6, 9.5), p(8.6, 10.5)),
            wall(p(9.5, 8.6), p(10.5, 8.6)),
            wall(p(11.4, 9.5), p(11.4, 10.5)),
        ];
        for (gap, fixed) in [(1.0, 1), (0.5, 0)] {
            let mut tracks = ring(gap);
            tracks.extend(inner.iter().cloned());
            let n = tracks.len();
            assert_eq!(add_spokes(&b, &mut tracks, &[]), fixed, "gap {gap}");
            assert_eq!(tracks.len() > n, fixed > 0);
            let mut routed = b.clone();
            routed.tracks = tracks;
            let r = sigil_core::drc::check(&routed);
            assert!(r.violations.is_empty(), "{:?}", r.violations);
            assert_eq!(r.warnings(), 1 - fixed, "{:?}", r.issues);
        }
    }

    #[test]
    fn pads_with_their_spokes_are_left_alone() {
        assert_eq!(add_spokes(&board(), &mut Vec::new(), &[]), 0);
    }
}
