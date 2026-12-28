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
//! * `select` — routing only the connections of a selection;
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
mod pitch;
mod salvage;
mod search;
mod select;
mod shove;
#[cfg(test)]
mod tests;
mod workers;

use std::sync::Arc;

use std::collections::HashSet;

use crate::pairs::Laid;

use sigil_core::{
    Board, Fill, LayerId, NetId, Nm, Track, Via,
    drc::{DrcReport, Issue, IssueKind},
};
use tracing::{debug, info};

use crate::{Progress, RouteError, RoutingGrid, Stage, Watch, WavefrontSolver, parallel::Executor};

pub use geometry::backtrace;
pub use negotiate::BATCH_MARGIN;
pub use options::{RouteOptions, RouteResult, Selected};

use congestion::{Congestion, PadBans};
use geometry::emit_geometry;
use lockstep::Lane;
use nets::{Found, NetState, install, net_states};
use workers::Worker;

/// How often the planes are checked for pads cut off by the vias of other nets.
const PLANE_ROUNDS: u32 = 4;

/// Rounds of moving vias and T-junctions; most of the gain is in the first two.
const SLIDE_PASSES: u32 = 6;
/// Tries of a post-pass, each without the nets that had faults in the ones before.
const POST_TRIES: u32 = 4;

/// With this part of the track length on the layers of the zones, these are not whole any more, and
/// a route with cheap tracks there may be the better one (ADR-0017).
const ZONES_CUT_UP: f64 = 0.1;

/// How often the connections at selected pads are routed that the tracks for them cut out of pours.
const SELECTION_ROUNDS: usize = 3;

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
    /// The pitch of this route is the usual one divided by this ([`pitch`]); `None` until the first
    /// iteration has shown which pins it reaches.
    finer: Option<Nm>,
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
            finer: Some(1),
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
        let Some(only) = &self.options.only else {
            return self.route_board(board).await;
        };
        let only = only.clone();
        let mut now = board.clone();
        let mut selection = select::Selection::new(&now, &only, &self.options);
        let mut out = RouteResult::default();
        let mut done = Selected {
            connections: selection.connections,
            ..Default::default()
        };
        for _ in 0..SELECTION_ROUNDS {
            if selection.connections == 0 {
                break;
            }
            let mut found = self.route_board(&selection.board).await?;
            let open = selection.finish(&mut found);
            found.apply(&mut now);
            out.append(found);
            // The new tracks cut pours, also those that joined the selected pads.
            selection = select::Selection::new(&now, &only, &self.options);
            let cut = selection.connections.saturating_sub(open);
            done.connections += cut;
            done.cut += cut;
            if cut == 0 || out.stopped {
                break;
            }
            info!(cut, "pours cut at the selected pads: again for these");
        }
        done.open = selection.connections;
        out.failed = selection.open_nets();
        out.routed.retain(|n| !out.failed.contains(n));
        out.selected = Some(done);
        Ok(out)
    }

    async fn route_board(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let out = self.route_view(board).await?;
        // Whether it is room that is missing.
        let short = out.conflicts > 0 && !self.stopped;
        let Some(narrow) = narrower(board).filter(|_| short) else {
            return Ok(out);
        };
        let left = unconnected(board, &out.tracks, &out.vias);
        if left == 0 {
            return Ok(out);
        }
        // The last stages do not ask, so the time may be up without a sign of it.
        let progress = Progress {
            stage: Stage::Salvage,
            pass: 0,
            done: 0,
            total: left,
            open: left,
            conflicts: out.conflicts,
            vias: out.vias.len(),
        };
        if (self.watch.as_mut()).is_some_and(|watch| watch(&progress).is_break()) {
            return Ok(RouteResult {
                stopped: true,
                ..out
            });
        }
        info!(
            left,
            width = narrow.rules.track_width,
            "not complete: again with narrower tracks"
        );
        let mut thin = self.route_view(&narrow).await?;
        if unconnected(board, &thin.tracks, &thin.vias) >= left {
            return Ok(RouteResult {
                stopped: self.stopped,
                ..out
            });
        }
        widen(board, &mut thin, crate::widen::to_class);
        Ok(thin)
    }

    async fn route_view(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let view = crate::view::RouterView::new(board);
        let mut out = self.route_all(&view.board).await?;
        view.restore(board, &mut out.vias);
        Ok(out)
    }

    async fn route_all(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        self.stopped = false;
        self.finer = self.options.pitch.map(|_| 1);
        let mut laid = if self.options.pairs {
            crate::pairs::lay(board, &HashSet::new())
        } else {
            Default::default()
        };
        if laid.tracks.is_empty() {
            return self.route_nets(board).await;
        }
        let nets = |l: &Laid| l.tracks.iter().map(|t| t.net).collect::<HashSet<_>>().len();
        info!(nets = nets(&laid), "differential pairs laid");
        // Drafts, until no pair is in the way of a net that stays open.
        let full = self.options.clone();
        self.options = draft(&full);
        let found = self.settle_pairs(board, &mut laid).await;
        self.options = full;
        let (left, drafted) = found?;
        if self.stopped {
            return Ok(drafted);
        }
        info!(left, nets = nets(&laid), "differential pairs settled");
        let (mut out, report) = self.route_around(board, laid).await?;
        let drafted_left = left;
        let mut left = report.unconnected;
        if drafted_left < left {
            // Ended by the watch before it got as far as the draft, or worse by chance.
            (left, out) = (drafted_left, drafted);
            out.stopped = self.stopped;
        }
        if self.stopped || left == 0 {
            return Ok(out);
        }
        info!(left, "not complete: again without laying pairs");
        let without = self.route_nets(board).await?;
        let fewer = unconnected(board, &without.tracks, &without.vias) < left;
        Ok(if fewer { without } else { out })
    }

    /// Move the pairs in `laid` that others need the place of, and give up those that find no other
    /// way or cannot be joined to their pads. Leaves the pairs with the fewest open connections
    /// in `laid`, and returns those connections and the draft with them.
    async fn settle_pairs(
        &mut self,
        board: &Board,
        laid: &mut Laid,
    ) -> Result<(usize, RouteResult), RouteError> {
        let mut now = laid.clone();
        let mut given_up: HashSet<NetId> = HashSet::new();
        // Copper that others need, from all rounds.
        let mut needed = Laid::default();
        let mut best: Option<(usize, RouteResult)> = None;
        for round in 0.. {
            let (out, report) = self.route_around(board, now.clone()).await?;
            let left = report.unconnected;
            let open = &report.incomplete_nets;
            let copper = Laid {
                tracks: out.tracks.clone(),
                vias: out.vias.clone(),
                ends: Vec::new(),
            };
            if best.as_ref().is_none_or(|b| left < b.0) {
                best = Some((left, out));
                *laid = now.clone();
            }
            if left == 0 || self.stopped || round == PAIR_ROUNDS {
                break;
            }
            // What the open nets would do if there were no pairs.
            let pairs: HashSet<NetId> = sigil_core::intent::pairs(board)
                .into_iter()
                .flat_map(|(p, n)| [p, n])
                .filter(|n| now.tracks.iter().any(|t| t.net == *n))
                .collect();
            let (mut moved, missing) = self.blocking(board, &now, &pairs, &copper).await?;
            let stuck = crate::pairs::both(board, open.iter().filter(|n| pairs.contains(n)));
            info!(
                round,
                left,
                moved = moved.len(),
                stuck = stuck.len(),
                "pairs in the way"
            );
            if self.stopped || (moved.is_empty() && stuck.is_empty()) {
                break;
            }
            given_up.extend(&stuck);
            needed.tracks.extend(missing.tracks);
            needed.vias.extend(missing.vias);
            moved.extend(&stuck);
            now = now.without(&moved);
            let mut around = board.clone();
            add(&mut around, now.clone());
            add(&mut around, needed.clone());
            let again = crate::pairs::lay(&around, &given_up);
            now.extend(again);
        }
        Ok(best.unwrap_or_default())
    }

    /// Route what is open on the `copper` there is as if there were no pairs. Returns the pairs of
    /// `laid` that have to go for that, and the new copper.
    async fn blocking(
        &mut self,
        board: &Board,
        laid: &Laid,
        pairs: &HashSet<NetId>,
        copper: &Laid,
    ) -> Result<(HashSet<NetId>, Laid), RouteError> {
        let mut without = board.clone();
        for pad in &mut without.pads {
            pad.net = pad.net.filter(|n| !pairs.contains(n));
        }
        add(&mut without, copper.without(pairs));
        let (mut missing, least) = self.missing(&without).await?;
        let mut moved = crate::pairs::hit_by(board, laid, &missing);
        if moved.is_empty() {
            return Ok((moved, missing));
        }
        // Many of them are only on the shortest way. Those that can stay do.
        add(&mut without, laid.without(&moved));
        let mut candidates: Vec<NetId> = moved.iter().copied().collect();
        candidates.sort_unstable();
        for net in candidates {
            if !moved.contains(&net) || self.stopped {
                continue;
            }
            let pair = crate::pairs::both(board, std::iter::once(&net));
            let others: HashSet<NetId> = pairs.difference(&pair).copied().collect();
            let mut with = without.clone();
            add(&mut with, laid.without(&others));
            let (found, open) = self.missing(&with).await?;
            if open <= least && !self.stopped {
                (without, missing) = (with, found);
                moved.retain(|n| !pair.contains(n));
            }
        }
        Ok((moved, missing))
    }

    /// New copper for what is open on `board`, and how much stays open.
    async fn missing(&mut self, board: &Board) -> Result<(Laid, usize), RouteError> {
        let short = RouteOptions {
            max_iterations: 10,
            smooth: false,
            add_spokes: false,
            ..self.options.clone()
        };
        let before = std::mem::replace(&mut self.options, short);
        let out = self.route_once(board).await;
        self.options = before;
        let out = out?;
        let left = unconnected(board, &out.tracks, &out.vias);
        let laid = Laid {
            tracks: out.tracks,
            vias: out.vias,
            ends: Vec::new(),
        };
        Ok((laid, left))
    }

    /// Route the other nets around the pairs in `laid`, and the pads of the pairs to them.
    async fn route_around(
        &mut self,
        board: &Board,
        mut laid: Laid,
    ) -> Result<(RouteResult, DrcReport), RouteError> {
        let mut with_pairs = board.clone();
        with_pairs.tracks.extend(laid.tracks.iter().cloned());
        with_pairs.vias.extend(laid.vias.iter().cloned());
        with_pairs.pads.extend(laid.ends.iter().cloned());
        let mut out = self.route_nets(&with_pairs).await?;
        let nets: HashSet<NetId> = laid.tracks.iter().map(|t| t.net).collect();
        laid.tracks
            .extend(out.tracks.extract_if(.., |t| nets.contains(&t.net)));
        laid.vias
            .extend(out.vias.extract_if(.., |v| nets.contains(&v.net)));
        let with = |l: &Laid| {
            let tracks = [&l.tracks[..], &out.tracks].concat();
            let vias = [&l.vias[..], &out.vias].concat();
            (judge(board, &tracks, &vias), tracks, vias)
        };
        let mut all = with(&laid);
        crate::pairs::trim(board, &mut laid);
        let trimmed = with(&laid);
        if trimmed.0.0 <= all.0.0 {
            all = trimmed;
        }
        let ((_, report), tracks, vias) = all;
        (out.tracks, out.vias) = (tracks, vias);
        // Nets that the pairs join completely have not been seen by the router.
        for net in nets {
            if !out.routed.contains(&net) && !out.failed.contains(&net) {
                out.routed.push(net);
            }
        }
        out.routed.sort_unstable();
        Ok((out, report))
    }

    /// Route all nets one by one.
    async fn route_nets(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        let with_zones = self.route_once(board).await?;
        let zones = zone_layers(board, &self.options);
        // Without the zones as planes, their nets would be routed too, selected or not.
        if self.stopped || zones.is_empty() || self.options.only.is_some() {
            return Ok(with_zones);
        }
        let first = faults(board, &with_zones);
        let left = first[0];
        let in_zones = share_on(&with_zones.tracks, &zones);
        // A complete board is worth more than whole zones.
        if left > 0 {
            info!(
                left,
                "not complete: again with the zones' layers for tracks"
            );
        } else if cut_up_for_nothing(first, in_zones) {
            info!(in_zones, "zones cut up: again with their layers for tracks");
        } else {
            return Ok(with_zones);
        }
        let cost = std::mem::replace(&mut self.options.zone_track_cost, 0.0);
        let without = self.route_once(board).await;
        self.options.zone_track_cost = cost;
        let without = without?;
        let other = faults(board, &without);
        let better = if left > 0 {
            other[0] < left
        } else {
            // Faults first, then vias.
            (other, without.vias.len()) < (first, with_zones.vias.len())
        };
        info!(
            ?first,
            vias = with_zones.vias.len(),
            ?other,
            other_vias = without.vias.len(),
            better,
            "routed both ways"
        );
        Ok(if better { without } else { with_zones })
    }

    /// Route on a grid as fine as the board needs.
    async fn route_once(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
        if self.finer.is_none() {
            let out = self.route_on_grid(board).await?;
            if self.finer.is_none_or(|k| k == 1) {
                return Ok(out);
            }
        }
        let k = self.finer.unwrap_or(1);
        if k == 1 {
            return self.route_on_grid(board).await;
        }
        let finer = pitch::finer(&self.options, pitch::usual(board), k);
        let before = std::mem::replace(&mut self.options, finer);
        let out = self.route_on_grid(board).await;
        self.options = before;
        out
    }

    async fn route_on_grid(&mut self, board: &Board) -> Result<RouteResult, RouteError> {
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
        cong.keep_bans = workers.is_empty() && !self.solver.batched();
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
        if self.options.pitch.is_none() && self.finer.is_some_and(|k| k > 1) {
            // Not on this grid.
            return Ok(out);
        }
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
        let joined = self
            .join_open(
                &mut grid,
                board,
                &mut nets,
                &mut cong,
                &mut workers,
                &mut out,
            )
            .await?;
        if joined {
            out.conflicts = out
                .conflicts
                .min(nets.iter().filter(|n| n.missing() > 0).count());
            self.cleanup(
                &mut grid,
                board,
                &mut nets,
                &mut cong,
                &mut workers,
                0,
                &mut out,
            )
            .await?;
        }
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

/// Did a complete route with these [`faults`] keep off the zones without keeping them whole? Then the
/// way around them may have cost faults and vias for nothing. A route without faults stays: fewer vias
/// alone are not worth more cuts in the zones.
fn cut_up_for_nothing(faults: [usize; 3], in_zones: f64) -> bool {
    faults != [0; 3] && in_zones >= ZONES_CUT_UP
}

/// The part of the length of `tracks` that is on `layers`.
fn share_on(tracks: &[Track], layers: &[LayerId]) -> f64 {
    let on: Vec<Track> = (tracks.iter())
        .filter(|t| layers.contains(&t.layer))
        .cloned()
        .collect();
    let length = |t: &[Track]| sigil_core::board::tracks_length(t) as f64;
    length(&on) / length(tracks).max(1.0)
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
    let pitch = options.pitch.unwrap_or(pitch::usual(board));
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
    if options.smooth && options.slide {
        slide(board, options, out);
    }
    widen(board, out, crate::widen::widen);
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

fn add(board: &mut Board, laid: Laid) {
    board.tracks.extend(laid.tracks);
    board.vias.extend(laid.vias);
    board.pads.extend(laid.ends);
}

/// Rounds of moving pairs aside.
const PAIR_ROUNDS: usize = 6;

/// Only the negotiation: enough to see which nets stay open. Tracks through zones cost nothing, as
/// in the second try of a full route: whole zones are no reason to move a pair.
fn draft(full: &RouteOptions) -> RouteOptions {
    RouteOptions {
        cleanup_passes: 0,
        push_passes: 0,
        renegotiations: 0,
        zone_track_cost: 0.0,
        stall_iterations: full.stall_iterations.min(20),
        ..full.clone()
    }
}

/// Open connections of `board` with this copper on it.
fn unconnected(board: &Board, tracks: &[Track], vias: &[Via]) -> usize {
    let mut b = board.clone();
    b.tracks.extend_from_slice(tracks);
    b.vias.extend_from_slice(vias);
    sigil_core::drc::check(&b).unconnected
}

/// What the DRC says to this copper: open connections, violations, errors, and all of it.
fn judge(board: &Board, tracks: &[Track], vias: &[Via]) -> ([usize; 3], DrcReport) {
    let mut b = board.clone();
    b.tracks.extend_from_slice(tracks);
    b.vias.extend_from_slice(vias);
    let r = sigil_core::drc::check(&b);
    ([r.unconnected, r.violations.len(), r.errors()], r)
}

/// What is wrong with a route, the worst first: open connections, violations, and errors. KiCad
/// takes a pad with too few thermal spokes as an error, too.
fn faults(board: &Board, r: &RouteResult) -> [usize; 3] {
    let ([open, violations, errors], report) = judge(board, &r.tracks, &r.vias);
    let starved = |i: &&Issue| i.kind == IssueKind::StarvedThermal;
    let starved = report.issues.iter().filter(starved).count();
    [open, violations, errors + starved]
}

/// `board` with a default track that is up to a fifth narrower, as far as its minimum allows it
/// (ADR-0024). The width of a net class is what the designer would like, not a limit: people leave
/// it between fine pins, too. `None` if the minimum is not known, or not lower.
fn narrower(board: &Board) -> Option<Board> {
    let wide = board.rules.track_width;
    let width = board.rules.min_track_width?.max(wide * 4 / 5);
    (width < wide).then(|| {
        let mut b = board.clone();
        b.rules.track_width = width;
        b
    })
}

/// A pass that makes tracks wider, without those of some nets; returns how many.
type Widen = fn(&Board, &mut Vec<Track>, &[Via], &HashSet<NetId>) -> usize;

/// Make tracks wider ([`crate::widen`]). As in [`slide`] the DRC has the last word: a wider track
/// takes more out of the fill of another net, and more of the thermal spokes of its own pads.
fn widen(board: &Board, out: &mut RouteResult, pass: Widen) {
    let faults = |tracks: &[Track]| {
        let ([open, violations, errors], report) = judge(board, tracks, &out.vias);
        let starved = |i: &&Issue| i.kind == IssueKind::StarvedThermal;
        let starved = report.issues.iter().filter(starved).count();
        ([open, violations, errors, starved], report)
    };
    let mut stay: HashSet<NetId> = HashSet::new();
    let mut old = None;
    for _ in 0..POST_TRIES {
        let mut tracks = out.tracks.clone();
        let grown = pass(board, &mut tracks, &out.vias, &stay);
        if grown == 0 {
            return;
        }
        let old = old.get_or_insert_with(|| faults(&out.tracks).0);
        let (new, report) = faults(&tracks);
        info!(grown, ?old, ?new, "tracks widened");
        if (0..new.len()).all(|k| new[k] <= old[k]) {
            out.tracks = tracks;
            return;
        }
        let known = stay.len();
        stay.extend(&report.incomplete_nets);
        let bad = |i: &&Issue| i.kind.is_error() || i.kind == IssueKind::StarvedThermal;
        stay.extend(report.issues.iter().filter(bad).filter_map(|i| i.net));
        stay.extend(
            (report.violations.iter())
                .flat_map(|v| [v.nets.0, v.nets.1])
                .flatten(),
        );
        if stay.len() == known {
            return;
        }
    }
}

/// Move vias and T-junctions to where the copper is shorter, and smooth it again, in turn while
/// it gains. The DRC has the last word, as a via in a new place can cut up a plane, and a net
/// may hang on copper that only grazes: with new faults all is done again without the nets that
/// have some, and if that does not help the old copper stays.
fn slide(board: &Board, options: &RouteOptions, out: &mut RouteResult) {
    let before = (out.tracks.clone(), out.vias.clone());
    let (old, _) = judge(board, &before.0, &before.1);
    let frozen = zone_layers(board, options);
    let mut stay: HashSet<NetId> = HashSet::new();
    for _ in 0..POST_TRIES {
        for pass in 0..SLIDE_PASSES {
            let length = sigil_core::board::tracks_length(&out.tracks);
            let st = crate::slide::slide(board, &mut out.tracks, &mut out.vias, &frozen, &stay);
            smooth(board, out, &frozen);
            let now = sigil_core::board::tracks_length(&out.tracks);
            info!(
                pass,
                points = st.points,
                moved = st.moved,
                before_mm = sigil_core::to_mm(length),
                after_mm = sigil_core::to_mm(now),
                "vias and junctions moved"
            );
            if st.moved == 0 || length - now < sigil_core::mm(1.0) {
                break;
            }
        }
        let (new, report) = judge(board, &out.tracks, &out.vias);
        if (0..new.len()).all(|k| new[k] <= old[k]) {
            return;
        }
        (out.tracks, out.vias) = before.clone();
        let known = stay.len();
        stay.extend(&report.incomplete_nets);
        let errors = report.issues.iter().filter(|i| i.kind.is_error());
        stay.extend(errors.filter_map(|i| i.net));
        stay.extend(
            (report.violations.iter())
                .flat_map(|v| [v.nets.0, v.nets.1])
                .flatten(),
        );
        info!(?old, ?new, stay = stay.len(), "faults after moving vias");
        if stay.len() == known {
            return;
        }
    }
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
