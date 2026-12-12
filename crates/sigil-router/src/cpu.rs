//! Reference solver: Dijkstra with a binary heap. Single-threaded, exact, easy to trust.

use std::{cmp::Reverse, collections::BinaryHeap};

use crate::{
    DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    solver::{INF, neighbours, step_cost},
};

#[derive(Debug, Default, Clone)]
pub struct CpuSolver;

impl CpuSolver {
    pub fn solve_sync(&self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        let mut dist = vec![INF; grid.len()];
        let mut heap = BinaryHeap::new();
        for &s in &req.sources {
            if grid.passable(s, req.net) {
                dist[s as usize] = 0;
                heap.push(Reverse((0u32, s)));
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
        while let Some(Reverse((d, i))) = heap.pop() {
            if d > dist[i as usize] {
                continue;
            }
            // Popped in (dist, index) order, so this is the nearest target: done.
            if !is_target.is_empty() && is_target[i as usize] {
                break;
            }
            for (n, via) in neighbours(grid, i) {
                let Some(c) = step_cost(grid, req, n, via) else {
                    continue;
                };
                let nd = d.saturating_add(c);
                if nd < dist[n as usize] {
                    dist[n as usize] = nd;
                    heap.push(Reverse((nd, n)));
                }
            }
        }
        DistanceField { dist }
    }
}

impl WavefrontSolver for CpuSolver {
    fn name(&self) -> &str {
        "cpu-dijkstra"
    }

    async fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        Ok(self.solve_sync(grid, req))
    }
}
