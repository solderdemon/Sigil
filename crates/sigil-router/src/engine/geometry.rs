//! Cell paths: backtrace from a distance field, footprints on the grid, real copper.

use sigil_core::{Board, LayerId, NetId, Nm, Point, Track, Via};

use super::{escape, nets::NetState, options::RouteResult};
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

/// `(track footprint, via footprint, via cells)` of `net` routed along `paths`; see the
/// module docs. The used escapes are part of the tracks.
/// Exact on the grid: a cell is in a footprint iff its centre is strictly closer than the
/// required centre-to-centre distance.
pub(super) fn footprints(
    grid: &RoutingGrid,
    board: &Board,
    net: &NetState,
    paths: &[Vec<CellIdx>],
) -> (Vec<CellIdx>, Vec<CellIdx>, Vec<CellIdx>) {
    let r = &board.rules;
    let (w, clr) = (board.track_width_of(net.id), board.clearance_of(net.id));
    let other_w = net.neighbour_width;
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
    let disc = |d: Nm| Disc::new(grid, d);
    let (tt, tv) = (disc(track_track), disc(track_via));
    let wide = (grid.diagonal).then(|| (disc(widen(track_track)), disc(widen(track_via))));
    let (vt, vv) = (disc(via_track), disc(via_via));
    // A via footprint is the same on every layer: worked out on the first one.
    let (mut fp, mut vfp, mut vias) = (Spans::default(), Spans::default(), Vec::new());
    for path in paths {
        for (k, &c) in path.iter().enumerate() {
            let (x, y, l) = grid.coords(c);
            let diagonal_at = |o: Option<&CellIdx>| {
                o.is_some_and(|&o| {
                    let (ox, oy, ol) = grid.coords(o);
                    ol == l && ox != x && oy != y
                })
            };
            let wide = wide.as_ref().filter(|_| {
                diagonal_at(k.checked_sub(1).and_then(|j| path.get(j)))
                    || diagonal_at(path.get(k + 1))
            });
            let (tt, tv) = wide.map_or((&tt, &tv), |(tt, tv)| (tt, tv));
            fp.add(grid, tt, (x, y, l));
            vfp.add(grid, tv, (x, y, 0));
        }
        for s in path.windows(2) {
            let (x, y, l0) = grid.coords(s[0]);
            if l0 != grid.coords(s[1]).2 {
                // Another net's 45° segment near this via is caught by *its* widened via
                // footprint (`track_via` is the same distance), so ours stays exact.
                vfp.add(grid, &vv, (x, y, 0));
                for layer in 0..grid.nl {
                    fp.add(grid, &vt, (x, y, layer));
                    vias.push(grid.idx(x, y, layer));
                }
            }
        }
    }
    for t in escape::used(&net.escapes, paths).flat_map(|e| &e.tracks) {
        let s = Stroke {
            net: net.id,
            a: t.start,
            b: t.end,
            width: 0,
            layers: Vec::new(),
            drill: 0,
        };
        // An escape may be narrower than the net's other tracks.
        let thinner = (w - t.width) / 2;
        // 1 nm less: these distances are rounded, and neighbouring escapes may be
        // exactly as far apart as the rules ask.
        let near = |d: Nm, l: u32| {
            grid.cells_near_stroke(&s, d - thinner - 1, l)
                .map(|(c, _)| c)
        };
        fp.0.extend(near(track_track, t.layer.0 as u32).map(|c| (c, c)));
        vfp.0.extend(near(track_via, 0).map(|c| (c, c)));
    }
    vias.sort_unstable();
    vias.dedup();
    (fp.cells(0, 1), vfp.cells(grid.nx * grid.ny, grid.nl), vias)
}

/// The cells strictly closer than some distance to the centre of a cell, as rows
/// `(dy, half width)`.
struct Disc(Vec<(i64, i64)>);

impl Disc {
    fn new(grid: &RoutingGrid, dist: Nm) -> Self {
        let inside = |dx: i64, dy: i64| {
            let (x, y) = ((dx * grid.pitch) as i128, (dy * grid.pitch) as i128);
            x * x + y * y < (dist as i128) * (dist as i128)
        };
        if dist <= 0 {
            return Self(Vec::new());
        }
        let n = dist / grid.pitch;
        let half = |dy: i64| (0..=n).rev().find(|&dx| inside(dx, dy));
        Self((-n..=n).filter_map(|dy| Some((dy, half(dy)?))).collect())
    }
}

/// A set of cells as runs `(first, last)` along x, in any order and overlapping: the discs
/// along a track have most of their cells in common.
#[derive(Default)]
struct Spans(Vec<(CellIdx, CellIdx)>);

impl Spans {
    fn add(&mut self, grid: &RoutingGrid, disc: &Disc, (x, y, l): (u32, u32, u32)) {
        for &(dy, half) in &disc.0 {
            let row = y as i64 + dy;
            if (0..grid.ny as i64).contains(&row) {
                let from = (x as i64 - half).max(0) as u32;
                let to = (x as i64 + half).min(grid.nx as i64 - 1) as u32;
                let start = grid.idx(0, row as u32, l);
                self.0.push((start + from, start + to));
            }
        }
    }

    /// The cells in ascending order, each once; and again `times - 1` times, `plane` cells
    /// further on each time.
    fn cells(mut self, plane: CellIdx, times: u32) -> Vec<CellIdx> {
        self.0.sort_unstable();
        let mut runs: Vec<(CellIdx, CellIdx)> = Vec::new();
        for (a, b) in self.0 {
            match runs.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => runs.push((a, b)),
            }
        }
        (0..times)
            .flat_map(|k| {
                runs.iter()
                    .map(move |&(a, b)| (a + k * plane, b + k * plane))
            })
            .flat_map(|(a, b)| a..=b)
            .collect()
    }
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
