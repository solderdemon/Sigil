//! Geometric post-pass on routed copper: 45° corners and straightened staircases.
//!
//! Grid routes are orthogonal polylines through cell centres: every turn is a 90° corner
//! and diagonal runs become staircases. This pass rewrites them as octilinear copper
//! (0°/45°/90°) where that is shorter and keeps clearance, measured on the real shapes
//! with [`ClearanceIndex`] (the same distances as the DRC). Freerouting's z80 has 30 % of
//! its length on diagonals; the grid router has none.
//!
//! Per net and layer the tracks form a graph. Points that must stay where they are —
//! track ends of degree ≠ 2 (pads, T-junctions), vias and pad centres of the net — split
//! it into *chains* (paths whose inner points have degree 2). Before that every segment
//! is cut at such points lying on its interior (a branch that starts mid-segment), so a
//! chain never moves copper another item of the net depends on. Each chain is then
//! rewritten from its start: the farthest later vertex that an octilinear connection
//! (one 45° leg and one straight leg, in either order) reaches shorter than the chain and
//! clear of other nets replaces the vertices in between; remaining 90° corners are cut by
//! the largest 45° chamfer that fits. Joints never turn by more than 90° (no acute angles),
//! also against the other tracks at a chain's fixed ends (T-junctions, vias), unless the
//! end lies in a pad of the net (pad copper fills the wedge).
//! Only *new* segments need a clearance check: what is left of an old one lies inside it.

use std::collections::{HashMap, HashSet};

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via, drc::ClearanceIndex};

/// Tracks of one net on one layer, with its fixed points.
type Group = ((NetId, LayerId), Vec<Track>, HashSet<Point>);

/// What [`smooth`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmoothStats {
    pub chains: usize,
    /// Chains whose geometry changed.
    pub rewritten: usize,
    pub length_before: Nm,
    pub length_after: Nm,
}

/// Rewrite `tracks` (copper of a routing result, not yet on `board`) with 45° geometry.
/// `board` holds the pads and any copper that was there before routing; `vias` are the
/// result's vias. Connectivity is preserved and no clearance is reduced below the rules.
/// Tracks on `frozen` layers stay as they are.
pub fn smooth(
    board: &Board,
    tracks: &mut Vec<Track>,
    vias: &[Via],
    frozen: &[LayerId],
) -> SmoothStats {
    let mut stats = SmoothStats {
        length_before: sigil_core::board::tracks_length(tracks),
        ..Default::default()
    };
    // Fixed points per net and layer: vias and pad centres.
    let mut pins: HashMap<(NetId, LayerId), HashSet<Point>> = HashMap::new();
    let mut pad_copper: HashMap<(NetId, LayerId), Vec<&sigil_core::Pad>> = HashMap::new();
    for v in vias {
        for l in v.from.0.min(v.to.0)..=v.from.0.max(v.to.0) {
            pins.entry((v.net, LayerId(l))).or_default().insert(v.at);
        }
    }
    for p in &board.pads {
        if let Some(n) = p.net {
            for &l in &p.layers {
                pins.entry((n, l)).or_default().insert(p.at);
                pad_copper.entry((n, l)).or_default().push(p);
            }
        }
    }
    let mut groups: HashMap<(NetId, LayerId), Vec<Track>> = HashMap::new();
    for t in tracks.drain(..).filter(|t| t.start != t.end) {
        groups.entry((t.net, t.layer)).or_default().push(t);
    }
    let mut keys: Vec<_> = groups.keys().copied().collect();
    keys.sort_unstable_by_key(|&(n, l)| (n.0, l.0));

    // Split segments at fixed points and track ends on their interior.
    let mut groups: Vec<Group> = keys
        .into_iter()
        .map(|key| {
            let ts = groups.remove(&key).unwrap_or_default();
            let fixed = pins.remove(&key).unwrap_or_default();
            let mut cut: Vec<Point> = fixed.iter().copied().collect();
            cut.extend(ts.iter().flat_map(|t| [t.start, t.end]));
            cut.sort_unstable_by_key(|p| (p.x, p.y));
            cut.dedup();
            let ts = ts.into_iter().flat_map(|t| split(t, &cut)).collect();
            (key, ts, fixed)
        })
        .collect();

    let mut index = ClearanceIndex::new(board);
    let mut ids: Vec<Vec<usize>> = Vec::new();
    for (_, ts, _) in &groups {
        ids.push(ts.iter().map(|t| index.insert_track(t)).collect());
    }
    for v in vias {
        index.insert_via(v);
    }

    for (g, (key, ts, fixed)) in groups.iter_mut().enumerate() {
        if frozen.contains(&key.1) {
            tracks.append(ts);
            continue;
        }
        let copper = pad_copper.get(key).map_or(&[][..], |v| &v[..]);
        // As the DRC's acute-angle check: inside the real pad shape, not its bbox.
        let in_pad = |p: Point| {
            copper
                .iter()
                .any(|pad| pad.shape.distance(pad.at, p) <= 10.0)
        };
        let mut deg: HashMap<Point, u32> = HashMap::new();
        for t in ts.iter() {
            *deg.entry(t.start).or_default() += 1;
            *deg.entry(t.end).or_default() += 1;
        }
        // Where a necked-down track meets one of the net's width: each keeps its own.
        let mut widths: HashMap<Point, Nm> = HashMap::new();
        let mut steps: HashSet<Point> = HashSet::new();
        for t in ts.iter() {
            for p in [t.start, t.end] {
                if *widths.entry(p).or_insert(t.width) != t.width {
                    steps.insert(p);
                }
            }
        }
        // Points on an own pad stay: a path through a pad connects it there. So do points
        // on copper from before routing: new copper joins it exactly there.
        let &(net, layer) = &*key;
        let on_existing = |p: Point| {
            let near = |a, b, w: Nm| sigil_core::point_segment_distance(p, a, b) <= w as f64 / 2.0;
            let mut tracks = board.tracks.iter();
            tracks.any(|t| t.net == net && t.layer == layer && near(t.start, t.end, t.width))
                || (board.vias.iter()).any(|v| v.net == net && near(v.at, v.at, v.diameter))
        };
        let existing: HashSet<Point> = deg.keys().copied().filter(|&p| on_existing(p)).collect();
        let is_fixed = |p: &Point| {
            fixed.contains(p) || deg.get(p) != Some(&2) || existing.contains(p) || steps.contains(p)
        };
        let mut at: HashMap<Point, Vec<usize>> = HashMap::new();
        for (k, t) in ts.iter().enumerate() {
            at.entry(t.start).or_default().push(k);
            at.entry(t.end).or_default().push(k);
        }
        // Other end of every track at a fixed point, kept current as chains change: a new
        // first/last segment must not make an acute angle with (or lie on) another arm.
        let mut arms: HashMap<Point, Vec<Point>> = HashMap::new();
        for t in ts.iter() {
            for (p, q) in [(t.start, t.end), (t.end, t.start)] {
                if is_fixed(&p) && !in_pad(p) {
                    arms.entry(p).or_default().push(q);
                }
            }
        }
        let others = |arms: &HashMap<Point, Vec<Point>>, p: Point, own: Point| {
            let mut v = arms.get(&p).cloned().unwrap_or_default();
            if let Some(k) = v.iter().position(|&q| q == own) {
                v.swap_remove(k);
            }
            v
        };
        let mut used = vec![false; ts.len()];
        let mut out: Vec<Track> = Vec::new();
        let mut starts: Vec<Point> = at.keys().copied().filter(is_fixed).collect();
        starts.sort_unstable_by_key(|p| (p.x, p.y));
        for s in starts {
            for &k0 in &at[&s] {
                if used[k0] {
                    continue;
                }
                // Walk the chain s → … → next fixed point.
                let (mut pts, mut members, mut k, mut p) = (vec![s], vec![], k0, s);
                loop {
                    used[k] = true;
                    members.push(k);
                    let t = &ts[k];
                    p = if t.start == p { t.end } else { t.start };
                    pts.push(p);
                    if is_fixed(&p) {
                        break;
                    }
                    match at[&p].iter().find(|&&j| !used[j]) {
                        Some(&j) => k = j,
                        None => break,
                    }
                }
                stats.chains += 1;
                let proto = ts[k0].clone();
                let n = pts.len() - 1;
                let ends = Ends {
                    start: others(&arms, pts[0], pts[1]),
                    end: others(&arms, pts[n], pts[n - 1]),
                };
                let new = rewrite(&index, &proto, &merge_collinear(&pts), &ends);
                // The chain must still touch every own pad it touched (a segment may
                // cross a pad without a point on it).
                let touched = |pts: &[Point]| {
                    let mut v: Vec<usize> = pts
                        .windows(2)
                        .flat_map(|w| {
                            index.own_pads_touched(&Track {
                                start: w[0],
                                end: w[1],
                                ..proto.clone()
                            })
                        })
                        .collect();
                    v.sort_unstable();
                    v.dedup();
                    v
                };
                let keeps = || {
                    let after = touched(&new);
                    touched(&pts).iter().all(|p| after.binary_search(p).is_ok())
                };
                if new == pts || !keeps() {
                    out.extend(members.iter().map(|&m| ts[m].clone()));
                    continue;
                }
                stats.rewritten += 1;
                let m = new.len() - 1;
                for (p, old, now) in [(pts[0], pts[1], new[1]), (pts[n], pts[n - 1], new[m - 1])] {
                    if let Some(v) = arms.get_mut(&p)
                        && let Some(k) = v.iter().position(|&q| q == old)
                    {
                        v[k] = now;
                    }
                }
                for &m in &members {
                    index.remove(ids[g][m]);
                }
                for w in new.windows(2) {
                    let t = Track {
                        start: w[0],
                        end: w[1],
                        ..proto.clone()
                    };
                    index.insert_track(&t);
                    out.push(t);
                }
            }
        }
        // Closed loops of degree-2 points (no fixed point): left as they are.
        out.extend((0..ts.len()).filter(|&k| !used[k]).map(|k| ts[k].clone()));
        merge_in_pads(&mut out, in_pad);
        tracks.extend(out);
    }
    stats.length_after = sigil_core::board::tracks_length(tracks);
    stats
}

/// Deduplicate overlapping collinear same-width tracks and merge collinear tracks that
/// meet at a point inside an own pad: identical copper, fewer splits, and a straight
/// track passing through a pad no longer looks like two tracks ending at its rim.
fn merge_in_pads(tracks: &mut Vec<Track>, in_pad: impl Fn(Point) -> bool) {
    // Drop exact duplicates first (e.g. two chains leaving a pad along the same stub).
    let mut seen: HashSet<(Point, Point, Nm)> = HashSet::new();
    tracks.retain(|t| {
        let (a, b) = if (t.start.x, t.start.y) <= (t.end.x, t.end.y) {
            (t.start, t.end)
        } else {
            (t.end, t.start)
        };
        seen.insert((a, b, t.width))
    });
    let mut i = 0;
    while i < tracks.len() {
        let mut merged = false;
        for j in (i + 1)..tracks.len() {
            if tracks[i].width != tracks[j].width {
                continue;
            }
            let (a0, a1) = (tracks[i].start, tracks[i].end);
            let (b0, b1) = (tracks[j].start, tracks[j].end);
            let pair = if a1 == b0 && in_pad(a1) {
                Some((a0, a1, b1))
            } else if a1 == b1 && in_pad(a1) {
                Some((a0, a1, b0))
            } else if a0 == b0 && in_pad(a0) {
                Some((a1, a0, b1))
            } else if a0 == b1 && in_pad(a0) {
                Some((a1, a0, b0))
            } else {
                None
            };
            if let Some((u, p, v)) = pair
                && u != v
                && cross(u, p, v) == 0
                && dir(u, p) == dir(p, v)
            {
                tracks[i].start = u;
                tracks[i].end = v;
                tracks.remove(j);
                merged = true;
                break;
            }
        }
        if !merged {
            i += 1;
        }
    }
}

/// Cut `t` at every point of `cut` strictly inside it.
pub(crate) fn split(t: Track, cut: &[Point]) -> Vec<Track> {
    let (a, b) = (t.start, t.end);
    let (minx, maxx) = (a.x.min(b.x), a.x.max(b.x));
    let (miny, maxy) = (a.y.min(b.y), a.y.max(b.y));
    let mut inner: Vec<Point> = cut
        .iter()
        .copied()
        .filter(|&p| {
            p != a
                && p != b
                && (minx..=maxx).contains(&p.x)
                && (miny..=maxy).contains(&p.y)
                && cross(a, b, p) == 0
        })
        .collect();
    if inner.is_empty() {
        return vec![t];
    }
    inner.sort_unstable_by_key(|p| (p.x - a.x).abs() + (p.y - a.y).abs());
    let mut pts = vec![a];
    pts.extend(inner);
    pts.push(b);
    pts.windows(2)
        .map(|w| Track {
            start: w[0],
            end: w[1],
            ..t.clone()
        })
        .collect()
}

fn cross(a: Point, b: Point, p: Point) -> i128 {
    (b.x - a.x) as i128 * (p.y - a.y) as i128 - (b.y - a.y) as i128 * (p.x - a.x) as i128
}

fn dir(a: Point, b: Point) -> (i64, i64) {
    ((b.x - a.x).signum(), (b.y - a.y).signum())
}

pub(crate) fn len(a: Point, b: Point) -> f64 {
    ((b.x - a.x) as f64).hypot((b.y - a.y) as f64)
}

/// Drop inner points where the direction does not change.
pub(crate) fn merge_collinear(pts: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(pts.len());
    for &p in pts {
        if out.last() == Some(&p) {
            continue;
        }
        if out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            if cross(a, b, p) == 0 && dir(a, b) == dir(b, p) {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

/// Joint `a → b → c` turns by at most 90° (no acute angle).
pub(crate) fn not_acute(a: Point, b: Point, c: Point) -> bool {
    let (u, v) = ((b.x - a.x) as i128, (b.y - a.y) as i128);
    let (w, z) = ((c.x - b.x) as i128, (c.y - b.y) as i128);
    u * w + v * z >= 0
}

/// The two octilinear connections `a → b`: 45° leg first or straight leg first.
pub(crate) fn octilinear(a: Point, b: Point) -> [Vec<Point>; 2] {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let m = dx.abs().min(dy.abs());
    let diag = Point::new(a.x + dx.signum() * m, a.y + dy.signum() * m);
    let back = Point::new(b.x - dx.signum() * m, b.y - dy.signum() * m);
    [vec![a, diag, b], vec![a, back, b]].map(|v| merge_collinear(&v))
}

/// Other end points of the tracks at a chain's start and end (see `arms` in [`smooth`]).
struct Ends {
    start: Vec<Point>,
    end: Vec<Point>,
}

impl Ends {
    /// The first and last segment of `pts` make no acute angle with another arm.
    fn ok(&self, pts: &[Point]) -> bool {
        let n = pts.len() - 1;
        self.start.iter().all(|&q| not_acute(q, pts[0], pts[1]))
            && self.end.iter().all(|&q| not_acute(q, pts[n], pts[n - 1]))
    }
}

fn rewrite(index: &ClearanceIndex, proto: &Track, pts: &[Point], ends: &Ends) -> Vec<Point> {
    let seg = |a: Point, b: Point| Track {
        start: a,
        end: b,
        ..proto.clone()
    };
    let fits = |a: Point, b: Point| index.track_fits(&seg(a, b));
    let bad_entries = |poly: &[Point]| -> usize {
        poly.windows(2)
            .filter(|w| !index.pad_entry_ok(&seg(w[0], w[1])))
            .count()
    };
    let touched = |poly: &[Point]| -> Vec<usize> {
        let mut v: Vec<usize> = poly
            .windows(2)
            .flat_map(|w| index.own_pads_touched(&seg(w[0], w[1])))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let keeps_pads = |old: &[Point], new: &[Point]| -> bool {
        let before = touched(old);
        if before.is_empty() {
            return true;
        }
        let after = touched(new);
        before.iter().all(|p| after.binary_search(p).is_ok())
    };
    let n = pts.len() - 1;
    // Prefix lengths along the chain.
    let mut acc = vec![0.0; pts.len()];
    for i in 1..=n {
        acc[i] = acc[i - 1] + len(pts[i - 1], pts[i]);
    }
    let mut out = vec![pts[0]];
    let mut i = 0;
    while i < n {
        let mut taken = None;
        'far: for j in (i + 2..=n).rev() {
            // A chain that comes back to the same point: nothing to connect.
            if pts[i] == pts[j] {
                continue;
            }
            let old_bad = bad_entries(&pts[i..=j]);
            for cand in octilinear(pts[i], pts[j]) {
                let l: f64 = cand.windows(2).map(|w| len(w[0], w[1])).sum();
                let new_bad = bad_entries(&cand);
                if new_bad > old_bad {
                    continue;
                }
                let shorter = l < acc[j] - acc[i] - 1.0;
                let cleaner = new_bad < old_bad && l <= acc[j] - acc[i] + 1.0;
                if !shorter && !cleaner {
                    continue;
                }
                let joints = (out.len() < 2 || not_acute(out[out.len() - 2], pts[i], cand[1]))
                    && (j == n || not_acute(cand[cand.len() - 2], pts[j], pts[j + 1]))
                    && (i > 0 || ends.start.iter().all(|&q| not_acute(q, pts[0], cand[1])))
                    && (j < n
                        || ends
                            .end
                            .iter()
                            .all(|&q| not_acute(q, pts[n], cand[cand.len() - 2])));
                if joints
                    && cand.windows(2).all(|w| fits(w[0], w[1]))
                    && keeps_pads(&pts[i..=j], &cand)
                {
                    taken = Some((j, cand));
                    break 'far;
                }
            }
        }
        match taken {
            Some((j, cand)) => {
                out.extend_from_slice(&cand[1..]);
                i = j;
            }
            None => {
                out.push(pts[i + 1]);
                i += 1;
            }
        }
    }
    let mut pts = merge_collinear(&out);
    // Chamfer the remaining 90° corners.
    let mut k = 1;
    while k + 1 < pts.len() {
        let (a, v, b) = (pts[k - 1], pts[k], pts[k + 1]);
        let (u, w) = (dir(v, a), dir(v, b));
        let axis = |d: (i64, i64)| d.0 == 0 || d.1 == 0;
        if axis(u) && axis(w) && u.0 * w.0 + u.1 * w.1 == 0 {
            let max =
                ((a.x - v.x).abs() + (a.y - v.y).abs()).min((b.x - v.x).abs() + (b.y - v.y).abs());
            let old_bad = bad_entries(&[a, v, b]);
            for d in [max, max / 2, max / 4] {
                if d <= 0 {
                    break;
                }
                let p = Point::new(v.x + u.0 * d, v.y + u.1 * d);
                let q = Point::new(v.x + w.0 * d, v.y + w.1 * d);
                let local = merge_collinear(&[a, p, q, b]);
                if bad_entries(&local) > old_bad {
                    continue;
                }
                let mut cand = pts.clone();
                cand.splice(k..=k, [p, q]);
                let cand = merge_collinear(&cand);
                let lo = k.saturating_sub(2);
                let hi = (k + 3).min(cand.len());
                let joints =
                    cand[lo..hi].windows(3).all(|w| not_acute(w[0], w[1], w[2])) && ends.ok(&cand);
                if joints && fits(p, q) && keeps_pads(&[a, v, b], &local) {
                    pts = cand;
                    break;
                }
            }
        }
        k += 1;
    }
    // If a 135° bend still sits at the rim of a pad (overhanging on the 45° leg), slide
    // the bend slightly inward (same length) or outward past the rim so the track exits
    // the pad cleanly.
    let mut k = 1;
    while k + 1 < pts.len() {
        let (a, v, b) = (pts[k - 1], pts[k], pts[k + 1]);
        let old_bad = bad_entries(&[a, v, b]);
        if old_bad > 0 {
            let axis = |p: Point, q: Point| p.x == q.x || p.y == q.y;
            let diag = |p: Point, q: Point| (p.x - q.x).abs() == (p.y - q.y).abs() && p != q;
            let try_slide = |straight_first: bool| -> Option<Vec<Point>> {
                let (s_end, d_end) = if straight_first { (a, b) } else { (b, a) };
                let us = dir(v, s_end);
                let ud = dir(v, d_end);
                let len_s = (s_end.x - v.x).abs().max((s_end.y - v.y).abs());
                let len_d = (d_end.x - v.x).abs();
                for step in [100_000, 200_000, 300_000, 400_000] {
                    // Slide inward (along v → s_end) or outward (past v along s_end → v).
                    let candidates: [Option<(Point, Point)>; 2] = [
                        (step < len_s).then(|| {
                            (
                                Point::new(v.x + us.0 * step, v.y + us.1 * step),
                                Point::new(d_end.x + us.0 * step, d_end.y + us.1 * step),
                            )
                        }),
                        (step < len_d).then(|| {
                            let vp = Point::new(v.x - us.0 * step, v.y - us.1 * step);
                            let rem = len_d - step;
                            (vp, Point::new(vp.x + ud.0 * rem, vp.y + ud.1 * rem))
                        }),
                    ];
                    for (vp, bp) in candidates.into_iter().flatten() {
                        let repl = if straight_first { [vp, bp] } else { [bp, vp] };
                        let local = merge_collinear(&[a, repl[0], repl[1], b]);
                        if bad_entries(&local) >= old_bad {
                            continue;
                        }
                        let mut cand = pts.clone();
                        cand.splice(k..=k, repl);
                        let cand = merge_collinear(&cand);
                        let lo = k.saturating_sub(2);
                        let hi = (k + 4).min(cand.len());
                        let joints = cand[lo..hi].windows(3).all(|w| not_acute(w[0], w[1], w[2]))
                            && ends.ok(&cand);
                        if joints
                            && local.windows(2).all(|w| fits(w[0], w[1]))
                            && keeps_pads(&[a, v, b], &local)
                        {
                            return Some(cand);
                        }
                    }
                }
                None
            };
            let improved = if axis(a, v) && diag(v, b) {
                try_slide(true)
            } else if diag(a, v) && axis(v, b) {
                try_slide(false)
            } else {
                None
            };
            if let Some(cand) = improved {
                pts = cand;
            }
        }
        k += 1;
    }
    pts
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{PadShape, Rect, drc, mm};

    fn pad(x: f64, y: f64, net: u32) -> sigil_core::Pad {
        sigil_core::Pad {
            name: None,
            at: Point::new(mm(x), mm(y)),
            shape: PadShape::Rect {
                w: mm(1.0),
                h: mm(1.0),
            },
            layers: vec![LayerId(0)],
            net: Some(NetId(net)),
            drill: None,
            clearance: None,
        }
    }

    fn board(pads: Vec<sigil_core::Pad>) -> Board {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
            2,
        );
        for n in 1..=2 {
            b.nets.push(sigil_core::Net::new(NetId(n), format!("N{n}")));
        }
        b.pads = pads;
        b
    }

    fn polyline(pts: &[(f64, f64)]) -> Vec<Track> {
        pts.windows(2)
            .map(|w| Track {
                start: Point::new(mm(w[0].0), mm(w[0].1)),
                end: Point::new(mm(w[1].0), mm(w[1].1)),
                width: mm(0.2),
                layer: LayerId(0),
                net: NetId(1),
            })
            .collect()
    }

    /// Smooth `tracks` on `b` and check the result is DRC-clean and connected.
    fn smoothed(b: &Board, mut tracks: Vec<Track>) -> (Vec<Track>, SmoothStats) {
        let mut before = b.clone();
        before.tracks.clone_from(&tracks);
        assert!(drc::check(&before).is_clean(), "test input must be clean");
        let st = smooth(b, &mut tracks, &[], &[]);
        let mut after = b.clone();
        after.tracks.clone_from(&tracks);
        let r = drc::check(&after);
        assert!(r.is_clean(), "{r:?}");
        (tracks, st)
    }

    #[test]
    fn staircase_becomes_a_diagonal() {
        let b = board(vec![pad(2.0, 2.0, 1), pad(10.0, 10.0, 1)]);
        let stairs: Vec<(f64, f64)> = (0..16)
            .map(|i| (2.0 + ((i + 1) / 2) as f64, 2.0 + (i / 2) as f64))
            .chain([(10.0, 10.0)])
            .collect();
        let (tracks, st) = smoothed(&b, polyline(&stairs));
        assert_eq!(st.length_before, mm(16.0));
        let diag = (mm(8.0) as f64 * std::f64::consts::SQRT_2).round() as Nm;
        assert!((st.length_after - diag).abs() < 10, "{st:?}");
        assert_eq!(tracks.len(), 1);
    }

    #[test]
    fn frozen_layers_keep_their_tracks() {
        let b = board(vec![pad(2.0, 2.0, 1), pad(10.0, 10.0, 1)]);
        let old = polyline(&[(2.0, 2.0), (10.0, 2.0), (10.0, 10.0)]);
        let mut tracks = old.clone();
        smooth(&b, &mut tracks, &[], &[LayerId(0)]);
        assert_eq!(tracks, old);
    }

    /// Found on a real board (Freerouting's Issue1133 fixture): it used to panic.
    #[test]
    fn a_chain_that_returns_to_a_point_is_fine() {
        let b = board(vec![pad(2.0, 2.0, 1)]);
        let loop_ = [(2.0, 2.0), (6.0, 2.0), (6.0, 6.0), (2.0, 6.0), (2.0, 2.0)];
        let (tracks, _) = smoothed(&b, polyline(&loop_));
        assert!(tracks.iter().all(|t| t.start != t.end));
    }

    #[test]
    fn corners_keep_clear_of_other_nets() {
        // An L around another net's pad on the diagonal: the full shortcut is blocked,
        // the corner is still chamfered as far as clearance allows.
        let b = board(vec![pad(2.0, 2.0, 1), pad(10.0, 10.0, 1), pad(7.0, 4.0, 2)]);
        let (_, st) = smoothed(&b, polyline(&[(2.0, 2.0), (10.0, 2.0), (10.0, 10.0)]));
        assert!(st.length_after < mm(16.0), "{st:?}");
        assert!(st.length_after > mm(8.0) * 141 / 100, "{st:?}");
    }

    #[test]
    fn keeps_a_pad_the_chain_passes_over() {
        // Pad B is connected only because the track runs over it (off its centre, no
        // point there); a diagonal shortcut would drop it.
        let b = board(vec![pad(2.0, 2.0, 1), pad(6.0, 2.3, 1), pad(10.0, 10.0, 1)]);
        let (tracks, _) = smoothed(&b, polyline(&[(2.0, 2.0), (10.0, 2.0), (10.0, 10.0)]));
        assert!(tracks.iter().all(|t| t.start != t.end));
    }

    #[test]
    fn bend_at_pad_rim_is_smoothed_without_pad_entry() {
        // A 1.6 mm circular pad at (2, 2); track leaves centre to (2.75, 2) near the rim
        // and turns 90° north, overhanging the pad before smoothing.
        let mut p = pad(2.0, 2.0, 1);
        p.shape = PadShape::Circle { d: mm(1.6) };
        let b = board(vec![p, pad(2.75, 10.0, 1)]);
        let raw = polyline(&[(2.0, 2.0), (2.75, 2.0), (2.75, 10.0)]);
        let mut before = b.clone();
        before.tracks.clone_from(&raw);
        assert!(
            drc::check(&before)
                .issues
                .iter()
                .any(|i| i.kind == drc::IssueKind::PadEntry)
        );
        let (tracks, _) = smoothed(&b, raw);
        let mut after = b.clone();
        after.tracks = tracks;
        let r = drc::check(&after);
        assert_eq!(r.warnings(), 0, "{r:?}");
    }

    #[test]
    fn oblique_bend_at_pad_rim_slides_clear() {
        // A 2.4 × 1.6 mm pad at (6, 6); track goes straight west to the exact rim (4.8, 6)
        // then 45° NW to (3.2, 7.6), while another net blocks the 45°-first shortcut.
        let mut p = pad(6.0, 6.0, 1);
        p.shape = PadShape::RoundRect {
            w: mm(2.4),
            h: mm(1.6),
            r: mm(0.25),
        };
        let b = board(vec![p, pad(3.2, 7.6, 1), pad(5.0, 7.6, 2)]);
        let raw = polyline(&[(6.0, 6.0), (4.8, 6.0), (3.2, 7.6)]);
        let mut before = b.clone();
        before.tracks.clone_from(&raw);
        assert!(
            drc::check(&before)
                .issues
                .iter()
                .any(|i| i.kind == drc::IssueKind::PadEntry)
        );
        let (tracks, _) = smoothed(&b, raw);
        let mut after = b.clone();
        after.tracks = tracks;
        let r = drc::check(&after);
        assert_eq!(r.warnings(), 0, "{r:?}");
    }

    #[test]
    fn merges_collinear_tracks_through_pad_t_junction() {
        // Vertical track passing near the right rim of a 1.6 × 2.4 mm pad, split at a
        // T-junction with a horizontal stub from the pad centre.
        let mut p = pad(6.0, 6.0, 1);
        p.shape = PadShape::RoundRect {
            w: mm(1.6),
            h: mm(2.4),
            r: mm(0.8),
        };
        let b = board(vec![p, pad(6.75, 2.0, 1), pad(6.75, 10.0, 1)]);
        let mut raw = polyline(&[(6.75, 2.0), (6.75, 6.0), (6.75, 10.0)]);
        raw.extend(polyline(&[(6.0, 6.0), (6.75, 6.0)]));
        let (tracks, _) = smoothed(&b, raw);
        let mut after = b.clone();
        after.tracks = tracks;
        let r = drc::check(&after);
        assert!(r.is_clean(), "{r:?}");
        assert_eq!(r.warnings(), 0, "{r:?}");
    }
}
