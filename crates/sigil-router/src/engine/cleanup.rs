//! Via (and length) clean-up after the negotiation has converged.

use std::collections::HashSet;

use sigil_core::Board;
use tracing::info;

use super::{
    At, Router,
    congestion::Congestion,
    geometry::{footprints, path_length},
    missing,
    nets::{Found, NetState},
    options::{RouteOptions, RouteResult},
    salvage::Lines,
    search::{Search, Spec},
    shove::{Goal, Move},
    workers::{Worker, sync_workers},
};
use crate::{CellIdx, RouteError, RoutingGrid, Stage, WavefrontSolver, next_grid_epoch};

/// Via clean-up with batches: nets whose candidates are searched against one state.
const CLEANUP_GROUP: usize = 8;

/// Passes against fixed copper before nets push each other aside; the pushing passes find
/// what is left for more of them.
const PASSES_BEFORE_PUSH: u32 = 2;

/// What the copper of other nets costs in a pushing pass. Where one price finds nothing
/// more, another does.
const PRICES: [f32; 2] = [50.0, 30.0];
/// Half the size (in cells) of the square that a move clears around a via.
const RADII: [u32; 2] = [5, 10];
/// Whole nets, single vias, the surroundings of vias.
const KINDS: u32 = 3;
/// Every kind of move at every price.
const ROUND: u32 = KINDS * PRICES.len() as u32;

/// How much worse (in free cells) a move may make things in the first round. Moves that gain
/// nothing themselves make room for others. It falls evenly from round to round, as in annealing,
/// and the last one takes only real gains. Not less with a cheaper via: 100 left more faults
/// (ADR-0013, update 2026-12-22).
const SLACK: f64 = 200.0;

/// What a via counts when moves are compared, as a multiple of what it costs in the searches.
const VIA_VALUE: f64 = 1.75;

/// No more passes after one of each kind with no more moves than this.
const FEW_MOVES: usize = 3;

impl<S: WavefrontSolver> Router<S> {
    /// Clean-up on a converged, conflict-free routing: nets against everybody's fixed
    /// copper ([`Self::cleanup_fixed`]), then moves that push other nets aside
    /// ([`Self::push_all`], at most `push_passes`), and once more against fixed copper where
    /// that changed things.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn cleanup(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        push_passes: u32,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let RouteOptions {
            cleanup_passes,
            cleanup_via_cost,
            ..
        } = self.options;
        if cleanup_passes == 0 || self.stopped {
            return Ok(());
        }
        let first = if push_passes > 0 {
            cleanup_passes.min(PASSES_BEFORE_PUSH)
        } else {
            cleanup_passes
        };
        // Vias make holes in the planes: nothing may cut off more pads than now.
        let planes = nets.iter().any(|n| n.planes > 0);
        let limit = |grid: &RoutingGrid, nets: &[NetState]| {
            planes.then(|| missing(grid, board, nets).connections)
        };
        let max_missing = limit(grid, nets);
        self.cleanup_fixed(grid, board, nets, cong, workers, first, max_missing, out)
            .await?;
        let vias = |nets: &[NetState]| nets.iter().map(|n| n.vias.len() as i64).sum::<i64>();
        let (mut changed, mut few) = (false, 0);
        // The last round, and the vias when this one began.
        let last = push_passes.div_ceil(ROUND).saturating_sub(1);
        let mut at_start = vias(nets);
        let mut next = 0;
        while next < push_passes {
            let pass = next;
            next += 1;
            let (kind, step) = (pass % KINDS, pass / KINDS);
            let max_missing = limit(grid, nets);
            // The other way round in every second round.
            let radius = RADII[(step + pass / ROUND) as usize % RADII.len()];
            let around = kind == 2;
            // Rounds after this one.
            let left = last - pass / ROUND;
            let goal = Goal {
                search_via: cleanup_via_cost,
                via_value: cleanup_via_cost as f64 * VIA_VALUE,
                present: PRICES[step as usize % PRICES.len()],
                slack: SLACK * left as f64 / last.max(1) as f64,
                max_searches: if around { 60 } else { 24 },
                max_nets: if around { 20 } else { 12 },
                max_missing,
            };
            let before = vias(nets);
            let mut order: Vec<usize> = (0..nets.len())
                .filter(|&k| !nets[k].vias.is_empty())
                .collect();
            order.sort_by_key(|&k| std::cmp::Reverse(nets[k].vias.len()));
            let moves = if kind == 0 {
                order.into_iter().map(Move::Net).collect()
            } else {
                let vias = order.iter().flat_map(|&k| {
                    let cells = one_via_each(&nets[k]).into_iter();
                    cells.map(move |c| match around {
                        true => Move::Around(k, c, radius),
                        false => Move::Via(k, c),
                    })
                });
                vias.collect()
            };
            let taken = self
                .push_all(
                    grid,
                    board,
                    nets,
                    cong,
                    workers,
                    moves,
                    goal,
                    (Stage::Pushing, pass),
                    out,
                )
                .await?;
            changed |= taken > 0;
            info!(
                pass,
                taken,
                vias_removed = (before - vias(nets)) / grid.nl as i64,
                "nets pushed aside"
            );
            few = if taken <= FEW_MOVES { few + 1 } else { 0 };
            if few == KINDS || self.stopped {
                break;
            }
            if next % ROUND == 0 {
                // Where a round of moves with slack gains nothing, the next ones hardly do: on
                // to the last one, which takes only real gains.
                if vias(nets) >= at_start {
                    next = next.max(last * ROUND);
                }
                at_start = vias(nets);
            }
        }
        if changed && !self.stopped {
            let max_missing = limit(grid, nets);
            self.cleanup_fixed(grid, board, nets, cong, workers, 1, max_missing, out)
                .await?;
        }
        Ok(())
    }

    /// Via clean-up on a converged, conflict-free routing (see
    /// [`RouteOptions::cleanup_passes`]). Every other net's copper is effectively fixed:
    /// `present` is raised so that entering a foreign footprint costs the cell cap.
    ///
    /// With batches (`batch > 1`, ADR-0006) the candidates of [`CLEANUP_GROUP`] nets are
    /// searched against the same state — on the workers in parallel, if any — and
    /// accepted one by one with the same checks against the state as it is then, so the
    /// result stays conflict-free and does not depend on the thread count. For `max_missing`
    /// see [`Goal`].
    #[allow(clippy::too_many_arguments)]
    async fn cleanup_fixed(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        passes: u32,
        mut max_missing: Option<usize>,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        // To check the other direction of a conflict.
        let mut lines = Lines::new(grid, nets);
        cong.present = 1e6;
        cong.refresh_all(grid);
        sync_workers(workers, grid, cong);
        let mut log: Vec<[Vec<CellIdx>; 4]> = Vec::new();
        let mut base_epoch = next_grid_epoch();
        let via_cost = self.options.cleanup_via_cost;
        let search = Search {
            via_cost,
            margin: None,
            pathfinder: false,
        };
        for pass in 0..passes {
            let mut order: Vec<usize> = (0..nets.len())
                .filter(|&k| self.options.cleanup_length || !nets[k].vias.is_empty())
                .collect();
            order.sort_by_key(|&k| std::cmp::Reverse(nets[k].vias.len()));
            let (mut saved, mut improved) = (0, 0);
            // With batches, candidates are searched in fixed groups against one state
            // (in parallel when there are workers): the same result for any thread count.
            let group = if self.options.batch > 1 {
                CLEANUP_GROUP
            } else {
                1
            };
            for (i, chunk) in order.chunks(group).enumerate() {
                let at = At {
                    stage: Stage::Cleanup,
                    pass,
                    done: i * group,
                    total: order.len(),
                    conflicts: 0,
                };
                if self.halt(grid, nets, at) {
                    break;
                }
                let found = if self.solver.batched() && chunk.len() > 1 {
                    self.route_lockstep(grid, nets, cong, chunk, search, false, base_epoch, out)
                        .await?
                        .into_iter()
                        .map(|f| Spec {
                            found: Ok(f),
                            out: RouteResult::default(),
                        })
                        .collect()
                } else if workers.is_empty() {
                    let mut found = Vec::with_capacity(chunk.len());
                    for &k in chunk {
                        found.push(self.search_net(grid, cong, &nets[k], search).await);
                    }
                    found
                } else {
                    self.run_workers(nets, chunk, workers, &log, search, false)
                };
                for (&k, spec) in chunk.iter().zip(found) {
                    let old = [nets[k].fp.clone(), nets[k].vfp.clone()];
                    cong.add(grid, &nets[k], -1);
                    lines.add(&nets[k], -1);
                    spec.count_in(out);
                    let Found { paths, open } = spec.found?;
                    if open <= nets[k].open {
                        let (fp, vfp, new_vias) = footprints(grid, board, &nets[k], &paths);
                        let (old_v, new_v) = (nets[k].vias.len(), new_vias.len());
                        let better = open < nets[k].open
                            || new_v < old_v
                            || (self.options.cleanup_length
                                && new_v == old_v
                                && path_length(grid, &paths) + 0.5
                                    < path_length(grid, &nets[k].paths));
                        let clean = better
                            && lines.clear(cong, paths.iter().flatten(), (&fp, &vfp, &new_vias));
                        if clean {
                            let before = nets[k].clone();
                            let net = &mut nets[k];
                            net.open = open;
                            (net.fp, net.vfp, net.vias, net.paths) = (fp, vfp, new_vias, paths);
                            let left =
                                max_missing.map(|m| (m, missing(grid, board, nets).connections));
                            if left.is_some_and(|(max, now)| now > max) {
                                nets[k] = before;
                            } else {
                                max_missing = left.map(|(_, now)| now);
                                improved += 1;
                                saved += old_v as i64 - new_v as i64;
                            }
                        }
                    }
                    cong.add(grid, &nets[k], 1);
                    lines.add(&nets[k], 1);
                    if old[0] != nets[k].fp || old[1] != nets[k].vfp {
                        base_epoch = next_grid_epoch();
                        if !workers.is_empty() {
                            let [ofp, ovfp] = old;
                            log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
                        }
                    }
                }
            }
            info!(
                pass,
                vias_removed = saved / grid.nl as i64,
                nets_improved = improved,
                "via clean-up"
            );
            if improved == 0 || self.stopped {
                break;
            }
        }
        Ok(())
    }
}

/// A via for every set of paths of `net` that vias have in common: taking the paths of one
/// via out takes those of the others out, too.
fn one_via_each(net: &NetState) -> Vec<CellIdx> {
    let mut cells = net.vias.clone();
    cells.sort_unstable();
    let mut seen: HashSet<Vec<usize>> = HashSet::new();
    cells.retain(|c| {
        let paths = (0..net.paths.len()).filter(|&i| net.paths[i].contains(c));
        let paths: Vec<usize> = paths.collect();
        !paths.is_empty() && seen.insert(paths)
    });
    cells
}
