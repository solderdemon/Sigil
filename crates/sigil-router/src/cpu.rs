//! Reference solver: Dijkstra (A* when the request allows) with a binary heap.
//! Single-threaded, exact, easy to trust.

use std::{cmp::Reverse, collections::BinaryHeap};

use crate::{
    DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    solver::{INF, diag_cost, neighbours, step_cost},
};

#[derive(Debug, Default, Clone)]
pub struct CpuSolver;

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
        let cost = |dx: u32, dy: u32| -> u32 {
            if self.diag == 0 {
                (dx + dy).saturating_mul(self.unit)
            } else {
                let (lo, hi) = (dx.min(dy), dx.max(dy));
                (hi - lo)
                    .saturating_mul(self.unit)
                    .saturating_add(lo.saturating_mul(self.diag))
            }
        };
        if self.points.is_empty() {
            let (x0, y0, x1, y1) = self.bbox;
            cost(
                x0.saturating_sub(x) + x.saturating_sub(x1),
                y0.saturating_sub(y) + y.saturating_sub(y1),
            )
        } else {
            self.points
                .iter()
                .map(|&(tx, ty)| cost(tx.abs_diff(x), ty.abs_diff(y)))
                .min()
                .unwrap_or(0)
        }
    }
}

impl CpuSolver {
    pub fn solve_sync(&self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        let mut dist = vec![INF; grid.len()];
        let heur = Heuristic::new(grid, req);
        // Heap key: (f = g + h, cell); g lives in `dist`.
        let mut heap = BinaryHeap::new();
        for &s in &req.sources {
            if grid.passable(s, req.net) && req.in_window(grid, s) {
                dist[s as usize] = 0;
                heap.push(Reverse((heur.h(s), s)));
            }
        }
        let mut is_target = vec![
            false;
            if req.targets.is_empty() {
                0
            } else {
                grid.len()
            }
        ];
        for &t in &req.targets {
            is_target[t as usize] = true;
        }
        // g of the first target popped. With a consistent heuristic it is the minimum over
        // all targets; we keep going while f <= that value, which finalises every target at
        // the same distance and every cell on a shortest path to them — exactly the cells
        // the router reads (`(dist, index)` choice of target, then the backtrace).
        let mut goal: Option<u32> = None;
        while let Some(Reverse((f, i))) = heap.pop() {
            if goal.is_some_and(|g| f > g) {
                break;
            }
            let d = f - heur.h(i);
            if d > dist[i as usize] {
                continue;
            }
            if goal.is_none() && !is_target.is_empty() && is_target[i as usize] {
                goal = Some(d);
            }
            for (n, step) in neighbours(grid, i) {
                let Some(c) = step_cost(grid, req, i, n, step) else {
                    continue;
                };
                let nd = d.saturating_add(c);
                if nd < dist[n as usize] {
                    dist[n as usize] = nd;
                    heap.push(Reverse((nd.saturating_add(heur.h(n)), n)));
                }
            }
        }
        DistanceField { dist }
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
}

#[cfg(test)]
mod tests {
    use super::*;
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
                CpuSolver.solve_sync(grid, &full),
                CpuSolver.solve_sync(grid, &astar),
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
