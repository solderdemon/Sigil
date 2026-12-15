//! Router: negotiated-congestion ("PathFinder") rip-up and reroute on top of any
//! [`WavefrontSolver`].
//!
//! * Pads are hard obstacles (grid `owner`); routed copper is **not** — nets may overlap
//!   while they negotiate.
//! * Each routed net has two *footprints*:
//!   - track footprint: cells where another net's centre line would violate clearance
//!     (within the track keep-out of our centre line, within the via keep-out of our vias);
//!   - via footprint: cells where another net's **via** would violate clearance (within the
//!     via keep-out of our centre line on any layer — through vias span all layers).
//!
//!   `occ[c]` / `vocc[c]` count how many nets' footprints cover cell `c`.
//! * A net is in **conflict** if its centre line is in another net's track footprint or one
//!   of its vias is in another net's via footprint. Both nets of a conflict are rerouted.
//! * Cost of entering a cell: `SCALE · (1 + history) · (1 + present · occ_others)`;
//!   a via additionally pays `SCALE · (1 + history) · present · vocc_others` (grid
//!   `via_penalty`), so negotiation also sees via clearance.
//!   After every iteration conflicted cells gain history and `present` grows, so nets
//!   that have alternatives move away until nobody conflicts (McMurchie & Ebeling, 1995).
//! * Iteration 0 routes all nets; later iterations rip up and reroute only conflicted
//!   or failed nets.
//! * Nets still in conflict when the iteration budget runs out are reported as failed
//!   and left out of the output, so the result is clearance-clean on the grid.
//! * Pad keep-outs that depend on who is routing are hard and lifted only for the pad's
//!   own net: no via closer than `clearance + via_radius` to another net's pad (grid
//!   `via_penalty = INF`, on every layer: vias are through), and for nets wider than the
//!   default track no centre line closer than `clearance + max_width / 2` to another
//!   net's pad (the grid's pad rings are sized for the default width).
//!
//! * Tracks and vias that are on the board before routing are hard obstacles like pads and
//!   are never moved. Pads they already join are one terminal, and their own net may
//!   connect anywhere on them (see `nets::terminals`).
//! * Keep-out areas are hard for every net: blocked cells for tracks, bans for vias.
//!
//! TODO(phase 1): track–track footprints test cell centres only; a track end next to
//! another net's segment can be up to ~16 µm short (see `RoutingGrid::track_keepout`).
//! Not seen on the reference boards; the DRC in `sigil bench` would report it.
//!
//! Per net, a Steiner-ish tree grows from the first pad: each wavefront starts from the
//! whole tree and connects the nearest unconnected pad.
//!
//! The stages of [`Router::route`], one module each:
//!
//! * `nets` — what has to be connected, in which order;
//! * `negotiate` — the PathFinder loop, on `congestion` (costs and pad bans), with nets
//!   searched one by one (`search`), in lockstep (`lockstep`) or on threads (`workers`);
//! * `cleanup` — fewer vias and shorter paths after convergence;
//! * `escape` — exact copper out of pads too tightly spaced for the grid;
//! * `geometry` — backtrace, footprints, cells → tracks and vias.

mod cleanup;
mod congestion;
mod escape;
mod geometry;
mod lockstep;
mod negotiate;
mod nets;
mod options;
mod search;
#[cfg(test)]
mod tests;
mod workers;

use std::sync::Arc;

use sigil_core::{Board, Nm};
use tracing::{debug, info};

use crate::{RouteError, RoutingGrid, WavefrontSolver, parallel::Executor};

pub use geometry::backtrace;
pub use negotiate::BATCH_MARGIN;
pub use options::{RouteOptions, RouteResult};

use congestion::{Congestion, PadBans};
use geometry::emit_geometry;
use nets::{NetState, net_states};

/// Fixed-point scale of the cost of one free cell.
const SCALE: f32 = 10.0;

pub struct Router<S: WavefrontSolver> {
    pub solver: S,
    pub options: RouteOptions,
    /// Runs the nets of a PathFinder batch at once (same output as without; ADR-0006).
    /// Used with `batch > 1` and a solver that can [`WavefrontSolver::fork`].
    pub executor: Option<Arc<dyn Executor>>,
}

impl<S: WavefrontSolver> Router<S> {
    pub fn new(solver: S, options: RouteOptions) -> Self {
        Self {
            solver,
            options,
            executor: None,
        }
    }

    /// Route the nets of each batch in parallel on `executor` (ADR-0006).
    pub fn with_executor(mut self, executor: Arc<dyn Executor>) -> Self {
        self.executor = Some(executor);
        self
    }

    pub async fn route(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let mut grid = prepare_grid(board, &self.options, self.solver.name())?;
        let bans = PadBans::new(&grid, board);
        let mut nets = net_states(&grid, board, &bans, &self.options);
        let mut cong = Congestion::new(&mut grid, bans, self.options.present_factor);
        let mut out = RouteResult {
            grid_cells: grid.len() as u64,
            ..Default::default()
        };
        let mut workers = self.fork_workers(&grid, &cong);

        let conflicted = self
            .negotiate(
                &mut grid,
                board,
                &mut nets,
                &mut cong,
                &mut workers,
                &mut out,
            )
            .await?;
        if conflicted.iter().all(|&c| !c) && nets.iter().all(|n| n.routed) {
            self.cleanup_vias(
                &mut grid,
                board,
                &mut nets,
                &mut cong,
                &mut workers,
                &mut out,
            )
            .await?;
        }
        emit(&grid, board, &nets, &conflicted, &self.options, &mut out);
        out.sweep = self.solver.sweep_stats();
        Ok(out)
    }
}

/// The routing grid of `board` with the static part of the cost model from `options`:
/// preferred directions, 45° steps, bend cost. `solver` is only logged.
fn prepare_grid(
    board: &Board,
    options: &RouteOptions,
    solver: &str,
) -> Result<RoutingGrid, RouteError> {
    let rules = &board.rules;
    let pitch = options
        .pitch
        .unwrap_or((rules.track_width + rules.clearance) / 2);
    let mut grid = RoutingGrid::from_board(board, pitch)?;
    // Preferred direction: even layers horizontal, odd layers vertical.
    let wrong = (options.wrong_way_cost * SCALE).round() as u32;
    for l in 0..grid.nl as usize {
        let (h, v) = if l % 2 == 0 { (0, wrong) } else { (wrong, 0) };
        (grid.dir_extra[2 * l], grid.dir_extra[2 * l + 1]) = (h, v);
    }
    if options.diagonal {
        // No corner cutting keeps a diagonal inside the square of four passable cells;
        // that square is clear of a pad's keep-out only if the keep-out disc is wider
        // than the square's diagonal (2d > p·√2): the pad's ring cannot hide inside it.
        let d_min = board
            .nets
            .iter()
            .map(|n| board.clearance_of(n.id))
            .fold(rules.clearance, Nm::min)
            + rules.track_width / 2;
        if (d_min as f64) * 2.0 > pitch as f64 * std::f64::consts::SQRT_2 {
            grid.diagonal = true;
            let extra = (options.diagonal_cost * SCALE).round() as u32;
            grid.diag_extra.iter_mut().for_each(|e| *e = extra);
        } else {
            tracing::warn!(
                pitch,
                d_min,
                "grid pitch too coarse for 45° steps; disabled"
            );
        }
    }
    // Per 45° of turn, in grid cost units.
    grid.bend_cost = (options.bend_cost * SCALE / 2.0).round() as u32;
    info!(
        solver,
        nx = grid.nx,
        ny = grid.ny,
        nl = grid.nl,
        pitch,
        "routing grid built"
    );
    Ok(grid)
}

/// Copper of the routed, conflict-free nets into `out`, then the geometric post-passes.
fn emit(
    grid: &RoutingGrid,
    board: &Board,
    nets: &[NetState],
    conflicted: &[bool],
    options: &RouteOptions,
    out: &mut RouteResult,
) {
    for (k, net) in nets.iter().enumerate() {
        if net.routed && !conflicted[k] {
            for path in &net.paths {
                emit_geometry(grid, board, net.id, path, out);
            }
            for e in escape::used(&net.escapes, &net.paths) {
                out.tracks.extend(e.tracks.iter().cloned());
            }
            out.routed.push(net.id);
        } else {
            if conflicted[k] {
                out.conflicts += 1;
            }
            debug!(net = ?net.id, routed = net.routed, "net failed");
            out.failed.push(net.id);
        }
    }
    let merged = crate::vias::merge_close_vias(board, &mut out.tracks, &mut out.vias);
    if merged > 0 {
        info!(merged, "close vias merged");
    }
    // Repeated while it gains: moved copper frees room for its neighbours.
    for pass in 0..if options.smooth { 4 } else { 0 } {
        let st = crate::smooth::smooth(board, &mut out.tracks, &out.vias);
        info!(
            pass,
            chains = st.chains,
            rewritten = st.rewritten,
            before_mm = sigil_core::to_mm(st.length_before),
            after_mm = sigil_core::to_mm(st.length_after),
            "smoothing"
        );
        if st.rewritten == 0 || st.length_before - st.length_after < sigil_core::mm(1.0) {
            break;
        }
    }
    info!(
        routed = out.routed.len(),
        failed = out.failed.len(),
        iterations = out.iterations,
        "routing done"
    );
}
