//! Post-pass on routed copper: merge vias of one net whose drills are too close.
//!
//! The grid search changes one layer per step, so on boards with more than two layers a
//! path that goes from layer 3 to layer 1 may take a one-cell jog on layer 2 between two
//! layer changes. That leaves two through vias a grid pitch apart: their drills overlap
//! (the DRC's `HoleSpacing`), which no fab can drill. A through via already joins every
//! layer, so one of the two is enough: the other is removed, the copper that ended at it
//! is extended to the kept via by a straight track on its layer, and the jog, now a stub,
//! is removed. New tracks are checked with [`ClearanceIndex`] (exact DRC distances).

use std::collections::HashSet;

use sigil_core::{Board, LayerId, Point, Track, Via, drc::ClearanceIndex, point_segment_distance};

/// Merge too-close vias of the same net in `vias` (with `tracks`, the result's copper not
/// yet on `board`). Returns the number of vias removed. Pairs that cannot be merged
/// without breaking clearance are left as they are (the DRC reports them).
pub fn merge_close_vias(board: &Board, tracks: &mut Vec<Track>, vias: &mut Vec<Via>) -> usize {
    let h2h = board.rules.hole_to_hole as f64;
    let mut failed: HashSet<(Point, Point)> = HashSet::new();
    let mut removed = 0;
    'search: loop {
        for i in 0..vias.len() {
            for j in i + 1..vias.len() {
                let (a, b) = (&vias[i], &vias[j]);
                if a.net != b.net || failed.contains(&(a.at, b.at)) {
                    continue;
                }
                let d = ((b.at.x - a.at.x) as f64).hypot((b.at.y - a.at.y) as f64);
                if d >= (a.drill + b.drill) as f64 / 2.0 + h2h {
                    continue;
                }
                // Keep the bigger via (it covers the other's layers), else try both ways.
                let order = if layers(b) > layers(a) {
                    [j, i]
                } else {
                    [i, j]
                };
                for (keep, drop) in [(order[0], order[1]), (order[1], order[0])] {
                    if try_merge(board, tracks, vias, keep, drop) {
                        removed += 1;
                        continue 'search;
                    }
                }
                failed.insert((vias[i].at, vias[j].at));
            }
        }
        return removed;
    }
}

fn layers(v: &Via) -> u8 {
    v.from.0.max(v.to.0) - v.from.0.min(v.to.0)
}

/// Remove `vias[drop]`, joining its copper to `vias[keep]`. `false` (nothing changed) if
/// `keep` does not span the layers `drop` joins or a new track would break clearance.
fn try_merge(
    board: &Board,
    tracks: &mut Vec<Track>,
    vias: &mut Vec<Via>,
    keep: usize,
    drop: usize,
) -> bool {
    let (k, d) = (vias[keep].clone(), vias[drop].clone());
    let net = d.net;
    // Tracks through the dropped via's centre are cut there, so all copper of the net at
    // that point ends there.
    let mut cut: Vec<Track> = Vec::with_capacity(tracks.len());
    for t in tracks.drain(..) {
        if t.net == net && t.start != d.at && t.end != d.at && on_segment(t.start, t.end, d.at) {
            cut.push(Track {
                end: d.at,
                ..t.clone()
            });
            cut.push(Track { start: d.at, ..t });
        } else {
            cut.push(t);
        }
    }
    *tracks = cut;
    let is_jog = |t: &Track| {
        t.net == net && ((t.start == k.at && t.end == d.at) || (t.start == d.at && t.end == k.at))
    };
    // Layers with copper of the net at the dropped via (tracks other than the jog, pads).
    let mut need: Vec<(LayerId, sigil_core::Nm)> = Vec::new();
    // The kept via is in the plane too, so a plane layer needs no track.
    let mut add = |l: LayerId, w| match need.iter_mut().find(|(x, _)| *x == l) {
        Some(e) => e.1 = e.1.max(w),
        None if board.is_plane_layer(l) => {}
        None => need.push((l, w)),
    };
    for t in tracks.iter() {
        if t.net == net && (t.start == d.at || t.end == d.at) && !is_jog(t) {
            add(t.layer, t.width);
        }
    }
    // Copper from before routing that the dropped via joins.
    for s in crate::grid::existing_copper(board).filter(|s| s.net == net) {
        if point_segment_distance(d.at, s.a, s.b) <= s.width as f64 / 2.0 {
            for &l in &s.layers {
                add(LayerId(l as u8), board.track_width_of(net));
            }
        }
    }
    for p in &board.pads {
        if p.net == Some(net) && p.shape.distance(p.at, d.at) == 0.0 {
            for &l in &p.layers {
                add(l, board.track_width_of(net));
            }
        }
    }
    let (lo, hi) = (k.from.0.min(k.to.0), k.from.0.max(k.to.0));
    if need.iter().any(|(l, _)| l.0 < lo || l.0 > hi) {
        return false;
    }
    // A layer that already has the jog is joined through it.
    let jogged: Vec<LayerId> = tracks
        .iter()
        .filter(|t| is_jog(t))
        .map(|t| t.layer)
        .collect();
    let new: Vec<Track> = need
        .iter()
        .filter(|(l, _)| !jogged.contains(l))
        .map(|&(layer, width)| Track {
            start: k.at,
            end: d.at,
            width,
            layer,
            net,
        })
        .collect();
    let mut probe = board.clone();
    probe.tracks.extend(tracks.iter().cloned());
    probe.vias.extend(
        vias.iter()
            .enumerate()
            .filter(|&(i, _)| i != drop)
            .map(|(_, v)| v.clone()),
    );
    let index = ClearanceIndex::new(&probe);
    if !new.iter().all(|t| index.track_fits(t)) {
        return false;
    }
    vias.remove(drop);
    tracks.extend(new);
    // Jogs whose far end now touches nothing else on their layer are stubs.
    let needed: Vec<LayerId> = need.iter().map(|&(l, _)| l).collect();
    tracks.retain(|t| !(is_jog(t) && !needed.contains(&t.layer)));
    true
}

fn on_segment(a: Point, b: Point, p: Point) -> bool {
    let cross =
        (b.x - a.x) as i128 * (p.y - a.y) as i128 - (b.y - a.y) as i128 * (p.x - a.x) as i128;
    cross == 0
        && (a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x)
        && (a.y.min(b.y)..=a.y.max(b.y)).contains(&p.y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{NetId, PadShape, Rect, drc, mm};

    /// A 4-layer net: pad on F.Cu → via → In1 → via jog on In2 → B.Cu → pad. Expect one
    /// via fewer, a clean DRC and the same connectivity.
    #[test]
    fn jog_between_two_vias_is_merged() {
        let mut b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(20.0))),
            4,
        );
        b.nets.push(sigil_core::Net::new(NetId(1), "N"));
        for (x, l) in [(2.0, 0), (18.0, 3)] {
            b.pads.push(sigil_core::Pad {
                name: None,
                at: Point::new(mm(x), mm(10.0)),
                shape: PadShape::Rect {
                    w: mm(1.0),
                    h: mm(1.0),
                },
                layers: vec![LayerId(l)],
                net: Some(NetId(1)),
                drill: None,
                clearance: None,
            });
        }
        let p = |x: f64| Point::new(mm(x), mm(10.0));
        let t = |a: f64, c: f64, l: u8| Track {
            start: p(a),
            end: p(c),
            width: mm(0.2),
            layer: LayerId(l),
            net: NetId(1),
        };
        let via = |x: f64| Via {
            at: p(x),
            diameter: mm(0.6),
            drill: mm(0.3),
            from: LayerId(0),
            to: LayerId(3),
            net: NetId(1),
        };
        let mut tracks = vec![t(2.0, 10.0, 0), t(10.0, 10.2, 1), t(10.2, 18.0, 3)];
        let mut vias = vec![via(10.0), via(10.2)];
        let mut before = b.clone();
        before.tracks = tracks.clone();
        before.vias = vias.clone();
        let r = drc::check(&before);
        assert_eq!(r.errors(), 1, "{r:?}");

        assert_eq!(merge_close_vias(&b, &mut tracks, &mut vias), 1);
        assert_eq!(vias.len(), 1);
        b.tracks = tracks;
        b.vias = vias;
        let r = drc::check(&b);
        assert!(r.is_clean(), "{r:#?}");
        assert_eq!(r.warnings(), 0, "{r:#?}");
    }
}
