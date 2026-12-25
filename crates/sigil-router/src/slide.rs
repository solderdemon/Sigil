//! Geometric post-pass: vias and T-junctions slide to where their arms are shorter.
//!
//! [`crate::smooth`] rewrites the copper between points that stay where they are: vias, pads and
//! T-junctions. The grid search puts those where the *Manhattan* length is least, and there the
//! cost is often the same over a whole area, while with 45° copper it is not. So here such a
//! point is moved, and all tracks that meet in it are laid again from the new place
//! to the farthest vertex of their old way that an octilinear connection reaches.
//!
//! The number of vias stays the same, and a point moves only if the copper gets shorter. New
//! copper is checked with the distances of the DRC ([`ClearanceIndex`]); it makes no acute
//! angles and leaves no pad that the old one touched.

use std::collections::{HashMap, HashSet};

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via, drc::ClearanceIndex, mm};

use crate::smooth::{len, merge_collinear, not_acute, octilinear, split};

/// Steps (µm) by which a point is moved, from coarse to fine.
const STEPS_UM: [i64; 6] = [1600, 800, 400, 200, 100, 50];
const DIRECTIONS: [(i64, i64); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];
/// Least gain (nm) for which a point is moved.
const MIN_GAIN: f64 = 20_000.0;
/// Ways kept per arm, to choose from where the shortest ones meet at an acute angle.
const WAYS: usize = 4;

/// What [`slide`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlideStats {
    /// Vias and T-junctions looked at, and how many of them moved.
    pub points: usize,
    pub moved: usize,
}

/// Tracks from a point to the next one that stays where it is.
struct Arm {
    layer: LayerId,
    width: Nm,
    /// From the point outwards.
    pts: Vec<Point>,
    members: Vec<usize>,
    /// Far ends of the other tracks at the last point, unless that is in a pad.
    beyond: Vec<Point>,
    /// Pads of the net that it touches, and those that it enters off-centre.
    pads: Vec<usize>,
    bad_entries: usize,
}

/// The tracks of one net while its points move.
struct NetCopper {
    net: NetId,
    tracks: Vec<Track>,
    ids: Vec<usize>,
    /// Pad centres of the net, per layer.
    pins: HashSet<(LayerId, Point)>,
}

/// Move the vias and T-junctions of a routing result (`tracks`, `vias`: not yet on `board`).
/// Tracks on `frozen` layers stay, and so do the points where they end and the nets in `stay`.
pub fn slide(
    board: &Board,
    tracks: &mut Vec<Track>,
    vias: &mut [Via],
    frozen: &[LayerId],
    stay: &HashSet<NetId>,
) -> SlideStats {
    let mut stats = SlideStats::default();
    let mut index = ClearanceIndex::new(board);
    let mut via_ids: Vec<usize> = vias.iter().map(|v| index.insert_via(v)).collect();
    let mut by_net: HashMap<NetId, Vec<Track>> = HashMap::new();
    for t in tracks.drain(..).filter(|t| t.start != t.end) {
        by_net.entry(t.net).or_default().push(t);
    }
    let mut nets: Vec<NetId> = by_net.keys().copied().collect();
    nets.sort_unstable();
    let mut copper: Vec<NetCopper> = Vec::new();
    for net in nets {
        let ts = by_net.remove(&net).unwrap_or_default();
        let pads = board.pads_of(net);
        let pins: HashSet<(LayerId, Point)> = pads
            .flat_map(|p| p.layers.iter().map(move |&l| (l, p.at)))
            .collect();
        // Every joint has to be an end of its tracks.
        let mut cuts: HashMap<LayerId, Vec<Point>> = HashMap::new();
        for t in &ts {
            cuts.entry(t.layer).or_default().extend([t.start, t.end]);
        }
        for (l, cut) in &mut cuts {
            cut.extend(vias.iter().filter(|v| v.net == net).map(|v| v.at));
            cut.extend(pins.iter().filter(|p| p.0 == *l).map(|p| p.1));
            cut.sort_unstable_by_key(|p| (p.x, p.y));
            cut.dedup();
        }
        let ts = ts.into_iter().flat_map(|t| {
            let cut = &cuts[&t.layer];
            split(t, cut)
        });
        let tracks: Vec<Track> = ts.collect();
        let ids = tracks.iter().map(|t| index.insert_track(t)).collect();
        copper.push(NetCopper {
            net,
            tracks,
            ids,
            pins,
        });
    }
    for c in copper.iter_mut().filter(|c| !stay.contains(&c.net)) {
        let of_net: Vec<usize> = (0..vias.len()).filter(|&i| vias[i].net == c.net).collect();
        for &i in &of_net {
            // Of vias in the same place none can go without the other.
            if of_net.iter().any(|&j| j != i && vias[j].at == vias[i].at) {
                continue;
            }
            let Some(arms) = c.arms(board, &index, vias, None, vias[i].at, frozen) else {
                continue;
            };
            let v = vias[i].clone();
            stats.points += 1;
            let found = best_place(
                v.at,
                &arms,
                |at| {
                    let others = vias.iter().enumerate().filter(|&(j, _)| j != i);
                    index.via_fits(&Via { at, ..v.clone() }, others.map(|(_, o)| o))
                },
                &index,
                c.net,
            );
            if let Some((at, ways)) = found {
                stats.moved += 1;
                index.remove(via_ids[i]);
                vias[i].at = at;
                via_ids[i] = index.insert_via(&vias[i]);
                c.lay(&mut index, &arms, &ways);
            }
        }
        for (layer, at) in c.junctions(vias) {
            // The moves so far may have changed what meets here.
            let Some(arms) = c.arms(board, &index, vias, Some(layer), at, frozen) else {
                continue;
            };
            if arms.len() < 3 {
                continue;
            }
            stats.points += 1;
            if let Some((_, ways)) = best_place(at, &arms, |_| true, &index, c.net) {
                stats.moved += 1;
                c.lay(&mut index, &arms, &ways);
            }
        }
    }
    tracks.extend(copper.into_iter().flat_map(|c| c.tracks));
    stats
}

impl NetCopper {
    /// Points without a via where three or more tracks of a layer meet.
    fn junctions(&self, vias: &[Via]) -> Vec<(LayerId, Point)> {
        let mut deg: HashMap<(LayerId, Point), u32> = HashMap::new();
        for t in &self.tracks {
            for p in [t.start, t.end] {
                *deg.entry((t.layer, p)).or_default() += 1;
            }
        }
        let has_via = |p: Point| vias.iter().any(|v| v.net == self.net && v.at == p);
        let mut out: Vec<(LayerId, Point)> = deg
            .into_iter()
            .filter(|&((_, p), n)| n >= 3 && !has_via(p))
            .map(|(k, _)| k)
            .collect();
        out.sort_unstable_by_key(|&(l, p)| (l.0, p.x, p.y));
        out
    }

    /// The tracks that meet in `at` (on `layer`, or on all for a via) up to the next points that
    /// stay; `None` if `at` itself has to stay.
    fn arms(
        &self,
        board: &Board,
        index: &ClearanceIndex,
        vias: &[Via],
        layer: Option<LayerId>,
        at: Point,
        frozen: &[LayerId],
    ) -> Option<Vec<Arm>> {
        let mut ends: HashMap<(LayerId, Point), Vec<usize>> = HashMap::new();
        for (k, t) in self.tracks.iter().enumerate() {
            ends.entry((t.layer, t.start)).or_default().push(k);
            ends.entry((t.layer, t.end)).or_default().push(k);
        }
        let on_pad = |l: Option<LayerId>, p: Point| {
            let mut pads = board.pads_of(self.net);
            pads.any(|d| {
                l.is_none_or(|l| d.layers.contains(&l)) && d.shape.distance(d.at, p) <= 10.0
            })
        };
        // Copper from before routing may end anywhere on the way.
        let on_existing = |p: Point| {
            let near = |a, b, w: Nm| sigil_core::point_segment_distance(p, a, b) <= w as f64 / 2.0;
            let mut tracks = board.tracks.iter();
            tracks.any(|t| t.net == self.net && near(t.start, t.end, t.width))
                || (board.vias.iter()).any(|v| v.net == self.net && near(v.at, v.at, v.diameter))
        };
        if on_pad(layer, at) || on_existing(at) {
            return None;
        }
        let other = |t: &Track, p: Point| if t.start == p { t.end } else { t.start };
        let stays = |l: LayerId, p: Point, width: Nm| {
            let here = &ends[&(l, p)];
            here.len() != 2
                || here.iter().any(|&k| self.tracks[k].width != width)
                || self.pins.contains(&(l, p))
                || vias.iter().any(|v| v.net == self.net && v.at == p)
                || on_existing(p)
        };
        let mut starts: Vec<(LayerId, usize)> = ends
            .iter()
            .filter(|((l, p), _)| *p == at && layer.is_none_or(|x| x == *l))
            .flat_map(|((l, _), ks)| ks.iter().map(|&k| (*l, k)))
            .collect();
        starts.sort_unstable_by_key(|&(l, k)| (l.0, k));
        let mut arms: Vec<Arm> = Vec::new();
        for (layer, first) in starts {
            if frozen.contains(&layer) {
                return None;
            }
            let width = self.tracks[first].width;
            let (mut pts, mut members, mut k) = (vec![at], Vec::new(), first);
            loop {
                members.push(k);
                let p = other(&self.tracks[k], pts[pts.len() - 1]);
                pts.push(p);
                if p == at {
                    return None; // A loop.
                }
                if stays(layer, p, width) {
                    break;
                }
                k = *ends[&(layer, p)].iter().find(|&&j| j != k)?;
            }
            let end = pts[pts.len() - 1];
            if arms
                .iter()
                .any(|a| a.layer == layer && a.pts.last() == Some(&end))
            {
                return None; // Two ways to the same point.
            }
            let beyond = if on_pad(Some(layer), end) {
                Vec::new()
            } else {
                let there = ends[&(layer, end)].iter().filter(|&&j| j != k);
                there.map(|&j| other(&self.tracks[j], end)).collect()
            };
            let (pads, bad_entries) = pads_of(index, &pts, self.net, layer, width);
            arms.push(Arm {
                layer,
                width,
                pts: merge_collinear(&pts),
                members,
                beyond,
                pads,
                bad_entries,
            });
        }
        (!arms.is_empty()).then_some(arms)
    }

    /// Put `ways` in place of `arms`.
    fn lay(&mut self, index: &mut ClearanceIndex, arms: &[Arm], ways: &[Vec<Point>]) {
        let gone: HashSet<usize> = arms
            .iter()
            .flat_map(|a| a.members.iter().copied())
            .collect();
        for &k in &gone {
            index.remove(self.ids[k]);
        }
        let mut k = 0;
        self.ids.retain(|_| (!gone.contains(&k), k += 1).0);
        k = 0;
        self.tracks.retain(|_| (!gone.contains(&k), k += 1).0);
        for (arm, way) in arms.iter().zip(ways) {
            for t in segments(way, self.net, arm.layer, arm.width) {
                self.ids.push(index.insert_track(&t));
                self.tracks.push(t);
            }
        }
    }
}

fn segments(
    pts: &[Point],
    net: NetId,
    layer: LayerId,
    width: Nm,
) -> impl Iterator<Item = Track> + '_ {
    pts.windows(2).map(move |w| Track {
        start: w[0],
        end: w[1],
        width,
        layer,
        net,
    })
}

/// Pads of the net that a way touches (sorted), and how many of its tracks enter one off-centre.
fn pads_of(
    index: &ClearanceIndex,
    pts: &[Point],
    net: NetId,
    layer: LayerId,
    width: Nm,
) -> (Vec<usize>, usize) {
    let (mut pads, mut bad) = (Vec::new(), 0);
    for t in segments(pts, net, layer, width) {
        pads.extend(index.own_pads_touched(&t));
        bad += usize::from(!index.pad_entry_ok(&t));
    }
    pads.sort_unstable();
    pads.dedup();
    (pads, bad)
}

fn length(pts: &[Point]) -> f64 {
    pts.windows(2).map(|w| len(w[0], w[1])).sum()
}

/// Length of the shortest 45° connection.
fn octile(a: Point, b: Point) -> f64 {
    let (dx, dy) = ((b.x - a.x).abs() as f64, (b.y - a.y).abs() as f64);
    dx.max(dy) + (std::f64::consts::SQRT_2 - 1.0) * dx.min(dy)
}

/// Where the arms of `from` are shortest, found by steps that get finer, and their ways there.
fn best_place(
    from: Point,
    arms: &[Arm],
    may: impl Fn(Point) -> bool,
    index: &ClearanceIndex,
    net: NetId,
) -> Option<(Point, Vec<Vec<Point>>)> {
    let start: f64 = arms.iter().map(|a| length(&a.pts)).sum();
    let mut best = (from, Vec::new(), start);
    let mut seen: HashSet<Point> = HashSet::from([from]);
    let mut attempt = |p: Point, best: &mut (Point, Vec<Vec<Point>>, f64)| {
        if !seen.insert(p) {
            return false;
        }
        let limit = best.2 - MIN_GAIN;
        // No way is shorter than the straight one to the end of the arm.
        let least = arms
            .iter()
            .map(|a| octile(p, a.pts[a.pts.len() - 1]))
            .sum::<f64>();
        if least > limit || !may(p) {
            return false;
        }
        match ways_from(p, arms, limit, index, net) {
            Some((ways, l)) => {
                *best = (p, ways, l);
                true
            }
            None => false,
        }
    };
    // Along the arms first: a way around an obstacle that no straight step finds.
    for a in arms {
        for &p in a.pts.iter().skip(1).take(4) {
            attempt(p, &mut best);
        }
    }
    for step in STEPS_UM {
        let step = mm(step as f64 / 1000.0);
        while DIRECTIONS.iter().fold(false, |any, &(dx, dy)| {
            let p = Point::new(best.0.x + dx * step, best.0.y + dy * step);
            attempt(p, &mut best) || any
        }) {}
    }
    (!best.1.is_empty()).then_some((best.0, best.1))
}

/// Ways for all arms from `p`, together shorter than `limit`, without acute angles.
fn ways_from(
    p: Point,
    arms: &[Arm],
    limit: f64,
    index: &ClearanceIndex,
    net: NetId,
) -> Option<(Vec<Vec<Point>>, f64)> {
    let mut options: Vec<Vec<(f64, Vec<Point>)>> = Vec::with_capacity(arms.len());
    let mut rest: f64 = arms.iter().map(|a| octile(p, a.pts[a.pts.len() - 1])).sum();
    for a in arms {
        rest -= octile(p, a.pts[a.pts.len() - 1]);
        let least: f64 = options.iter().map(|o| o[0].0).sum::<f64>() + rest;
        let ways = ways_of(p, a, limit - least, index, net);
        if ways.is_empty() {
            return None;
        }
        options.push(ways);
    }
    let mut chosen = Vec::new();
    let total = choose(p, arms, &options, limit, &mut chosen)?;
    let ways = chosen
        .iter()
        .zip(options)
        .map(|(&k, mut o)| o.swap_remove(k).1);
    Some((ways.collect(), total))
}

/// The first choice of one way per arm that fits together.
fn choose(
    p: Point,
    arms: &[Arm],
    options: &[Vec<(f64, Vec<Point>)>],
    limit: f64,
    chosen: &mut Vec<usize>,
) -> Option<f64> {
    let n = chosen.len();
    if n == options.len() {
        return Some(0.0);
    }
    for (k, (l, way)) in options[n].iter().enumerate() {
        let meets = |(m, &c): (usize, &usize)| {
            arms[m].layer != arms[n].layer || not_acute(options[m][c].1[1], p, way[1])
        };
        if *l > limit || !chosen.iter().enumerate().all(meets) {
            continue;
        }
        chosen.push(k);
        if let Some(more) = choose(p, arms, options, limit - l, chosen) {
            return Some(l + more);
        }
        chosen.pop();
    }
    None
}

/// The shortest ways of one arm from `p`, none longer than `limit`.
fn ways_of(
    p: Point,
    arm: &Arm,
    limit: f64,
    index: &ClearanceIndex,
    net: NetId,
) -> Vec<(f64, Vec<Point>)> {
    let pts = &arm.pts;
    let n = pts.len() - 1;
    let mut out: Vec<(f64, Vec<Point>)> = Vec::new();
    let mut rest = 0.0;
    // The later the old way is joined, the shorter.
    for j in (1..=n).rev() {
        if j < n {
            rest += len(pts[j], pts[j + 1]);
        }
        if rest > limit {
            break;
        }
        if p == pts[j] {
            // On the old way itself: what is left of it.
            if j < n {
                out.push((rest, pts[j..].to_vec()));
            }
            continue;
        }
        if rest + octile(p, pts[j]) > limit {
            continue;
        }
        for (i, lead) in octilinear(p, pts[j]).into_iter().enumerate() {
            if i == 1 && lead.len() == 2 {
                break; // Both are the same.
            }
            let before = lead[lead.len() - 2];
            let joint = if j < n {
                not_acute(before, pts[j], pts[j + 1])
            } else {
                arm.beyond.iter().all(|&q| not_acute(q, pts[n], before))
            };
            if !joint || !segments(&lead, net, arm.layer, arm.width).all(|t| index.track_fits(&t)) {
                continue;
            }
            let mut way = lead;
            way.extend_from_slice(&pts[j + 1..]);
            let way = merge_collinear(&way);
            let (pads, bad) = pads_of(index, &way, net, arm.layer, arm.width);
            if bad <= arm.bad_entries && arm.pads.iter().all(|d| pads.binary_search(d).is_ok()) {
                out.push((length(&way), way));
            }
        }
        if out.len() >= WAYS {
            break;
        }
    }
    out.retain(|w| w.0 <= limit);
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{Net, Pad, PadShape, Rect, drc};

    fn p(x: f64, y: f64) -> Point {
        Point::new(mm(x), mm(y))
    }

    fn pad(x: f64, y: f64, layer: u8, net: u32) -> Pad {
        Pad {
            name: None,
            at: p(x, y),
            shape: PadShape::Rect {
                w: mm(1.0),
                h: mm(1.0),
            },
            layers: vec![LayerId(layer)],
            net: Some(NetId(net)),
            drill: None,
            clearance: None,
        }
    }

    fn board(pads: Vec<Pad>) -> Board {
        let area = Rect::new(Point::new(0, 0), p(20.0, 20.0));
        let mut b = Board::with_signal_layers(area, 2);
        b.nets = (1..=2)
            .map(|n| Net::new(NetId(n), format!("N{n}")))
            .collect();
        b.pads = pads;
        b
    }

    fn track(a: Point, b: Point, layer: u8) -> Track {
        Track {
            start: a,
            end: b,
            width: mm(0.2),
            layer: LayerId(layer),
            net: NetId(1),
        }
    }

    fn via(b: &Board, at: Point) -> Via {
        let size = b.via_of(NetId(1));
        Via {
            at,
            diameter: size.diameter,
            drill: size.drill,
            from: LayerId(0),
            to: LayerId(1),
            net: NetId(1),
        }
    }

    /// [`slide`] on copper without faults: the length before and after, still without faults.
    fn slid(b: &Board, tracks: &[Track], vias: &[Via]) -> (Nm, Nm, Vec<Via>) {
        let clean = |tracks: &[Track], vias: &[Via]| {
            let mut b = b.clone();
            (b.tracks, b.vias) = (tracks.to_vec(), vias.to_vec());
            let r = drc::check(&b);
            assert!(r.is_clean() && r.issues.is_empty(), "{r:?}");
            sigil_core::board::tracks_length(tracks)
        };
        let before = clean(tracks, vias);
        let (mut tracks, mut vias) = (tracks.to_vec(), vias.to_vec());
        slide(b, &mut tracks, &mut vias, &[], &HashSet::new());
        (before, clean(&tracks, &vias), vias)
    }

    /// Two pads on different layers, joined around the corner of a rectangle.
    fn corner() -> (Board, Vec<Track>, Vec<Via>) {
        let b = board(vec![pad(2.0, 2.0, 0, 1), pad(14.0, 8.0, 1, 1)]);
        let at = p(14.0, 2.0);
        let tracks = vec![track(p(2.0, 2.0), at, 0), track(at, p(14.0, 8.0), 1)];
        let vias = vec![via(&b, at)];
        (b, tracks, vias)
    }

    #[test]
    fn a_via_leaves_its_corner() {
        let (b, tracks, vias) = corner();
        let (before, after, now) = slid(&b, &tracks, &vias);
        assert_eq!((before, now.len()), (mm(18.0), 1));
        let best = octile(p(2.0, 2.0), p(14.0, 8.0));
        assert!((after as f64) < best + mm(0.1) as f64, "{after} {best}");
    }

    #[test]
    fn a_via_keeps_clear_of_other_nets() {
        let (mut b, tracks, vias) = corner();
        // Copper of another net on both layers where the via would like to go.
        for (x, y) in [(8.0, 3.5), (10.0, 5.5), (12.0, 5.0), (6.0, 5.0)] {
            b.pads.extend([pad(x, y, 0, 2), pad(x, y, 1, 2)]);
        }
        let ids: Vec<usize> = (2..b.pads.len()).collect();
        ids.iter().for_each(|&i| b.pads[i].net = None);
        let (before, after, _) = slid(&b, &tracks, &vias);
        assert!(after < before);
    }

    #[test]
    fn a_junction_moves_to_the_middle() {
        let b = board(vec![
            pad(2.0, 2.0, 0, 1),
            pad(14.0, 2.0, 0, 1),
            pad(8.0, 12.0, 0, 1),
        ]);
        // The branch leaves far from the third pad.
        let at = p(3.5, 2.0);
        let tracks = vec![
            track(p(2.0, 2.0), at, 0),
            track(at, p(14.0, 2.0), 0),
            track(at, p(3.5, 12.0), 0),
            track(p(3.5, 12.0), p(8.0, 12.0), 0),
        ];
        let (before, after, _) = slid(&b, &tracks, &[]);
        assert_eq!(before, mm(26.5));
        assert!(after < mm(22.6), "{after}");
    }
}
