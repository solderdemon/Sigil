//! Prototype of the GPU-shaped solver from ADR-0002: **directional sweeps in a window**.
//!
//! One *round* relaxes every row left→right and right→left, then every column
//! top→bottom and bottom→top, then every layer pair up and down. A one-directional sweep
//! along a row is a min-plus prefix scan, which a GPU computes for all rows at once in
//! `O(log n)` steps (GAMER, Lin & Wong, ICCAD 2021). Rounds are repeated until nothing
//! changes, so the result is the exact shortest-path field (the unique Bellman-Ford fixed
//! point; every step costs > 0). The number of rounds is about the number of *turns and
//! layer changes* on the shortest paths, not their length in cells — that is what makes
//! it a better fit for a GPU than the current full-grid Bellman-Ford step per cell.
//!
//! This CPU version runs the sweeps sequentially: it is the reference for a future WGSL
//! kernel and a measuring stick ([`SweepStats`]), not a fast CPU solver (A* is).
//!
//! The sweeps only visit [`WaveRequest::window`] (the whole grid without one), so the
//! work per round is the window's size.

use crate::{
    CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    solver::{INF, Step, step_cost},
};

/// Counters to judge the approach: how many rounds (≈ GPU dispatch rounds) and how many
/// cells (≈ GPU threads per round) a routing run needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepStats {
    pub solves: u64,
    /// Sum and maximum of rounds per solve (the last, change-free round included).
    pub rounds: u64,
    pub max_rounds: u32,
    /// Sum of window sizes in cells over all solves (and of full-grid sizes).
    pub window_cells: u64,
    pub grid_cells: u64,
}

impl SweepStats {
    pub fn mean_rounds(&self) -> f64 {
        self.rounds as f64 / self.solves.max(1) as f64
    }

    /// Mean window size as a fraction of the grid.
    pub fn window_fraction(&self) -> f64 {
        self.window_cells as f64 / self.grid_cells.max(1) as f64
    }
}

#[derive(Debug, Clone, Default)]
pub struct SweepSolver {
    pub stats: SweepStats,
}

impl SweepSolver {
    pub fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        let (x0, y0, x1, y1) = req.window.unwrap_or((0, 0, grid.nx - 1, grid.ny - 1));
        let (x1, y1) = (x1.min(grid.nx - 1), y1.min(grid.ny - 1));
        let (w, h, nl) = (
            (x1 - x0 + 1) as usize,
            (y1 - y0 + 1) as usize,
            grid.nl as usize,
        );
        let plane = w * h;
        let n = plane * nl;
        let global = |i: usize| -> CellIdx {
            let (l, r) = (i / plane, i % plane);
            grid.idx(x0 + (r % w) as u32, y0 + (r / w) as u32, l as u32)
        };
        // Cost of stepping *into* each window cell, per kind of step (INF = impassable).
        let cost_of = |step| -> Vec<u32> {
            (0..n)
                .map(|i| step_cost(grid, req, global(i), step).unwrap_or(INF))
                .collect()
        };
        let (ch, cv, cz) = (cost_of(Step::H), cost_of(Step::V), cost_of(Step::Via));

        let mut d = vec![INF; n];
        for &s in &req.sources {
            let (x, y, l) = grid.coords(s);
            if grid.passable(s, req.net) && (x0..=x1).contains(&x) && (y0..=y1).contains(&y) {
                d[l as usize * plane + (y - y0) as usize * w + (x - x0) as usize] = 0;
            }
        }

        // `d[to] = min(d[to], d[from] + c[to])`, exactly like the CPU solver's relaxation.
        let relax = |d: &mut [u32], from: usize, to: usize, c: &[u32]| -> bool {
            let df = d[from];
            if df == INF {
                return false;
            }
            let nd = df.saturating_add(c[to]);
            if nd < d[to] {
                d[to] = nd;
                true
            } else {
                false
            }
        };

        let mut rounds = 0u32;
        loop {
            rounds += 1;
            let mut changed = false;
            for l in 0..nl {
                for y in 0..h {
                    let row = l * plane + y * w;
                    for x in 1..w {
                        changed |= relax(&mut d, row + x - 1, row + x, &ch);
                    }
                    for x in (0..w - 1).rev() {
                        changed |= relax(&mut d, row + x + 1, row + x, &ch);
                    }
                }
                for x in 0..w {
                    let col = l * plane + x;
                    for y in 1..h {
                        changed |= relax(&mut d, col + (y - 1) * w, col + y * w, &cv);
                    }
                    for y in (0..h - 1).rev() {
                        changed |= relax(&mut d, col + (y + 1) * w, col + y * w, &cv);
                    }
                }
            }
            for l in 1..nl {
                for r in 0..plane {
                    changed |= relax(&mut d, (l - 1) * plane + r, l * plane + r, &cz);
                }
            }
            for l in (0..nl - 1).rev() {
                for r in 0..plane {
                    changed |= relax(&mut d, (l + 1) * plane + r, l * plane + r, &cz);
                }
            }
            if !changed {
                break;
            }
        }

        let s = &mut self.stats;
        s.solves += 1;
        s.rounds += rounds as u64;
        s.max_rounds = s.max_rounds.max(rounds);
        s.window_cells += n as u64;
        s.grid_cells += grid.len() as u64;

        let mut dist = vec![INF; grid.len()];
        for (i, &v) in d.iter().enumerate() {
            dist[global(i) as usize] = v;
        }
        DistanceField { dist }
    }
}

impl WavefrontSolver for SweepSolver {
    fn name(&self) -> &str {
        "cpu-sweep"
    }

    fn sweep_stats(&self) -> Option<SweepStats> {
        Some(self.stats.clone())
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
    use crate::{CpuSolver, grid::BLOCKED};
    use sigil_core::{Point, Rect, mm};

    fn rng(mut seed: u32) -> impl FnMut() -> u32 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        }
    }

    /// Without a window the sweep field is the exact Dijkstra field, cell for cell.
    #[test]
    fn full_field_matches_dijkstra() {
        let mut rnd = rng(0x1234_5678);
        for case in 0..200 {
            let layers = 1 + case % 4;
            let area = Rect::new(Point::new(0, 0), Point::new(mm(2.3), mm(1.7)));
            let mut grid = RoutingGrid::new(area, mm(0.1), layers).unwrap();
            for i in 0..grid.len() {
                grid.cost[i] = match rnd() % 10 {
                    0 => BLOCKED,
                    1 => 1_000_000,
                    2 | 3 => 20 + rnd() % 30,
                    _ => 10,
                };
                grid.owner[i] = if rnd().is_multiple_of(25) {
                    7
                } else {
                    u32::MAX
                };
                grid.via_penalty[i] = match rnd() % 8 {
                    0 => INF,
                    1 => 150,
                    _ => 0,
                };
            }
            for e in grid.dir_extra.iter_mut() {
                *e = rnd() % 3 * 5;
            }
            let req = WaveRequest {
                net: case % 9,
                sources: (0..1 + rnd() % 3)
                    .map(|_| rnd() % grid.len() as u32)
                    .collect(),
                via_cost: 30 + rnd() % 300,
                targets: vec![],
                min_step: 0,
                window: None,
            };
            let want = CpuSolver.solve_sync(&grid, &req);
            let got = SweepSolver::default().solve_sync(&grid, &req);
            assert_eq!(got, want, "case {case}");
        }
    }

    /// In a straight corridor one round finds the path; each turn needs about one more.
    #[test]
    fn rounds_follow_turns_not_length() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(20.0), mm(2.0)));
        let mut grid = RoutingGrid::new(area, mm(0.1), 1).unwrap();
        grid.cost.iter_mut().for_each(|c| *c = 10);
        let req = WaveRequest {
            net: 0,
            sources: vec![grid.idx(0, 0, 0)],
            via_cost: 0,
            targets: vec![grid.idx(grid.nx - 1, 0, 0)],
            min_step: 10,
            window: None,
        };
        let mut s = SweepSolver::default();
        s.solve_sync(&grid, &req);
        // One round that fills everything (the row, then every column), one to confirm.
        assert_eq!(s.stats.max_rounds, 2);
    }

    /// A windowed field equals the CPU reference with the same window, cell for cell.
    #[test]
    fn window_matches_cpu_window() {
        let mut rnd = rng(0x0bad_cafe);
        let area = Rect::new(Point::new(0, 0), Point::new(mm(4.0), mm(3.0)));
        for case in 0..100 {
            let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
            for c in grid.cost.iter_mut() {
                *c = if rnd().is_multiple_of(9) {
                    BLOCKED
                } else {
                    10 + rnd() % 3 * 10
                };
            }
            let (a, b) = (rnd() % grid.nx, rnd() % grid.nx);
            let (c, d) = (rnd() % grid.ny, rnd() % grid.ny);
            let req = WaveRequest {
                net: 0,
                sources: (0..3).map(|_| rnd() % grid.len() as u32).collect(),
                via_cost: 50,
                targets: vec![],
                min_step: 0,
                window: Some((a.min(b), c.min(d), a.max(b), c.max(d))),
            };
            let want = CpuSolver.solve_sync(&grid, &req);
            let mut sw = SweepSolver::default();
            assert_eq!(sw.solve_sync(&grid, &req), want, "case {case}");
            assert!(sw.stats.window_fraction() <= 1.0);
        }
    }
}
