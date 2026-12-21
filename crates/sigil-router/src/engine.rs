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
//! * When conflicts are left at the end, single connections are taken out until there is
//!   none, and routed again past the rest where possible (`salvage`). A pad without any way
//!   to the others is left out too; the rest of its net is routed. The result is always
//!   clearance-clean on the grid; nets with something missing are reported as failed.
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
//! Footprints are exact on the grid: grid tracks run between lattice points, so a cell
//! centre that keeps the distance keeps it along both of its orthogonal steps. Escapes
//! are off the grid; next to them, a step can cut past the escape between two centres that
//! are both far enough. Their footprints therefore also hold the nearer end of every such
//! step (`geometry::edge_cells`).
//!
//! Per net, a Steiner-ish tree grows from the first pad: each wavefront starts from the
//! whole tree and connects the nearest unconnected pad.
//!
//! The stages of [`Router::route`], one module each:
//!
//! * `nets` — what has to be connected, in which order;
//! * `negotiate` — the PathFinder loop, on `congestion` (costs and pad bans), with nets
//!   searched one by one (`search`), in lockstep (`lockstep`) or on threads (`workers`);
//! * `salvage` — what stays when the negotiation did not solve every conflict;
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
mod salvage;
mod search;
mod shove;
#[cfg(test)]
mod tests;
mod workers;

use std::sync::Arc;

use sigil_core::{Board, Fill, LayerId, NetId, Nm, Track, Via};
use tracing::{debug, info};

use crate::{Progress, RouteError, RoutingGrid, Stage, Watch, WavefrontSolver, parallel::Executor};

pub use geometry::backtrace;
pub use negotiate::BATCH_MARGIN;
pub use options::{RouteOptions, RouteResult};

use congestion::{Congestion, PadBans};
use geometry::emit_geometry;
use lockstep::Lane;
use nets::{Found, NetState, install, net_states};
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
    /// Told about the progress; can end the route early (ADR-0019).
    pub watch: Option<Watch>,
    stopped: bool,
    lanes: Vec<Lane>,
}

impl<S: WavefrontSolver> Router<S> {
    pub fn new(solver: S, options: RouteOptions) -> Self {
        Self {
            solver,
            options,
            executor: None,
            watch: None,
            stopped: false,
            lanes: Vec::new(),
        }
    }

    /// Route the nets of each batch in parallel on `executor` (ADR-0006).
    pub fn with_executor(mut self, executor: Arc<dyn Executor>) -> Self {
        self.executor = Some(executor);
        self
    }

    /// Report the progress to `watch`, which can end the route early.
    pub fn with_watch(mut self, watch: Watch) -> Self {
        self.watch = Some(watch);
        self
    }

    /// Report where we are; returns whether to stop here.
    fn halt(&mut self, grid: &RoutingGrid, nets: &[NetState], at: At) -> bool {
        let Some(watch) = self.watch.as_mut().filter(|_| !self.stopped) else {
            return self.stopped;
        };
        let vias: usize = nets.iter().map(|n| n.vias.len()).sum();
        let progress = Progress {
            stage: at.stage,
            pass: at.pass,
            done: at.done,
            total: at.total,
            open: nets.iter().map(NetState::missing).sum(),
            conflicts: at.conflicts,
            vias: vias / grid.nl as usize,
        };
        self.stopped = watch(&progress).is_break();
        if self.stopped {
            info!(?progress, "stopped early");
        }
        self.stopped
    }

    pub async fn route(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        self.stopped = false;
        let with_zones = self.route_once(board).await?;
        if self.stopped || zone_layers(board, &self.options).is_empty() {
            return Ok(with_zones);
        }
        let open = |r: &RouteResult| unconnected(board, &r.tracks, &r.vias);
        let left = open(&with_zones);
        if left == 0 {
            return Ok(with_zones);
        }
        // A complete board is worth more than whole zones.
        info!(
            left,
            "not complete: again with the zones' layers for tracks"
        );
        let cost = std::mem::replace(&mut self.options.zone_track_cost, 0.0);
        let without = self.route_once(board).await;
        self.options.zone_track_cost = cost;
        let without = without?;
        Ok(if open(&without) < left {
            without
        } else {
            with_zones
        })
    }

    async fn route_once(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let mut grid = prepare_grid(board, &self.options, self.solver.name())?;
        let fills = plane_fills(board, &self.options);
        let bans = PadBans::new(&grid, board, &self.options, &fills);
        let mut nets = net_states(&grid, board, &bans, &self.options, &fills);
        let mut cong = Congestion::new(&mut grid, bans, self.options.present_factor);
        let mut out = RouteResult {
            grid_cells: grid.len() as u64,
            ..Default::default()
        };
        let mut workers = self.fork_workers(&grid, &cong);
        self.lanes.clear();

        self.negotiate(
            &mut grid,
            board,
            &mut nets,
            &mut cong,
            &mut workers,
            &mut out,
        )
        .await?;
        self.negotiate_again(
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
            &mut cong,
            &mut workers,
            &mut out,
        )
        .await?;
        self.tidy(
            &mut grid,
            board,
            &mut nets,
            &mut cong,
            &mut workers,
            &mut out,
        )
        .await?;
        self.lanes.clear();
        emit(&grid, board, &nets, &self.options, &mut out);
        out.sweep = self.solver.sweep_stats();
        out.stopped = self.stopped;
        Ok(out)
    }

    /// Connections that were given up to conflicts leave gaps, and the costs remember where it
    /// was tight: negotiate again from there, while that connects more.
    #[allow(clippy::too_many_arguments)]
    async fn negotiate_again(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let open = |nets: &[NetState]| nets.iter().map(NetState::missing).sum::<usize>();
        let mut left = open(nets);
        for round in 0..self.options.renegotiations {
            if self.stopped || out.conflicts == 0 {
                break;
            }
            let (before, conflicts) = (nets.to_vec(), out.conflicts);
            // Cheap conflicts again, so that everybody can move. With the price it ended at,
            // the nets stay where they are.
            cong.present = self.options.present_factor;
            cong.refresh_all(grid);
            self.negotiate(grid, board, nets, cong, workers, out)
                .await?;
            let now = open(nets);
            info!(round, left, now, "negotiated again");
            if now >= left {
                restore(grid, board, cong, nets, before);
                out.conflicts = conflicts;
                break;
            }
            left = now;
        }
        Ok(())
    }

    /// The clean-up, and then the planes again, for what was cut off before it.
    #[allow(clippy::too_many_arguments)]
    async fn tidy(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let pushes = self.options.push_passes;
        self.cleanup(grid, board, nets, cong, workers, pushes, out)
            .await?;
        self.settle_planes(grid, board, nets, cong, workers, out)
            .await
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
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        if self.stopped || nets.iter().all(|n| n.planes == 0) {
            return Ok(());
        }
        let mut missing = missing(grid, board, nets);
        for round in 0..PLANE_ROUNDS {
            let cut: Vec<usize> = (0..nets.len())
                .filter(|&k| nets[k].planes > 0)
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
            let before = nets.to_vec();
            let fills = plane_fills(&missing.routed, &self.options);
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
            self.negotiate(grid, board, nets, cong, workers, out)
                .await?;
            let after = self::missing(grid, board, nets);
            if after.connections >= missing.connections {
                // No better: put everything back.
                restore(grid, board, cong, nets, before);
                break;
            }
            missing = after;
        }
        Ok(())
    }
}

/// Where a stage is, for [`Progress`].
#[derive(Clone, Copy)]
struct At {
    stage: Stage,
    pass: u32,
    done: usize,
    total: usize,
    conflicts: usize,
}

/// The fills that connect their nets for the router: on plane layers, and on the inner
/// layers that zones fill.
fn plane_fills(board: &Board, options: &RouteOptions) -> Vec<Fill> {
    let zones = zone_layers(board, options);
    Fill::on_layers(board, |l| board.is_plane_layer(l) || zones.contains(&l))
}

fn zone_layers(board: &Board, options: &RouteOptions) -> Vec<LayerId> {
    if options.zone_track_cost > 0.0 {
        board.zone_layers()
    } else {
        Vec::new()
    }
}

/// Back to the nets as they were `before`.
fn restore(
    grid: &mut RoutingGrid,
    board: &Board,
    cong: &mut Congestion,
    nets: &mut [NetState],
    before: Vec<NetState>,
) {
    for (net, old) in nets.iter_mut().zip(before) {
        let found = Found {
            paths: old.paths,
            open: old.open,
        };
        (net.terminals, net.planes) = (old.terminals, old.planes);
        install(grid, board, cong, net, Some(found));
    }
}

/// What the routing so far leaves open, measured by the DRC.
struct Missing {
    connections: usize,
    nets: Vec<NetId>,
    /// `board` with the copper of `nets`.
    routed: Board,
}

fn missing(grid: &RoutingGrid, board: &Board, nets: &[NetState]) -> Missing {
    let mut copper = RouteResult::default();
    for net in nets {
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
    // On a layer full of zones a track cuts the copper, whichever way it runs.
    for l in zone_layers(board, options) {
        let (l, extra) = (
            l.0 as usize,
            (options.zone_track_cost * SCALE).round() as u32,
        );
        info!(
            layer = board.layers[l].name,
            "full of zones: used as a plane"
        );
        for e in &mut grid.dir_extra[2 * l..2 * l + 2] {
            *e = e.saturating_add(extra);
        }
        grid.diag_extra[l] = grid.diag_extra[l].saturating_add(extra);
    }
    // Per 45° of turn, in grid cost units.
    grid.bend_cost = (options.bend_cost * SCALE / 2.0).round() as u32;
    info!(
        solver,
        nx = grid.nx,
        ny = grid.ny,
        nl = grid.nl,
        shift_x = board.outline.min.x - grid.origin.x,
        shift_y = board.outline.min.y - grid.origin.y,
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

/// Copper of the nets into `out`, then the geometric post-passes.
fn emit(
    grid: &RoutingGrid,
    board: &Board,
    nets: &[NetState],
    options: &RouteOptions,
    out: &mut RouteResult,
) {
    for net in nets {
        emit_net(grid, board, net, out);
        if net.terminals.len() < 2 {
            continue; // Its planes join it.
        }
        if net.open == 0 {
            out.routed.push(net.id);
        } else {
            debug!(net = ?net.id, open = net.open, "net incomplete");
            out.failed.push(net.id);
        }
    }
    let merged = crate::vias::merge_close_vias(board, &mut out.tracks, &mut out.vias);
    if merged > 0 {
        info!(merged, "close vias merged");
    }
    if options.smooth {
        // Where tracks may run through zones that connect, a track in a new place can
        // cut off a pad. Then those on the layers of the zones stay as they are.
        let zones = zone_layers(board, options);
        let grid_tracks = (!zones.is_empty()).then(|| out.tracks.clone());
        smooth(board, out, &[]);
        if let Some(tracks) = grid_tracks {
            let now = unconnected(board, &out.tracks, &out.vias);
            if now > 0 && now > unconnected(board, &tracks, &out.vias) {
                info!("zones cut up by smoothing: again without their layers");
                out.tracks = tracks;
                smooth(board, out, &zones);
            }
        }
    }
    if options.add_spokes {
        let pads = crate::spokes::add_spokes(board, &mut out.tracks, &mut out.vias);
        if pads > 0 {
            info!(pads, "thermal spokes added");
        }
    }
    info!(
        routed = out.routed.len(),
        failed = out.failed.len(),
        iterations = out.iterations,
        "routing done"
    );
}

/// Open connections of `board` with this copper on it.
fn unconnected(board: &Board, tracks: &[Track], vias: &[Via]) -> usize {
    let mut b = board.clone();
    b.tracks.extend_from_slice(tracks);
    b.vias.extend_from_slice(vias);
    sigil_core::drc::check(&b).unconnected
}

/// Smooth the tracks that are not on the `frozen` layers. Repeated while it gains: moved
/// copper frees room for its neighbours.
fn smooth(board: &Board, out: &mut RouteResult, frozen: &[LayerId]) {
    for pass in 0..4 {
        let st = crate::smooth::smooth(board, &mut out.tracks, &out.vias, frozen);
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
}
