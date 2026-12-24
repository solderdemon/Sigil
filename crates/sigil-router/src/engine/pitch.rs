//! A finer grid for boards with pins that the usual one does not reach (ADR-0023).

use sigil_core::{Board, NetId, Nm};
use tracing::{debug, info};

use super::{
    At, Router, congestion::Congestion, congestion::PadBans, nets::net_states,
    options::RouteOptions, plane_fills, prepare_grid, search::Search,
};
use crate::{RouteError, Stage, WavefrontSolver};

/// The usual pitch divided by these is tried, in this order.
const FINER: [Nm; 2] = [2, 4];
/// No finer grid with more cells than this: time and memory grow with them.
const MAX_CELLS: i128 = 4_000_000;

/// Half of the distance between two tracks: they fit side by side on every second line.
pub(super) fn usual(board: &Board) -> Nm {
    (board.rules.track_width + board.rules.clearance) / 2
}

/// Cells of a grid for `board`.
fn cells(board: &Board, pitch: Nm) -> i128 {
    let along = |mm: Nm| (mm / pitch.max(1)) as i128;
    let size = &board.outline;
    along(size.width()) * along(size.height()) * board.copper_layer_count() as i128
}

/// `options` with a pitch `k` times as fine as the `usual` one. What is priced in cells keeps its
/// price in mm.
pub(super) fn finer(options: &RouteOptions, usual: Nm, k: Nm) -> RouteOptions {
    let by = k as u32;
    RouteOptions {
        pitch: Some(usual / k),
        via_cost: options.via_cost * by,
        plane_via_cost: options.plane_via_cost * by,
        cleanup_via_cost: options.cleanup_via_cost * by,
        via_in_pad_cost: options.via_in_pad_cost * by,
        via_at_spoke_cost: options.via_at_spoke_cost * by,
        bend_cost: options.bend_cost * by as f32,
        window_margin: options.window_margin.map(|m| m * by),
        window_max_margin: options.window_max_margin.map(|m| m * by),
        ..options.clone()
    }
}

impl<S: WavefrontSolver> Router<S> {
    /// How many times as fine as the usual one the grid for `board` has to be: the coarsest of those
    /// that reach the most, when the usual one leaves `open` connections of `nets` without any
    /// way. 1 = the usual one.
    pub(super) async fn choose_pitch(
        &mut self,
        board: &Board,
        mut open: usize,
        nets: &[NetId],
    ) -> Result<Nm, RouteError> {
        let mut best = 1;
        let usual = usual(board);
        for k in FINER {
            if open == 0 || self.stopped || cells(board, usual / k) > MAX_CELLS {
                break;
            }
            // Nets that a coarse grid connects are no reason for a finer one.
            let tried = finer(&self.options, usual, k);
            let now = self.unreached(board, &tried, nets).await?;
            debug!(k, open, now, "finer grid tried");
            if now < open && !self.stopped {
                info!(pitch = tried.pitch, open, now, "finer grid reaches more");
                (open, best) = (now, k);
            }
        }
        // Too late to begin again.
        Ok(if self.stopped { 1 } else { best })
    }

    /// Connections of the nets `only` that have no way even with the board to themselves.
    async fn unreached(
        &mut self,
        board: &Board,
        options: &RouteOptions,
        only: &[NetId],
    ) -> Result<usize, RouteError> {
        let mut grid = prepare_grid(board, options, self.solver.name())?;
        let fills = plane_fills(board, options);
        let bans = PadBans::new(&grid, board, options, &fills);
        let mut nets = net_states(&grid, board, &bans, options, &fills);
        nets.retain(|n| only.contains(&n.id));
        let mut cong = Congestion::new(&mut grid, bans, options.present_factor);
        let search = Search {
            via_cost: options.via_cost,
            margin: None,
            pathfinder: false,
        };
        let mut open = 0;
        for (k, net) in nets.iter().enumerate() {
            let at = At {
                stage: Stage::Negotiation,
                pass: 0,
                done: k,
                total: nets.len(),
                conflicts: 0,
            };
            if self.halt(&grid, &nets, at) {
                break;
            }
            let found = self.search_net(&mut grid, &mut cong, net, search).await;
            open += found.found?.open;
        }
        Ok(open)
    }
}
