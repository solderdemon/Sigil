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
    DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver, WindowProblem,
    solver::INF,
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
    /// Ask the router for batched solves ([`WavefrontSolver::solve_batch`]), as the GPU
    /// does: the CPU reference of the batched path.
    pub batched: bool,
}

impl SweepSolver {
    pub fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        let p = WindowProblem::extract(grid, req);
        let local = self.solve_problem(&p);
        let mut dist = vec![INF; grid.len()];
        for (i, &v) in local.iter().enumerate() {
            dist[p.global(i as u32) as usize] = v;
        }
        DistanceField::new(dist)
    }

    fn solve_problem(&mut self, p: &WindowProblem) -> Vec<u32> {
        let (d, rounds) = p.solve_sweep();
        let s = &mut self.stats;
        s.solves += 1;
        s.rounds += rounds as u64;
        s.max_rounds = s.max_rounds.max(rounds);
        s.window_cells += p.len() as u64;
        s.grid_cells += (p.nx * p.ny * p.nl) as u64;
        d
    }
}

impl WavefrontSolver for SweepSolver {
    fn name(&self) -> &str {
        "cpu-sweep"
    }

    fn sweep_stats(&self) -> Option<SweepStats> {
        Some(self.stats.clone())
    }

    fn batched(&self) -> bool {
        self.batched
    }

    async fn solve_batch(
        &mut self,
        problems: &[WindowProblem],
    ) -> Result<Vec<Vec<u32>>, RouteError> {
        if problems.iter().any(|p| p.bend_cost > 0) {
            return Err(no_bends());
        }
        Ok(problems.iter().map(|p| self.solve_problem(p)).collect())
    }

    async fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        if grid.bend_cost > 0 {
            return Err(no_bends());
        }
        Ok(self.solve_sync(grid, req))
    }
}

/// The error of a solver without direction states asked for a bend cost (ADR-0004).
// TODO(phase 1): bends in the sweep solvers (direction states per cell, or a post-pass).
pub fn no_bends() -> RouteError {
    RouteError::Backend(
        "bend cost (--bend-cost) needs the CPU A* backend (-b cpu); sweep and GPU solvers \
         have no direction states yet"
            .into(),
    )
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
            let want = CpuSolver::default().solve_sync(&grid, &req);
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
            let want = CpuSolver::default().solve_sync(&grid, &req);
            let mut sw = SweepSolver::default();
            assert_eq!(sw.solve_sync(&grid, &req), want, "case {case}");
            assert!(sw.stats.window_fraction() <= 1.0);
        }
    }
}
