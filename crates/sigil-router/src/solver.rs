//! The backend-agnostic hot loop: multi-source shortest-path ("wavefront") expansion.

use std::future::Future;

use crate::{CellIdx, RouteError, RoutingGrid};

/// "Unreached" distance.
pub const INF: u32 = u32::MAX;

/// One wavefront expansion.
#[derive(Debug, Clone)]
pub struct WaveRequest {
    /// Net being routed; cells owned by other nets are walls.
    pub net: u32,
    /// Start cells (distance 0). Usually the already-connected part of the net.
    pub sources: Vec<CellIdx>,
    /// Extra cost of moving between adjacent layers.
    pub via_cost: u32,
    /// Optional goal cells. A solver *may* stop once the nearest one (by `(dist, index)`)
    /// is final; distances of cells farther than it are then unspecified (≥ true value).
    /// Empty = compute the full field.
    pub targets: Vec<CellIdx>,
    /// Lower bound on the cost of any in-plane step (every passable `cost` is at least
    /// this). With `targets`, a solver *may* use it for goal-directed search (A*);
    /// `0` = no bound known. The rules for `targets` above still hold: the nearest
    /// target and every cell on a shortest path to it must come out exact.
    pub min_step: u32,
}

/// Distance from the nearest source to every cell ([`INF`] = unreachable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistanceField {
    pub dist: Vec<u32>,
}

/// Cost model shared by all solvers (CPU and GPU *must* agree):
/// stepping into cell `c` costs `grid.cost[c]`; a layer change additionally costs
/// `via_cost + grid.via_penalty[c]` (all saturating, so `via_penalty == INF` bans
/// layer changes into `c`).
/// Neighbourhood: 4 in-plane + up/down layer.
pub trait WavefrontSolver {
    fn name(&self) -> &str;

    fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> impl Future<Output = Result<DistanceField, RouteError>>;
}

/// Neighbours of `i` (no passability check).
pub fn neighbours(grid: &RoutingGrid, i: CellIdx) -> impl Iterator<Item = (CellIdx, bool)> {
    let (x, y, l) = grid.coords(i);
    let plane = grid.nx * grid.ny;
    let mut out: [(CellIdx, bool); 6] = [(0, false); 6];
    let mut n = 0;
    let mut push = |c: CellIdx, via: bool| {
        out[n] = (c, via);
        n += 1;
    };
    if x > 0 {
        push(i - 1, false);
    }
    if x + 1 < grid.nx {
        push(i + 1, false);
    }
    if y > 0 {
        push(i - grid.nx, false);
    }
    if y + 1 < grid.ny {
        push(i + grid.nx, false);
    }
    if l > 0 {
        push(i - plane, true);
    }
    if l + 1 < grid.nl {
        push(i + plane, true);
    }
    out.into_iter().take(n)
}

/// Cost of stepping into `to` (via flag = layer change). `None` if impassable.
#[inline]
pub fn step_cost(grid: &RoutingGrid, req: &WaveRequest, to: CellIdx, via: bool) -> Option<u32> {
    if !grid.passable(to, req.net) {
        return None;
    }
    let c = grid.cost[to as usize];
    Some(if via {
        c.saturating_add(req.via_cost)
            .saturating_add(grid.via_penalty[to as usize])
    } else {
        c
    })
}
