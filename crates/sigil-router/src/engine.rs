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
//!   `via_penalty = INF`, on every layer: vias are through), and no centre line closer
//!   than `clearance + width / 2`. The clearance is the larger one of the two nets. The
//!   grid's pad rings are sized for the pad's clearance and the default width; nets that
//!   need more get the bans of their rule class on top (`congestion`, ADR-0011).
//! * Tracks and vias that are on the board before routing are hard obstacles like pads and
//!   are never moved. Pads they already join are one terminal, and their own net may
//!   connect anywhere on them (see `nets::terminals`).
//! * Keep-out areas are hard for every net: blocked cells for tracks, bans for vias.
//! * Layers that are power or ground planes are closed to tracks; vias pass. A net with a
//!   plane there does not grow a tree: each pad is connected to the plane, or to copper of
//!   the net that already is, whichever is nearer (see `nets::terminals`, ADR-0010).
//!   Pours on signal layers are ignored: tracks of other nets may cut them up.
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

use sigil_core::{Board, Fill, LayerId, NetId, Nm};
use tracing::{debug, info};

use crate::{RouteError, RoutingGrid, WavefrontSolver, parallel::Executor};

pub use geometry::backtrace;
pub use negotiate::BATCH_MARGIN;
pub use options::{RouteOptions, RouteResult};

use congestion::{Congestion, PadBans};
use geometry::emit_geometry;
use nets::{NetState, install, net_states};
use workers::Worker;

/// How often the planes are checked for pads cut off by the vias of other nets.
const PLANE_ROUNDS: u32 = 4;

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
        let fills = Fill::on_plane_layers(board);
        let bans = PadBans::new(&grid, board, &self.options, &fills);
        let mut nets = net_states(&grid, board, &bans, &self.options, &fills);
        let mut cong = Congestion::new(&mut grid, bans, self.options.present_factor);
        let mut out = RouteResult {
            grid_cells: grid.len() as u64,
            ..Default::default()
        };
        let mut workers = self.fork_workers(&grid, &cong);

        let mut conflicted = self
            .negotiate(
                &mut grid,
                board,
                &mut nets,
                &mut cong,
                &mut workers,
                &mut out,
            )
            .await?;
        self.settle_planes(
            &mut grid,
            board,
            &mut nets,
            &mut conflicted,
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
            // The clean-up moves vias, too.
            self.settle_planes(
                &mut grid,
                board,
                &mut nets,
                &mut conflicted,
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

    /// Vias of other nets make holes in the planes. Look at what is left of them, and
    /// route the nets with pads that were cut off again, with the terminals that the planes
    /// have now; repeat while it helps.
    #[allow(clippy::too_many_arguments)]
    async fn settle_planes(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        conflicted: &mut Vec<bool>,
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        if nets.iter().all(|n| n.planes == 0) {
            return Ok(());
        }
        let mut missing = missing(grid, board, nets, conflicted);
        for round in 0..PLANE_ROUNDS {
            let cut: Vec<usize> = (0..nets.len())
                .filter(|&k| nets[k].planes > 0 && nets[k].routed && !conflicted[k])
                .filter(|&k| missing.nets.contains(&nets[k].id))
                .collect();
            if cut.is_empty() {
                break;
            }
            info!(
                round,
                nets = cut.len(),
                missing = missing.connections,
                "planes cut up"
            );
            let before = (nets.to_vec(), conflicted.clone());
            let fills = Fill::on_plane_layers(&missing.routed);
            let mut now = net_states(grid, board, &cong.bans, &self.options, &fills);
            for &k in &cut {
                if let Some(i) = now.iter().position(|n| n.id == nets[k].id) {
                    install(grid, board, cong, &mut nets[k], None);
                    let n = now.swap_remove(i);
                    (nets[k].terminals, nets[k].planes) = (n.terminals, n.planes);
                }
            }
            // `present` stays as high as it is, so the other nets hardly move: if they
            // did, their vias would cut the planes somewhere else.
            *conflicted = self
                .negotiate(grid, board, nets, cong, workers, out)
                .await?;
            let after = self::missing(grid, board, nets, conflicted);
            if after.connections >= missing.connections {
                // No better: put everything back.
                for (net, old) in nets.iter_mut().zip(before.0) {
                    let paths = old.routed.then_some(old.paths);
                    (net.terminals, net.planes) = (old.terminals, old.planes);
                    install(grid, board, cong, net, paths);
                }
                *conflicted = before.1;
                break;
            }
            missing = after;
        }
        Ok(())
    }
}

/// What the routing so far leaves open, measured by the DRC.
struct Missing {
    connections: usize,
    nets: Vec<NetId>,
    /// `board` with the copper of the routed, conflict-free nets.
    routed: Board,
}

fn missing(grid: &RoutingGrid, board: &Board, nets: &[NetState], conflicted: &[bool]) -> Missing {
    let mut copper = RouteResult::default();
    for (net, _) in nets
        .iter()
        .zip(conflicted)
        .filter(|(n, c)| n.routed && !**c)
    {
        emit_net(grid, board, net, &mut copper);
    }
    let mut routed = board.clone();
    copper.apply(&mut routed);
    let report = sigil_core::drc::check(&routed);
    Missing {
        connections: report.unconnected,
        nets: report.incomplete_nets,
        routed,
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
    // No steps in a plane layer, whatever the cell; layer changes are not affected.
    for l in (0..grid.nl as usize).filter(|&l| board.is_plane_layer(LayerId(l as u8))) {
        (grid.dir_extra[2 * l], grid.dir_extra[2 * l + 1]) = (u32::MAX, u32::MAX);
        grid.diag_extra[l] = u32::MAX;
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

/// Copper of one net into `out`, as found on the grid.
fn emit_net(grid: &RoutingGrid, board: &Board, net: &NetState, out: &mut RouteResult) {
    for path in &net.paths {
        emit_geometry(grid, board, net.id, path, out);
    }
    for e in escape::used(&net.escapes, &net.paths) {
        out.tracks.extend(e.tracks.iter().cloned());
    }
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
            emit_net(grid, board, net, out);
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
