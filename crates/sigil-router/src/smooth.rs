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
    let mut pad_boxes: HashMap<(NetId, LayerId), Vec<sigil_core::Rect>> = HashMap::new();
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
                pad_boxes
                    .entry((n, l))
                    .or_default()
                    .push(p.shape.bbox(p.at));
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
        let boxes = pad_boxes.get(key).map_or(&[][..], |v| &v[..]);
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
            fixed.contains(p)
                || deg.get(p) != Some(&2)
                || existing.contains(p)
                || steps.contains(p)
                || boxes.iter().any(|b| b.contains(*p))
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
        tracks.extend(out);
    }
    stats.length_after = sigil_core::board::tracks_length(tracks);
    stats
}

/// Cut `t` at every point of `cut` strictly inside it.
fn split(t: Track, cut: &[Point]) -> Vec<Track> {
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

fn len(a: Point, b: Point) -> f64 {
    ((b.x - a.x) as f64).hypot((b.y - a.y) as f64)
}

/// Drop inner points where the direction does not change.
fn merge_collinear(pts: &[Point]) -> Vec<Point> {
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
fn not_acute(a: Point, b: Point, c: Point) -> bool {
    let (u, v) = ((b.x - a.x) as i128, (b.y - a.y) as i128);
    let (w, z) = ((c.x - b.x) as i128, (c.y - b.y) as i128);
    u * w + v * z >= 0
}

/// The two octilinear connections `a → b`: 45° leg first or straight leg first.
fn octilinear(a: Point, b: Point) -> [Vec<Point>; 2] {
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
    let fits = |a: Point, b: Point| {
        index.track_fits(&Track {
            start: a,
            end: b,
            ..proto.clone()
        })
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
            for cand in octilinear(pts[i], pts[j]) {
                let l: f64 = cand.windows(2).map(|w| len(w[0], w[1])).sum();
                if l >= acc[j] - acc[i] - 1.0 {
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
                if joints && cand.windows(2).all(|w| fits(w[0], w[1])) {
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
            for d in [max, max / 2, max / 4] {
                if d <= 0 {
                    break;
                }
                let p = Point::new(v.x + u.0 * d, v.y + u.1 * d);
                let q = Point::new(v.x + w.0 * d, v.y + w.1 * d);
                let mut cand = pts.clone();
                cand.splice(k..=k, [p, q]);
                let cand = merge_collinear(&cand);
                let lo = k.saturating_sub(2);
                let hi = (k + 3).min(cand.len());
                let joints =
                    cand[lo..hi].windows(3).all(|w| not_acute(w[0], w[1], w[2])) && ends.ok(&cand);
                if joints && fits(p, q) {
                    pts = cand;
                    break;
                }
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
}
