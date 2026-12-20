//! The backend-agnostic hot loop: multi-source shortest-path ("wavefront") expansion.

use std::{
    future::Future,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{CellIdx, RouteError, RoutingGrid, WindowProblem};

/// Monotonic epoch generator so batching solvers know whether a base [`RoutingGrid`]
/// (`owner` or `cost`/`via_penalty`) changed since the previous call without comparing
/// arrays.
pub fn next_grid_epoch() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Sparse cell override `(cell, cost, via_penalty)` on top of a shared base
/// [`RoutingGrid`], where `cost` is the raw grid cell cost (not yet owner-filtered).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellDelta {
    pub cell: CellIdx,
    pub cost: u32,
    pub via_penalty: u32,
}

/// One goal-directed search on a shared base [`RoutingGrid`] + sparse [`CellDelta`]s.
#[derive(Debug, Clone)]
pub struct GridProblem {
    /// Persistent slot (`0..max_slots`) in the solver's device buffer. When `reuse_cost`
    /// is `true`, the problem keeps the exact same `(slot, net, window, deltas)` as the
    /// previous call with the same `grid_epoch`, so its materialized costs stay valid.
    pub slot: u32,
    pub reuse_cost: bool,
    /// Compute the unpruned full field in this slot so subsequent steps of a growing
    /// multi-pin net can continue from `dist` (`added_from > 0`, ADR-0015 on GPU).
    pub full_field: bool,
    /// Index in `sources` where newly added tree cells start (`0` = fresh search). When
    /// the slot already holds an unpruned `dist` field from the previous step, only
    /// `sources[added_from..]` need to be seeded at `0`.
    pub added_from: usize,
    pub net: u32,
    pub via_cost: u32,
    pub min_step: u32,
    pub window: Option<CellBox>,
    pub deltas: Vec<CellDelta>,
    pub sources: Vec<CellIdx>,
    pub targets: Vec<CellIdx>,
}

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
#[derive(Debug, Clone)]
pub struct DistanceField {
    pub dist: Vec<u32>,
    /// With a bend cost (`RoutingGrid::bend_cost > 0`): distance of every search state
    /// `cell · dir_states(grid) + dir_slot(grid, dir)` — the cell entered moving in
    /// direction `dir` ([`NO_DIR`] = from a source or by a via) — stored **bit-inverted**
    /// (`!d`, so unreached = 0 and the array can come from lazily zeroed memory); read
    /// it with [`Self::state`]. `dist` is then the minimum over a cell's states. Empty
    /// without a bend cost.
    pub states: Vec<u32>,
    /// Cells whose `dist` is not [`INF`], when the solver tracked them: such a field can
    /// go back to its solver ([`WavefrontSolver::recycle`]), which resets only these
    /// cells instead of filling a whole new grid-sized array for the next search.
    pub touched: Option<Vec<u32>>,
    /// Where the search stopped, for [`WavefrontSolver::solve_more`].
    pub(crate) resume: Option<Box<crate::cpu::Resume>>,
}

/// Fields are equal if their distances are: `touched` is bookkeeping for reuse.
impl PartialEq for DistanceField {
    fn eq(&self, other: &Self) -> bool {
        self.dist == other.dist && self.states == other.states
    }
}

impl Eq for DistanceField {}

impl DistanceField {
    /// A field without per-direction states.
    pub fn new(dist: Vec<u32>) -> Self {
        Self {
            dist,
            states: Vec::new(),
            touched: None,
            resume: None,
        }
    }

    /// Distance of search state `s` (see [`Self::states`]).
    #[inline]
    pub fn state(&self, s: u32) -> u32 {
        !self.states[s as usize]
    }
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
/// `WaveRequest::window` are impassable. With `grid.bend_cost > 0` the search runs on
/// (cell, direction) states and an in-plane step also pays [`turn_cost`] for the turn
/// from the previous step (ADR-0004); solvers that cannot do that must refuse.
/// Winning `(target_cell, path)` of a [`GridProblem`], or `None` if unreachable.
pub type GridPath = Option<(CellIdx, Vec<CellIdx>)>;

/// Solve a batch of [`GridProblem`]s against a shared `base` [`RoutingGrid`].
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

    /// The next search of a growing net. `field` came from this solver for the same net on
    /// the same unchanged grid, with the same costs and window; since then `added` became
    /// sources (`req.sources` holds all of them) and targets may have been dropped, none
    /// added. Same answer as [`Self::solve`] wherever `req.targets` lets the caller look.
    /// Default: search again from the start.
    fn solve_more(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        field: DistanceField,
        added: &[CellIdx],
    ) -> impl Future<Output = Result<DistanceField, RouteError>> {
        let _ = added;
        self.recycle(field);
        self.solve(grid, req)
    }

    /// Take back a field this solver returned, once the caller is done with it, to reuse
    /// its memory. Default: drop it.
    fn recycle(&mut self, field: DistanceField) {
        drop(field);
    }

    /// An independent blocking copy of this solver for another thread (exact parallel
    /// PathFinder, [`crate::parallel`]); `None` = this solver cannot be forked.
    fn fork(&self) -> Option<Box<dyn crate::parallel::SyncSolver>> {
        None
    }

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

    /// Solve a batch of [`GridProblem`]s against a shared `base` [`RoutingGrid`] (whose
    /// `(owner_epoch, grid_epoch)` identify when `base.owner` and `base.cost`/`via_penalty`
    /// last changed) and return `(winning_target, path)` for each problem (`None` if no
    /// target is reachable inside the window).
    fn solve_grid_paths(
        &mut self,
        base: &RoutingGrid,
        epochs: (u64, u64),
        problems: &[GridProblem],
    ) -> impl Future<Output = Result<Vec<GridPath>, RouteError>> {
        let _ = epochs;
        let mut grid = base.clone();
        let mut wps = Vec::with_capacity(problems.len());
        let mut saved: Vec<(usize, u32, u32)> = Vec::new();
        for p in problems {
            saved.clear();
            for &d in &p.deltas {
                let i = d.cell as usize;
                saved.push((i, grid.cost[i], grid.via_penalty[i]));
                grid.cost[i] = d.cost;
                grid.via_penalty[i] = d.via_penalty;
            }
            let req = WaveRequest {
                net: p.net,
                sources: p.sources.clone(),
                via_cost: p.via_cost,
                targets: p.targets.clone(),
                min_step: p.min_step,
                window: p.window,
            };
            wps.push(WindowProblem::extract(&grid, &req));
            for &(i, c, vp) in saved.iter().rev() {
                grid.cost[i] = c;
                grid.via_penalty[i] = vp;
            }
        }
        let targets: Vec<Vec<CellIdx>> = problems.iter().map(|p| p.targets.clone()).collect();
        async move {
            let fields = self.solve_batch(&wps).await?;
            Ok(wps
                .iter()
                .zip(&fields)
                .zip(&targets)
                .map(|((wp, f), tgts)| {
                    let dist_of = |c: CellIdx| wp.local(c).map_or(INF, |i| f[i as usize]);
                    let target = *tgts.iter().min_by_key(|&&c| (dist_of(c), c))?;
                    let local = wp.local(target).filter(|&t| f[t as usize] != INF)?;
                    Some((target, wp.backtrace(f, local)))
                })
                .collect())
        }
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
#[inline]
pub fn neighbours(grid: &RoutingGrid, i: CellIdx) -> impl Iterator<Item = (CellIdx, Step)> {
    neighbours_at(grid, i, grid.coords(i))
}

/// [`neighbours`] of `i` with its coordinates `(x, y, l)`.
#[inline(always)]
pub(crate) fn neighbours_at(
    grid: &RoutingGrid,
    i: CellIdx,
    (x, y, l): (u32, u32, u32),
) -> impl Iterator<Item = (CellIdx, Step)> {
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
    step_cost_at(grid, req, from, to, step, to / (grid.nx * grid.ny))
}

/// [`step_cost`] with the layer of `to` (of no interest for a via).
#[inline(always)]
pub(crate) fn step_cost_at(
    grid: &RoutingGrid,
    req: &WaveRequest,
    from: CellIdx,
    to: CellIdx,
    step: Step,
    l: u32,
) -> Option<u32> {
    if !grid.passable(to, req.net) || !req.in_window(grid, to) {
        return None;
    }
    let c = grid.cost[to as usize];
    let l = l as usize;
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

/// Direction of the step `from → to` for the bend-aware search: in-plane steps are
/// numbered counter-clockwise in 45° units, `0` = +x, `2` = +y, `4` = −x, `6` = −y (odd =
/// diagonals); a layer change is [`NO_DIR`].
#[inline]
pub fn step_dir(grid: &RoutingGrid, from: CellIdx, to: CellIdx) -> u8 {
    let (fx, fy, fl) = grid.coords(from);
    let (tx, ty, tl) = grid.coords(to);
    if fl != tl {
        return NO_DIR;
    }
    match (tx as i64 - fx as i64, ty as i64 - fy as i64) {
        (1, 0) => 0,
        (1, 1) => 1,
        (0, 1) => 2,
        (-1, 1) => 3,
        (-1, 0) => 4,
        (-1, -1) => 5,
        (0, -1) => 6,
        _ => 7,
    }
}

/// "No direction": the direction of a layer change, and the state of a source cell (and
/// of vias straight above/below it). The first in-plane step from it pays no turn.
pub const NO_DIR: u8 = 8;

/// Search states per cell in the bend-aware search. With 45° steps: the 8 directions +
/// [`NO_DIR`]. On the orthogonal grid only the *axis* matters — horizontal, vertical,
/// [`NO_DIR`] — since every turn there is 90°; a reversal along the same axis would
/// revisit a cell and is never part of a shortest path (all steps cost > 0), so the
/// distances equal those over 4 directions with fewer states. (Through a via a reversal
/// is possible and counts as straight on this grid: turns are by axis.)
#[inline]
pub fn dir_states(grid: &RoutingGrid) -> u32 {
    if grid.diagonal { 9 } else { 3 }
}

/// State slot of a step direction (`< dir_states(grid)`).
#[inline]
pub fn dir_slot(grid: &RoutingGrid, dir: u8) -> u32 {
    match (grid.diagonal, dir) {
        (true, d) => d as u32,
        (false, NO_DIR) => 2,
        (false, d) => (d as u32 / 2) % 2,
    }
}

/// Extra cost of a step in direction `next` from a state in slot `prev`:
/// `grid.bend_cost` per 45° of turn (straight 0, 45° 1×, 90° 2×, 135° 3×). With 45°
/// steps a U-turn is not allowed (`None`). The first step out of a source turns for free;
/// a layer change costs no turn and keeps the direction (the solver carries the slot
/// through the via), so a corner made with a via pays like any other corner.
#[inline]
pub fn turn_cost(grid: &RoutingGrid, prev: u32, next: u8) -> Option<u32> {
    let none = dir_slot(grid, NO_DIR);
    if prev == none || next == NO_DIR {
        return Some(0);
    }
    if !grid.diagonal {
        let turned = prev != dir_slot(grid, next);
        return Some(if turned {
            grid.bend_cost.saturating_mul(2)
        } else {
            0
        });
    }
    let d = (prev as u8).abs_diff(next);
    match d.min(8 - d) {
        4 => None,
        units => Some(grid.bend_cost.saturating_mul(units as u32)),
    }
}
