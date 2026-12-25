//! Cell paths: backtrace from a distance field, footprints on the grid, real copper.

use sigil_core::{
    Board, LayerId, NetId, Nm, Point, Track, Via,
    geom::{point_segment_distance, segment_distance},
};

use super::{
    escape,
    nets::{NetState, Spacing},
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
    let w = board.track_width_of(net.id);
    let Spacing {
        track_track,
        via_track,
        track_via,
        via_via,
    } = net.spacing;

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
            clearance: 0,
        };
        // An escape may be narrower than the net's other tracks.
        let thinner = (w - t.width) / 2;
        // 1 nm less: these distances are rounded, and neighbouring escapes may be
        // exactly as far apart as the rules ask.
        let near = |d: Nm, l: u32| {
            grid.cells_near_stroke(&s, d - thinner - 1, l)
                .map(|(c, _)| c)
        };
        let layer = t.layer.0 as u32;
        fp.0.extend(near(track_track, layer).map(|c| (c, c)));
        fp.0.extend(
            edge_cells(grid, &s, track_track - thinner - 1, layer)
                .into_iter()
                .map(|c| (c, c)),
        );
        vfp.0.extend(near(track_via, 0).map(|c| (c, c)));
    }
    vias.sort_unstable();
    vias.dedup();
    (fp.cells(0, 1), vfp.cells(grid.nx * grid.ny, grid.nl), vias)
}

/// Cells outside the `dist` region of the off-grid stroke `s` whose step to a neighbour
/// (also outside) would still pass closer than `dist`: a grid segment can cut past the
/// stroke's end or side between two centres that are both far enough. Of such a step the
/// end nearer to the stroke is returned (both if they are equally near), so a centre line
/// through the remaining cells keeps the distance along its whole length. Only cells
/// closer than `√(dist² + (step/2)²)` can be one (median formula), so this is a thin band, and usually empty: banning the whole band instead closes gaps between pins
/// that are wide enough.
fn edge_cells(grid: &RoutingGrid, s: &Stroke, dist: Nm, layer: u32) -> Vec<CellIdx> {
    if dist <= 0 {
        return Vec::new();
    }
    let d = dist as f64;
    let away =
        |c: CellIdx| point_segment_distance(grid.center_of(c).0, s.a, s.b) - s.width as f64 / 2.0;
    let mut steps: Vec<(i64, i64)> = vec![(1, 0), (-1, 0), (0, 1), (0, -1)];
    if grid.diagonal {
        steps.extend([(1, 1), (1, -1), (-1, 1), (-1, -1)]);
    }
    let mut out = Vec::new();
    // Half the longest step: median formula as in `RoutingGrid::track_keepout`.
    let half = grid.pitch as f64
        / if grid.diagonal {
            std::f64::consts::SQRT_2
        } else {
            2.0
        };
    let band = d.hypot(half).ceil() as Nm;
    for (c, dc) in grid.cells_near_stroke(s, band, layer) {
        if dc < d {
            continue;
        }
        let (x, y, _) = grid.coords(c);
        let short = steps.iter().any(|&(dx, dy)| {
            let (nx, ny) = (x as i64 + dx, y as i64 + dy);
            if !(0..grid.nx as i64).contains(&nx) || !(0..grid.ny as i64).contains(&ny) {
                return false;
            }
            let n = grid.idx(nx as u32, ny as u32, layer);
            let dn = away(n);
            dn >= d
                && dc <= dn
                && segment_distance(s.a, s.b, grid.center_of(c).0, grid.center_of(n).0)
                    - (s.width as f64 / 2.0)
                    < d
        });
        if short {
            out.push(c);
        }
    }
    out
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
    let via = board.via_of(net);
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
                    diameter: via.diameter,
                    drill: via.drill,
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

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{NetId, Rect};

    /// Every step between two neighbouring cells that are in neither the centre region
    /// nor `edge_cells` keeps the distance from the stroke along its whole length.
    #[test]
    fn grid_steps_outside_an_escape_footprint_keep_the_distance() {
        let pitch = 100_000;
        let area = Rect::new(Point::new(0, 0), Point::new(3_000_000, 3_000_000));
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: i64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as i64
        };
        let mut banned_any = false;
        for diagonal in [false, true] {
            let mut grid = RoutingGrid::new(area, pitch, 1).unwrap();
            grid.diagonal = diagonal;
            for _ in 0..300 {
                let a = Point::new(1_000_000 + rnd(1_000_000), 1_000_000 + rnd(1_000_000));
                let b = match rnd(3) {
                    0 => Point::new(a.x + rnd(600_000), a.y),
                    1 => Point::new(a.x, a.y + rnd(600_000)),
                    _ => {
                        let k = rnd(400_000);
                        Point::new(a.x + k, a.y + k)
                    }
                };
                let s = Stroke {
                    net: NetId(1),
                    a,
                    b,
                    width: 0,
                    layers: Vec::new(),
                    drill: 0,
                    clearance: 0,
                };
                let dist = 150_000 + rnd(250_000);
                let near: std::collections::HashSet<CellIdx> = grid
                    .cells_near_stroke(&s, dist, 0)
                    .map(|(c, _)| c)
                    .chain(edge_cells(&grid, &s, dist, 0))
                    .collect();
                banned_any |= !edge_cells(&grid, &s, dist, 0).is_empty();
                for c in grid
                    .cells_near_stroke(&s, dist + 2 * pitch, 0)
                    .map(|(c, _)| c)
                {
                    let (x, y, _) = grid.coords(c);
                    for (dx, dy) in [(1i64, 0i64), (0, 1), (1, 1), (1, -1)] {
                        if !diagonal && dx != 0 && dy != 0 {
                            continue;
                        }
                        let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                        if !(0..grid.nx as i64).contains(&nx) || !(0..grid.ny as i64).contains(&ny)
                        {
                            continue;
                        }
                        let n = grid.idx(nx as u32, ny as u32, 0);
                        if near.contains(&c) || near.contains(&n) {
                            continue;
                        }
                        let (pc, pn) = (grid.center_of(c).0, grid.center_of(n).0);
                        assert!(
                            segment_distance(s.a, s.b, pc, pn) >= dist as f64,
                            "step {pc:?} → {pn:?} passes closer than {dist} to {a:?}–{b:?}"
                        );
                    }
                }
            }
        }
        assert!(banned_any, "the test never reached the band");
    }
}
