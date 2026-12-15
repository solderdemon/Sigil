//! Cell paths: backtrace from a distance field, footprints on the grid, real copper.

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via};

use super::{
    escape::{self, Escape},
    nets::max_track_width,
    options::RouteResult,
};
use crate::{
    CellIdx, DistanceField, RoutingGrid, WaveRequest,
    grid::Stroke,
    solver::{INF, NO_DIR, dir_slot, dir_states, neighbours, step_cost, step_dir, turn_cost},
};

/// Walk downhill from `target` to a source. Prefers going straight to reduce bends.
pub fn backtrace(
    grid: &RoutingGrid,
    req: &WaveRequest,
    field: &DistanceField,
    target: CellIdx,
) -> Vec<CellIdx> {
    if !field.states.is_empty() {
        return backtrace_states(grid, req, field, target);
    }
    let mut path = vec![target];
    let mut cur = target;
    let mut last_delta: i64 = 0;
    while field.dist[cur as usize] != 0 {
        let d_cur = field.dist[cur as usize];
        let mut chosen = None;
        for (n, step) in neighbours(grid, cur) {
            let dn = field.dist[n as usize];
            if dn == INF {
                continue;
            }
            // Stepping n -> cur must explain d_cur exactly.
            let Some(c) = step_cost(grid, req, n, cur, step) else {
                continue;
            };
            if dn.checked_add(c) == Some(d_cur) {
                let delta = n as i64 - cur as i64;
                if chosen.is_none() || delta == last_delta {
                    chosen = Some((n, delta));
                }
            }
        }
        let Some((n, delta)) = chosen else {
            debug_assert!(false, "backtrace stuck at cell {cur}");
            break;
        };
        last_delta = delta;
        path.push(n);
        cur = n;
    }
    path.reverse();
    path
}

/// [`backtrace`] on (cell, direction) states (bend cost, ADR-0004): starts from the
/// target's cheapest state (ties: lowest slot) and walks to a source state. A state of
/// slot `s` is entered from a neighbour whose step has slot `s`; among the predecessor
/// states that explain its distance exactly, going straight (same slot) wins, then the
/// first neighbour and the lowest slot — deterministic, and the same on any exact field.
fn backtrace_states(
    grid: &RoutingGrid,
    req: &WaveRequest,
    field: &DistanceField,
    target: CellIdx,
) -> Vec<CellIdx> {
    let k = dir_states(grid);
    let at = |c: CellIdx, slot: u32| field.state(c * k + slot);
    let mut path = vec![target];
    let (mut cur, mut slot) = (target, 0);
    for s in 1..k {
        if at(target, s) < at(target, slot) {
            slot = s;
        }
    }
    while at(cur, slot) != 0 {
        let d_cur = at(cur, slot);
        let mut chosen = None;
        'search: for (n, step) in neighbours(grid, cur) {
            let dir = step_dir(grid, n, cur);
            // A via keeps the state's slot; an in-plane step sets it.
            let via = dir == NO_DIR;
            if !via && dir_slot(grid, dir) != slot {
                continue;
            }
            let Some(c) = step_cost(grid, req, n, cur, step) else {
                continue;
            };
            let others = (0..k).filter(|&s| s != slot && !via);
            let order = std::iter::once(slot).chain(others);
            for s in order {
                let dn = at(n, s);
                if dn == INF {
                    continue;
                }
                let Some(turn) = turn_cost(grid, s, dir) else {
                    continue;
                };
                if dn.checked_add(c).and_then(|v| v.checked_add(turn)) == Some(d_cur) {
                    chosen = Some((n, s));
                    break 'search;
                }
            }
        }
        let Some((n, s)) = chosen else {
            debug_assert!(false, "state backtrace stuck at cell {cur}");
            break;
        };
        path.push(n);
        (cur, slot) = (n, s);
    }
    path.reverse();
    path
}

/// `(track footprint, via footprint, via cells)` of a routed net; see the module docs.
/// The used `escapes` are part of the tracks.
/// Exact on the grid: a cell is in a footprint iff its centre is strictly closer than the
/// required centre-to-centre distance.
pub(super) fn footprints(
    grid: &RoutingGrid,
    board: &Board,
    net: NetId,
    paths: &[Vec<CellIdx>],
    escapes: &[Escape],
) -> (Vec<CellIdx>, Vec<CellIdx>, Vec<CellIdx>) {
    let r = &board.rules;
    let (w, clr) = (board.track_width_of(net), board.clearance_of(net));
    // A thin net next to a wide one is caught by the wide net's footprint; two wide nets
    // only if the wide footprint assumes the widest neighbour.
    let other_w = if w > r.track_width {
        max_track_width(board)
    } else {
        r.track_width
    };
    // Centre-to-centre distances that must be kept.
    let track_track = w / 2 + clr + other_w / 2;
    let via_track = r.via_diameter / 2 + clr + other_w / 2; // our via ↔ their track
    let track_via = w / 2 + clr + r.via_diameter / 2; // our track ↔ their via
    let via_via = r.via_diameter + clr;

    // A 45° segment does not pass through cell centres: any point within `d` of it is
    // within `√(d² + (p·√2/2)²)` of one of its ends (median formula), so its ends get
    // footprints of that radius. Grid centres between `d` and that radius are rare (with
    // default rules there are none), so this costs little.
    let half_diag = grid.pitch as f64 / std::f64::consts::SQRT_2;
    let widen = |d: Nm| ((d as f64).hypot(half_diag)).ceil() as Nm;
    let (mut fp, mut vfp, mut vias) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        for (k, &c) in path.iter().enumerate() {
            let (p, l) = grid.center_of(c);
            let (x, y, _) = grid.coords(c);
            let diagonal_at = |o: Option<&CellIdx>| {
                o.is_some_and(|&o| {
                    let (ox, oy, ol) = grid.coords(o);
                    ol == l.0 as u32 && ox != x && oy != y
                })
            };
            let diag = diagonal_at(k.checked_sub(1).and_then(|j| path.get(j)))
                || diagonal_at(path.get(k + 1));
            let (tt, tv) = if diag {
                (widen(track_track), widen(track_via))
            } else {
                (track_track, track_via)
            };
            fp.extend(grid.cells_within(p, tt, l.0 as u32));
            for layer in 0..grid.nl {
                vfp.extend(grid.cells_within(p, tv, layer));
            }
        }
        for s in path.windows(2) {
            let (p, l0) = grid.center_of(s[0]);
            let (_, l1) = grid.center_of(s[1]);
            if l0 != l1 {
                // Another net's 45° segment near this via is caught by *its* widened via
                // footprint (`track_via` is the same distance), so ours stays exact.
                for layer in 0..grid.nl {
                    fp.extend(grid.cells_within(p, via_track, layer));
                    vfp.extend(grid.cells_within(p, via_via, layer));
                    vias.push(grid.idx(grid.coords(s[0]).0, grid.coords(s[0]).1, layer));
                }
            }
        }
    }
    for t in escape::used(escapes, paths).flat_map(|e| &e.tracks) {
        let s = Stroke {
            net,
            a: t.start,
            b: t.end,
            width: 0,
            layers: Vec::new(),
            drill: 0,
        };
        // 1 nm less: these distances are rounded, and neighbouring escapes may be
        // exactly as far apart as the rules ask.
        fp.extend(
            grid.cells_near_stroke(&s, track_track - 1, t.layer.0 as u32)
                .map(|(c, _)| c),
        );
        for layer in 0..grid.nl {
            vfp.extend(
                grid.cells_near_stroke(&s, track_via - 1, layer)
                    .map(|(c, _)| c),
            );
        }
    }
    for v in [&mut fp, &mut vfp, &mut vias] {
        v.sort_unstable();
        v.dedup();
    }
    (fp, vfp, vias)
}

/// In-plane length of `paths` in cells (45° steps count √2).
pub(super) fn path_length(grid: &RoutingGrid, paths: &[Vec<CellIdx>]) -> f64 {
    paths
        .iter()
        .flat_map(|p| p.windows(2))
        .map(|w| {
            let (a, b) = (grid.coords(w[0]), grid.coords(w[1]));
            match (a.0 != b.0, a.1 != b.1) {
                (true, true) => std::f64::consts::SQRT_2,
                (false, false) => 0.0,
                _ => 1.0,
            }
        })
        .sum()
}

/// Cells → straight track segments + vias.
pub(super) fn emit_geometry(
    grid: &RoutingGrid,
    board: &Board,
    net: NetId,
    path: &[CellIdx],
    out: &mut RouteResult,
) {
    if path.len() < 2 {
        return;
    }
    let rules = &board.rules;
    let width = board.track_width_of(net);
    let first = LayerId(0);
    let last = LayerId((grid.nl - 1) as u8);
    let pts: Vec<(Point, LayerId)> = path.iter().map(|&c| grid.center_of(c)).collect();

    let mut seg_start = pts[0];
    for i in 1..pts.len() {
        let (prev, cur) = (pts[i - 1], pts[i]);
        if prev.1 != cur.1 {
            if seg_start.0 != prev.0 {
                out.tracks.push(Track {
                    start: seg_start.0,
                    end: prev.0,
                    width,
                    layer: prev.1,
                    net,
                });
            }
            if out
                .vias
                .last()
                .is_none_or(|v| v.at != prev.0 || v.net != net)
            {
                out.vias.push(Via {
                    at: prev.0,
                    diameter: rules.via_diameter,
                    drill: rules.via_drill,
                    from: first,
                    to: last,
                    net,
                });
            }
            seg_start = cur;
            continue;
        }
        let is_end = i == pts.len() - 1;
        let bends = !is_end && {
            let next = pts[i + 1];
            next.1 != cur.1 || direction(prev.0, cur.0) != direction(cur.0, next.0)
        };
        if is_end || bends {
            out.tracks.push(Track {
                start: seg_start.0,
                end: cur.0,
                width,
                layer: cur.1,
                net,
            });
            seg_start = cur;
        }
    }
}

fn direction(a: Point, b: Point) -> (i64, i64) {
    ((b.x - a.x).signum(), (b.y - a.y).signum())
}
