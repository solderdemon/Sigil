//! The backend-agnostic hot loop: multi-source shortest-path ("wavefront") expansion.

use std::future::Future;

use crate::{CellIdx, RouteError, RoutingGrid, WindowProblem};

/// "Unreached" distance.
pub const INF: u32 = u32::MAX;

/// Inclusive cell box `(x0, y0, x1, y1)`, on every layer.
pub type CellBox = (u32, u32, u32, u32);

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
    /// Optional search window: cells outside it are impassable (distance [`INF`]) and
    /// sources outside it are ignored. Part of the cost model (`step_cost`), so every
    /// solver honours the same window (ADR-0002). `None` = the whole grid.
    pub window: Option<CellBox>,
}

impl WaveRequest {
    /// Whether cell `i` is inside the window (always true without one).
    #[inline]
    pub fn in_window(&self, grid: &RoutingGrid, i: CellIdx) -> bool {
        let Some((x0, y0, x1, y1)) = self.window else {
            return true;
        };
        let (x, y, _) = grid.coords(i);
        (x0..=x1).contains(&x) && (y0..=y1).contains(&y)
    }
}

/// Distance from the nearest source to every cell ([`INF`] = unreachable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistanceField {
    pub dist: Vec<u32>,
}

/// Cost model shared by all solvers (CPU and GPU *must* agree):
/// stepping into cell `c` on layer `l` costs `grid.cost[c]`, plus
/// `grid.dir_extra[2l]` for a horizontal step or `grid.dir_extra[2l + 1]` for a vertical
/// one (preferred routing direction per layer); a layer change instead adds
/// `via_cost + grid.via_penalty[c]`. All saturating, so `via_penalty == INF` bans layer
/// changes into `c`. Neighbourhood: 4 in-plane + up/down layer; with `grid.diagonal` also
/// the 4 diagonal neighbours: a 45° step costs [`diag_cost`]`(cost[c])` +
/// `grid.diag_extra[l]` and is allowed only if both cells it cuts past, `(from.x, to.y)`
/// and `(to.x, from.y)`, are passable (no corner cutting — that is what keeps diagonal
/// segments clear of pads and of other nets, see `engine`). Cells outside
/// `WaveRequest::window` are impassable.
pub trait WavefrontSolver {
    fn name(&self) -> &str;

    /// Counters of the sweep prototype ([`crate::sweep`]); `None` for other solvers.
    fn sweep_stats(&self) -> Option<crate::sweep::SweepStats> {
        None
    }

    fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> impl Future<Output = Result<DistanceField, RouteError>>;

    /// Whether the router should hand this solver whole batches of searches
    /// ([`Self::solve_batch`]) instead of one [`Self::solve`] at a time (ADR-0002).
    fn batched(&self) -> bool {
        false
    }

    /// Exact distance fields of many independent window problems at once (one per net of
    /// a batch), each in its problem's local indexing. Must equal
    /// [`WindowProblem::solve_sweep`] cell for cell. Default: the CPU reference.
    fn solve_batch(
        &mut self,
        problems: &[WindowProblem],
    ) -> impl Future<Output = Result<Vec<Vec<u32>>, RouteError>> {
        let out = problems.iter().map(|p| p.solve_sweep().0).collect();
        async move { Ok(out) }
    }
}

/// Kind of move between neighbouring cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Along x, same layer.
    H,
    /// Along y, same layer.
    V,
    /// Layer change (a via).
    Via,
    /// 45° in-plane step (only with `RoutingGrid::diagonal`).
    D,
}

/// Cost of a 45° step into a cell of cost `c`: `c + ⌊29c / 70⌋` ≈ `c·√2` (29/70 =
/// 0.41429), saturating, in integer arithmetic that never overflows (also in WGSL).
#[inline]
pub fn diag_cost(c: u32) -> u32 {
    if c == INF {
        return INF;
    }
    c.saturating_add((c / 70) * 29 + (c % 70) * 29 / 70)
}

/// Neighbours of `i` (no passability check).
pub fn neighbours(grid: &RoutingGrid, i: CellIdx) -> impl Iterator<Item = (CellIdx, Step)> {
    let (x, y, l) = grid.coords(i);
    let plane = grid.nx * grid.ny;
    let mut out: [(CellIdx, Step); 10] = [(0, Step::H); 10];
    let mut n = 0;
    let mut push = |c: CellIdx, s: Step| {
        out[n] = (c, s);
        n += 1;
    };
    if x > 0 {
        push(i - 1, Step::H);
    }
    if x + 1 < grid.nx {
        push(i + 1, Step::H);
    }
    if y > 0 {
        push(i - grid.nx, Step::V);
    }
    if y + 1 < grid.ny {
        push(i + grid.nx, Step::V);
    }
    if grid.diagonal {
        // (-1, -1), (+1, -1), (-1, +1), (+1, +1).
        let (w, e, n, s) = (x > 0, x + 1 < grid.nx, y > 0, y + 1 < grid.ny);
        if w && n {
            push(i - grid.nx - 1, Step::D);
        }
        if e && n {
            push(i - grid.nx + 1, Step::D);
        }
        if w && s {
            push(i + grid.nx - 1, Step::D);
        }
        if e && s {
            push(i + grid.nx + 1, Step::D);
        }
    }
    if l > 0 {
        push(i - plane, Step::Via);
    }
    if l + 1 < grid.nl {
        push(i + plane, Step::Via);
    }
    out.into_iter().take(n)
}

/// Cost of stepping from its neighbour `from` into `to` by `step`. `None` if impassable.
#[inline]
pub fn step_cost(
    grid: &RoutingGrid,
    req: &WaveRequest,
    from: CellIdx,
    to: CellIdx,
    step: Step,
) -> Option<u32> {
    if !grid.passable(to, req.net) || !req.in_window(grid, to) {
        return None;
    }
    let c = grid.cost[to as usize];
    let l = (to / (grid.nx * grid.ny)) as usize;
    Some(match step {
        Step::H => c.saturating_add(grid.dir_extra[2 * l]),
        Step::V => c.saturating_add(grid.dir_extra[2 * l + 1]),
        Step::Via => c
            .saturating_add(req.via_cost)
            .saturating_add(grid.via_penalty[to as usize]),
        Step::D => {
            // The two cells the diagonal cuts past (same layer, inside any window that
            // holds both ends).
            let (fx, fy, _) = grid.coords(from);
            let (tx, ty, _) = grid.coords(to);
            let open = |x, y| grid.passable(grid.idx(x, y, l as u32), req.net);
            if !open(fx, ty) || !open(tx, fy) {
                return None;
            }
            diag_cost(c).saturating_add(grid.diag_extra[l])
        }
    })
}
