//! Reference solver: Dijkstra (A* when the request allows) with a radix heap.
//! Single-threaded, exact, easy to trust.

use crate::{
    DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    solver::{
        INF, NO_DIR, diag_cost, dir_slot, dir_states, neighbours, step_cost, step_dir, turn_cost,
    },
};

#[derive(Debug, Default, Clone)]
pub struct CpuSolver {
    /// Distance arrays given back by the router ([`WavefrontSolver::recycle`]), all
    /// [`INF`]: a grid-sized fill per search (8 MB on m68k, ~9 500 searches) cost more
    /// memory bandwidth than the search itself, and parallel attempts fought over it.
    pool: Vec<Vec<u32>>,
    /// Target flags, all `false` between searches.
    is_target: Vec<bool>,
}

/// Admissible, consistent A* heuristic: `min_step` × Manhattan distance (in cells) to the
/// nearest target position, ignoring layers — exact per target when there are few
/// distinct positions, else to the targets' bounding box. Zero on every target, and
/// 1-Lipschitz per in-plane step (a minimum of such functions is too), hence consistent.
/// With 45° steps: the octile distance, `unit · (max − min) + diag_cost(unit) · min` of
/// `(dx, dy)` — a lower bound because every diagonal step costs at least
/// `diag_cost(min_step)` (monotone), and still consistent (a metric on the 8-grid whose
/// step weights are at most the real step costs).
struct Heuristic {
    unit: u32,
    /// Lower bound of a 45° step; `0` = no diagonal steps (Manhattan).
    diag: u32,
    nx: u32,
    plane: u32,
    /// Distinct target (x, y); empty = use the bounding box.
    points: Vec<(u32, u32)>,
    bbox: (u32, u32, u32, u32),
}

/// Above this many distinct target positions, fall back to the bounding box.
const MAX_POINTS: usize = 256;

impl Heuristic {
    fn new(grid: &RoutingGrid, req: &WaveRequest) -> Self {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        let mut points: Vec<(u32, u32)> = Vec::new();
        for &t in &req.targets {
            let (x, y, _) = grid.coords(t);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            points.push((x, y));
        }
        points.sort_unstable();
        points.dedup();
        if points.len() > MAX_POINTS {
            points.clear();
        }
        Self {
            unit: if req.targets.is_empty() {
                0
            } else {
                req.min_step
            },
            diag: if grid.diagonal && !req.targets.is_empty() {
                diag_cost(req.min_step)
            } else {
                0
            },
            nx: grid.nx,
            plane: grid.nx * grid.ny,
            points,
            bbox: (x0, y0, x1, y1),
        }
    }

    #[inline]
    fn h(&self, i: u32) -> u32 {
        if self.unit == 0 {
            return 0;
        }
        let r = i % self.plane;
        let (x, y) = (r % self.nx, r / self.nx);
        if self.points.is_empty() {
            let (x0, y0, x1, y1) = self.bbox;
            return self.cost(
                x0.saturating_sub(x) + x.saturating_sub(x1),
                y0.saturating_sub(y) + y.saturating_sub(y1),
            );
        }
        self.points
            .iter()
            .map(|&(tx, ty)| self.cost(tx.abs_diff(x), ty.abs_diff(y)))
            .min()
            .unwrap_or(0)
    }

    #[inline]
    fn cost(&self, dx: u32, dy: u32) -> u32 {
        if self.diag == 0 {
            (dx + dy).saturating_mul(self.unit)
        } else {
            let (lo, hi) = (dx.min(dy), dx.max(dy));
            (hi - lo)
                .saturating_mul(self.unit)
                .saturating_add(lo.saturating_mul(self.diag))
        }
    }
}

/// Monotone priority queue for A* with a consistent heuristic (popped keys never
/// decrease): a radix heap (Ahuja, Mehlhorn, Orlin & Tarjan, 1990). Bucket `b` holds keys
/// whose highest bit differing from the last popped key is `b − 1` (bucket 0: equal), so
/// a push is O(1) and each entry moves down at most 32 times. Pop order among equal keys
/// is unspecified — the solvers' results do not depend on it (see the stopping rule).
struct RadixHeap<V> {
    last: u32,
    len: usize,
    buckets: [Vec<(u32, V)>; 33],
}

impl<V: Copy> RadixHeap<V> {
    fn new() -> Self {
        Self {
            last: 0,
            len: 0,
            buckets: std::array::from_fn(|_| Vec::new()),
        }
    }

    #[inline]
    fn bucket(&self, key: u32) -> usize {
        (32 - (key ^ self.last).leading_zeros()) as usize
    }

    #[inline]
    fn push(&mut self, key: u32, val: V) {
        debug_assert!(key >= self.last, "radix heap: key below the last pop");
        let b = self.bucket(key);
        self.buckets[b].push((key, val));
        self.len += 1;
    }

    fn pop(&mut self) -> Option<(u32, V)> {
        if self.len == 0 {
            return None;
        }
        if self.buckets[0].is_empty() {
            // Refill bucket 0 from the first non-empty bucket: its minimum becomes `last`
            // and every entry of it lands in a lower bucket.
            let b = (1..33).find(|&b| !self.buckets[b].is_empty())?;
            let moved = std::mem::take(&mut self.buckets[b]);
            self.last = moved.iter().map(|e| e.0).min()?;
            for e in &moved {
                let nb = self.bucket(e.0);
                self.buckets[nb].push(*e);
            }
            let mut moved = moved;
            moved.clear();
            self.buckets[b] = moved;
        }
        self.len -= 1;
        self.buckets[0].pop()
    }
}

impl CpuSolver {
    /// An all-[`INF`] distance array for `grid`, from the pool if possible.
    fn fresh(&mut self, grid: &RoutingGrid) -> Vec<u32> {
        match self.pool.pop() {
            Some(d) if d.len() == grid.len() => d,
            _ => vec![INF; grid.len()],
        }
    }

    /// Mark `req.targets` in `is_target` (sized to the grid); undo with [`Self::unmark`].
    fn mark(&mut self, grid: &RoutingGrid, req: &WaveRequest) {
        if self.is_target.len() != grid.len() {
            self.is_target = vec![false; grid.len()];
        }
        for &t in &req.targets {
            self.is_target[t as usize] = true;
        }
    }

    fn unmark(&mut self, req: &WaveRequest) {
        for &t in &req.targets {
            self.is_target[t as usize] = false;
        }
    }

    pub fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        if grid.bend_cost > 0 {
            return self.solve_bends(grid, req);
        }
        let mut dist = self.fresh(grid);
        let mut touched = Vec::new();
        let heur = Heuristic::new(grid, req);
        // Key f = g + h per cell; g lives in `dist`.
        let mut heap = RadixHeap::new();
        for &s in &req.sources {
            if grid.passable(s, req.net) && req.in_window(grid, s) {
                if dist[s as usize] == INF {
                    touched.push(s);
                }
                dist[s as usize] = 0;
                heap.push(heur.h(s), s);
            }
        }
        self.mark(grid, req);
        let is_target = &self.is_target;
        let has_targets = !req.targets.is_empty();
        // g of the first target popped. With a consistent heuristic it is the minimum over
        // all targets; we keep going while f <= that value, which finalises every target at
        // the same distance and every cell on a shortest path to them — exactly the cells
        // the router reads (`(dist, index)` choice of target, then the backtrace).
        let mut goal: Option<u32> = None;
        while let Some((f, i)) = heap.pop() {
            if goal.is_some_and(|g| f > g) {
                break;
            }
            let d = f - heur.h(i);
            if d > dist[i as usize] {
                continue;
            }
            if goal.is_none() && has_targets && is_target[i as usize] {
                goal = Some(d);
            }
            for (n, step) in neighbours(grid, i) {
                let Some(c) = step_cost(grid, req, i, n, step) else {
                    continue;
                };
                let nd = d.saturating_add(c);
                if nd < dist[n as usize] {
                    if dist[n as usize] == INF {
                        touched.push(n);
                    }
                    dist[n as usize] = nd;
                    heap.push(nd.saturating_add(heur.h(n)), n);
                }
            }
        }
        self.unmark(req);
        DistanceField {
            dist,
            states: Vec::new(),
            touched: Some(touched),
        }
    }

    /// The same A* on (cell, direction) states (`RoutingGrid::bend_cost > 0`, ADR-0004):
    /// a state is a cell entered moving in one direction, and a step pays
    /// [`turn_cost`] on top of [`step_cost`]. The heuristic depends on the cell only and
    /// turns cost ≥ 0, so it stays consistent, and the stopping rule (finish every state
    /// with `f ≤ g*` of the first target) keeps the chosen target and the state
    /// backtrace exact, as above.
    fn solve_bends(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        let k = dir_states(grid);
        let mut dist = self.fresh(grid);
        let mut touched = Vec::new();
        // Bit-inverted distances (see `DistanceField::states`): zeroed memory is "all
        // unreached" and the OS hands it out lazily, so a search pays only for the
        // states it touches, not for 3–9 words per cell of the grid.
        let mut states = vec![0u32; grid.len() * k as usize];
        let heur = Heuristic::new(grid, req);
        let mut heap = RadixHeap::new();
        let src = dir_slot(grid, NO_DIR);
        for &s in &req.sources {
            if grid.passable(s, req.net) && req.in_window(grid, s) {
                if dist[s as usize] == INF {
                    touched.push(s);
                }
                dist[s as usize] = 0;
                states[(s * k + src) as usize] = !0;
                heap.push(heur.h(s), (s * k + src, 0));
            }
        }
        self.mark(grid, req);
        let is_target = &self.is_target;
        let has_targets = !req.targets.is_empty();
        let mut goal: Option<u32> = None;
        // Entries carry g (saves a heuristic per pop).
        while let Some((f, (st, d))) = heap.pop() {
            if goal.is_some_and(|g| f > g) {
                break;
            }
            if d > !states[st as usize] {
                continue;
            }
            let (i, slot) = (st / k, st % k);
            if goal.is_none() && has_targets && is_target[i as usize] {
                goal = Some(d);
            }
            for (n, step) in neighbours(grid, i) {
                let next = step_dir(grid, i, n);
                let Some(turn) = turn_cost(grid, slot, next) else {
                    continue;
                };
                let Some(c) = step_cost(grid, req, i, n, step) else {
                    continue;
                };
                let nd = d.saturating_add(c).saturating_add(turn);
                // A via keeps the direction: a corner made through a via pays the turn too.
                let ns = n * k
                    + if next == NO_DIR {
                        slot
                    } else {
                        dir_slot(grid, next)
                    };
                if nd < !states[ns as usize] {
                    states[ns as usize] = !nd;
                    if dist[n as usize] == INF {
                        touched.push(n);
                    }
                    dist[n as usize] = dist[n as usize].min(nd);
                    heap.push(nd.saturating_add(heur.h(n)), (ns, nd));
                }
            }
        }
        self.unmark(req);
        DistanceField {
            dist,
            states,
            touched: Some(touched),
        }
    }
}

impl WavefrontSolver for CpuSolver {
    fn name(&self) -> &str {
        "cpu-astar"
    }

    async fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        Ok(self.solve_sync(grid, req))
    }

    fn fork(&self) -> Option<Box<dyn crate::parallel::SyncSolver>> {
        Some(Box::new(CpuSolver::default()))
    }

    fn recycle(&mut self, field: DistanceField) {
        self.recycle_field(field);
    }
}

impl crate::parallel::SyncSolver for CpuSolver {
    fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        CpuSolver::solve_sync(self, grid, req)
    }

    fn recycle(&mut self, field: DistanceField) {
        self.recycle_field(field);
    }
}

impl CpuSolver {
    fn recycle_field(&mut self, field: DistanceField) {
        let Some(touched) = field.touched else { return };
        let mut dist = field.dist;
        for c in touched {
            dist[c as usize] = INF;
        }
        // One or two fields are alive at a time (a window search and its fallback).
        if self.pool.len() < 2 {
            self.pool.push(dist);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::{NO_DIR, dir_slot, neighbours, step_cost, step_dir, turn_cost};
    use crate::{CellIdx, engine::backtrace};
    use sigil_core::{LayerId, Point, Rect, mm};

    /// A* (with `min_step`) must pick the same target and the same backtrace as the full
    /// Dijkstra field — that is what keeps CPU and GPU (full field) output identical.
    #[test]
    fn astar_matches_full_field_where_the_router_looks() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(12.0), mm(9.0)));
        let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
        // Deterministic pseudo-random costs >= 10, walls, via penalties and via bans.
        let mut seed = 0x2545_f491_u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for i in 0..grid.len() {
            grid.cost[i] = 10 + 10 * (rnd() % 4);
            grid.via_penalty[i] = match rnd() % 10 {
                0 => INF,
                1 => 200,
                _ => 0,
            };
        }
        grid.block_rect(
            Rect::new(Point::new(mm(6.0), 0), Point::new(mm(6.2), mm(8.0))),
            LayerId(0),
        );
        let cell = |x: f64, y: f64, l: u8| grid.cell_of(Point::new(mm(x), mm(y)), LayerId(l));
        let cases = [
            (vec![cell(1.0, 1.0, 0)], vec![cell(11.0, 1.0, 0)]),
            (
                vec![cell(1.0, 1.0, 0), cell(2.0, 4.0, 0)],
                vec![cell(11.0, 8.0, 1), cell(9.0, 2.0, 0), cell(3.0, 8.5, 1)],
            ),
            // Two targets at the same distance from the source: tie broken by index.
            (
                vec![cell(6.0, 8.5, 1)],
                vec![cell(4.0, 8.5, 1), cell(8.0, 8.5, 1)],
            ),
        ];
        check(&grid, &cases);
        grid.diagonal = true;
        check(&grid, &cases);
        grid.bend_cost = 7;
        check(&grid, &cases);
        grid.diagonal = false;
        check(&grid, &cases);

        // Uniform costs: every cell of the rectangle between source and target has
        // f == g*, so ties decide everything. Targets above-left of the source have
        // smaller indices than the plateau cells that lead to them.
        let mut flat = RoutingGrid::new(area, mm(0.1), 1).unwrap();
        flat.cost.iter_mut().for_each(|c| *c = 10);
        let at = |x: f64, y: f64| flat.cell_of(Point::new(mm(x), mm(y)), LayerId(0));
        check(
            &flat,
            &[
                (vec![at(8.0, 7.0)], vec![at(2.0, 1.0)]),
                (
                    vec![at(8.0, 7.0)],
                    vec![at(2.0, 5.0), at(4.0, 3.0), at(6.0, 1.0)],
                ),
                (vec![at(5.0, 5.0)], vec![at(1.0, 1.0), at(9.0, 1.0)]),
            ],
        );
        // The same plateaus with 45° steps: many more equal-cost paths.
        let mut diag = flat.clone();
        diag.diagonal = true;
        check(
            &diag,
            &[
                (vec![at(8.0, 7.0)], vec![at(2.0, 1.0)]),
                (vec![at(8.0, 2.0)], vec![at(2.0, 5.0), at(4.0, 3.0)]),
                (vec![at(5.0, 5.0)], vec![at(1.0, 1.0), at(9.0, 1.0)]),
            ],
        );
    }

    /// Many small random problems with few distinct costs (lots of ties).
    #[test]
    fn astar_matches_full_field_on_random_ties() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(1.6), mm(1.2)));
        let mut seed = 0x9e37_79b9_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for case in 0..800 {
            let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
            // Half the cases with 45° steps (and sometimes an extra cost on them).
            grid.diagonal = case % 2 == 1;
            grid.diag_extra = vec![[0, 0, 3][case % 3], 0];
            // Every fifth pair of cases with a bend cost (direction states).
            grid.bend_cost = [0, 0, 0, 0, 5, 0, 0, 0, 0, 1][case % 10];
            for i in 0..grid.len() {
                grid.cost[i] = match rnd() % 8 {
                    0 => crate::grid::BLOCKED,
                    1 | 2 => 20,
                    _ => 10,
                };
                grid.via_penalty[i] = if rnd() % 6 == 0 { INF } else { 0 };
            }
            let mut pick = |k: u32| (0..k).map(|_| rnd() % grid.len() as u32).collect();
            let (sources, targets): (Vec<CellIdx>, Vec<CellIdx>) = (pick(2), pick(4));
            check(&grid, &[(sources, targets)]);
        }
    }

    /// The bend-aware field against a plain Dijkstra written independently: states are
    /// (cell, one of 8 compass directions or none), a turn costs `bend_cost` per 45°
    /// (computed from the angle between step vectors), a via keeps the direction, and a
    /// reversal (through a via) is straight on the orthogonal grid, forbidden with 45°. On the
    /// orthogonal grid the solver keeps only axes per cell; the distances must agree.
    #[test]
    fn bend_field_matches_reference_dijkstra() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(1.4), mm(1.1)));
        let mut seed = 0x51ed_270b_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for case in 0..300 {
            let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
            grid.diagonal = case % 2 == 1;
            grid.bend_cost = 1 + rnd() % 15;
            grid.dir_extra = vec![0, 4, 4, 0];
            for i in 0..grid.len() {
                grid.cost[i] = match rnd() % 7 {
                    0 => crate::grid::BLOCKED,
                    1 => 25,
                    _ => 10,
                };
                grid.via_penalty[i] = if rnd() % 5 == 0 { INF } else { 0 };
            }
            let sources = vec![rnd() % grid.len() as u32, rnd() % grid.len() as u32];
            let req = WaveRequest {
                net: 0,
                sources,
                via_cost: 30,
                targets: vec![],
                min_step: 0,
                window: None,
            };
            let got = CpuSolver::default().solve_sync(&grid, &req);
            assert_eq!(got.dist, reference_bends(&grid, &req), "case {case}");
            // Backtraced paths cost exactly their distance, turns included.
            for _ in 0..4 {
                let t = rnd() % grid.len() as u32;
                if got.dist[t as usize] == INF {
                    continue;
                }
                let path = backtrace(&grid, &req, &got, t);
                assert!(req.sources.contains(&path[0]));
                assert_eq!(
                    path_cost(&grid, &req, &path),
                    got.dist[t as usize],
                    "case {case}"
                );
            }
        }
    }

    /// On noisy costs the plain shortest path zig-zags; with a bend cost the path turns
    /// far less (and pays for it with a little length).
    #[test]
    fn bend_cost_straightens_paths() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(4.0), mm(4.0)));
        let mut seed = 0x7a11_cafe_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for diagonal in [false, true] {
            let mut grid = RoutingGrid::new(area, mm(0.1), 1).unwrap();
            grid.diagonal = diagonal;
            grid.cost.iter_mut().for_each(|c| *c = 10 + rnd() % 3);
            let at = |x, y| grid.idx(x, y, 0);
            let req = WaveRequest {
                net: 0,
                sources: vec![at(2, 2)],
                via_cost: 100,
                targets: vec![at(37, 30)],
                min_step: 10,
                window: None,
            };
            let turns = |grid: &RoutingGrid| {
                let f = CpuSolver::default().solve_sync(grid, &req);
                let path = backtrace(grid, &req, &f, req.targets[0]);
                let dirs: Vec<u8> = path
                    .windows(2)
                    .map(|w| step_dir(grid, w[0], w[1]))
                    .collect();
                dirs.windows(2).filter(|d| d[0] != d[1]).count()
            };
            let plain = turns(&grid);
            grid.bend_cost = 20;
            let bent = turns(&grid);
            assert!(
                bent <= 3 && bent * 4 < plain,
                "diagonal {diagonal}: {bent} vs {plain}"
            );
        }
    }

    /// Cost of a path under the cost model, turns included (directions from the cells).
    fn path_cost(grid: &RoutingGrid, req: &WaveRequest, path: &[CellIdx]) -> u32 {
        let (mut sum, mut prev) = (0u32, NO_DIR);
        for w in path.windows(2) {
            let step = neighbours(grid, w[0]).find(|&(n, _)| n == w[1]).unwrap().1;
            let dir = step_dir(grid, w[0], w[1]);
            let turn = turn_cost(grid, dir_slot(grid, prev), dir).expect("no U-turn");
            sum += step_cost(grid, req, w[0], w[1], step).unwrap() + turn;
            if dir != NO_DIR {
                prev = dir;
            }
        }
        sum
    }

    fn reference_bends(grid: &RoutingGrid, req: &WaveRequest) -> Vec<u32> {
        use std::{cmp::Reverse, collections::BinaryHeap};
        // Direction index from a unit step vector, counter-clockwise from +x.
        const VECS: [(i64, i64); 8] = [
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
            (0, -1),
            (1, -1),
        ];
        let turn = |a: usize, b: usize| -> Option<u32> {
            if a == 8 || b == 8 {
                return Some(0);
            }
            // 45° units between the two vectors, from their angle.
            let (va, vb) = (VECS[a], VECS[b]);
            let ang = |v: (i64, i64)| (v.1 as f64).atan2(v.0 as f64);
            let mut d = (ang(va) - ang(vb)).abs();
            if d > std::f64::consts::PI {
                d = 2.0 * std::f64::consts::PI - d;
            }
            let units = (d / std::f64::consts::FRAC_PI_4).round() as u32;
            match units {
                // Reversal: only possible through a via (in-plane it revisits a cell).
                // Orthogonal grid: turns are by axis, so it is straight; with 45°
                // steps it is not allowed.
                4 if grid.diagonal => None,
                4 => Some(0),
                _ => Some(units * grid.bend_cost),
            }
        };
        let mut best = vec![[INF; 9]; grid.len()];
        let mut heap = BinaryHeap::new();
        for &s in &req.sources {
            if grid.passable(s, req.net) {
                best[s as usize][8] = 0;
                heap.push(Reverse((0u32, s, 8usize)));
            }
        }
        while let Some(Reverse((d, i, dir))) = heap.pop() {
            if d > best[i as usize][dir] {
                continue;
            }
            for (n, step) in neighbours(grid, i) {
                let (fx, fy, fl) = grid.coords(i);
                let (tx, ty, tl) = grid.coords(n);
                let nd_dir = if fl != tl {
                    dir
                } else {
                    let v = (tx as i64 - fx as i64, ty as i64 - fy as i64);
                    VECS.iter().position(|&u| u == v).unwrap()
                };
                let Some(t) = (if fl != tl { Some(0) } else { turn(dir, nd_dir) }) else {
                    continue;
                };
                let Some(c) = step_cost(grid, req, i, n, step) else {
                    continue;
                };
                let nd = d.saturating_add(c).saturating_add(t);
                if nd < best[n as usize][nd_dir] {
                    best[n as usize][nd_dir] = nd;
                    heap.push(Reverse((nd, n, nd_dir)));
                }
            }
        }
        best.iter().map(|b| *b.iter().min().unwrap()).collect()
    }

    fn check(grid: &RoutingGrid, cases: &[(Vec<CellIdx>, Vec<CellIdx>)]) {
        for (sources, targets) in cases.iter().cloned() {
            let full = WaveRequest {
                net: 0,
                sources,
                via_cost: 100,
                targets: vec![],
                min_step: 0,
                window: None,
            };
            let astar = WaveRequest {
                targets: targets.clone(),
                min_step: 10,
                ..full.clone()
            };
            let (f_full, f_astar) = (
                CpuSolver::default().solve_sync(grid, &full),
                CpuSolver::default().solve_sync(grid, &astar),
            );
            let pick = |f: &DistanceField| {
                *targets
                    .iter()
                    .min_by_key(|&&t| (f.dist[t as usize], t))
                    .unwrap()
            };
            let t = pick(&f_full);
            if f_full.dist[t as usize] == INF {
                assert_eq!(f_astar.dist[pick(&f_astar) as usize], INF);
                continue;
            }
            assert_eq!(pick(&f_astar), t, "chosen target");
            assert_eq!(f_astar.dist[t as usize], f_full.dist[t as usize]);
            assert_eq!(
                backtrace(grid, &astar, &f_astar, t),
                backtrace(grid, &full, &f_full, t)
            );
        }
    }
}
