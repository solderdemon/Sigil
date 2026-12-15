//! Via (and length) clean-up after the negotiation has converged.

use sigil_core::Board;
use tracing::info;

use super::{
    Router,
    congestion::Congestion,
    geometry::{footprints, path_length},
    nets::{Found, NetState},
    options::{RouteOptions, RouteResult},
    salvage::Lines,
    search::Search,
    shove::{Goal, Move},
    workers::{Worker, sync_workers},
};
use crate::{CellIdx, RouteError, RoutingGrid, WavefrontSolver};

/// Via clean-up with batches: nets whose candidates are searched against one state.
const CLEANUP_GROUP: usize = 8;

/// Passes against fixed copper before nets push each other aside; the pushing passes find
/// what is left for more of them.
const PASSES_BEFORE_PUSH: u32 = 2;

/// Another pushing pass takes as long as the last one; not worth it after so few moves.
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
        if cleanup_passes == 0 {
            return Ok(());
        }
        let first = if push_passes > 0 {
            cleanup_passes.min(PASSES_BEFORE_PUSH)
        } else {
            cleanup_passes
        };
        self.cleanup_fixed(grid, board, nets, cong, workers, first, out)
            .await?;
        let goal = Goal {
            search_via: cleanup_via_cost,
            via_value: cleanup_via_cost as f64,
            present: 50.0,
            max_searches: 24,
            max_nets: 12,
        };
        let vias = |nets: &[NetState]| nets.iter().map(|n| n.vias.len() as i64).sum::<i64>();
        let mut changed = false;
        for pass in 0..push_passes {
            let before = vias(nets);
            let mut order: Vec<usize> = (0..nets.len())
                .filter(|&k| !nets[k].vias.is_empty())
                .collect();
            order.sort_by_key(|&k| std::cmp::Reverse(nets[k].vias.len()));
            let moves = order.into_iter().map(Move::Net).collect();
            let taken = self
                .push_all(grid, board, nets, cong, workers, moves, goal, out)
                .await?;
            changed |= taken > 0;
            info!(
                pass,
                taken,
                vias_removed = (before - vias(nets)) / grid.nl as i64,
                "nets pushed aside"
            );
            if taken <= FEW_MOVES {
                break;
            }
        }
        if changed {
            self.cleanup_fixed(grid, board, nets, cong, workers, 1, out)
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
    /// result stays conflict-free and does not depend on the thread count.
    #[allow(clippy::too_many_arguments)]
    async fn cleanup_fixed(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        passes: u32,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        // To check the other direction of a conflict.
        let mut lines = Lines::new(grid, nets);
        cong.present = 1e6;
        cong.refresh_all(grid);
        sync_workers(workers, grid, cong);
        let mut log: Vec<[Vec<CellIdx>; 4]> = Vec::new();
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
            for chunk in order.chunks(group) {
                let found = if workers.is_empty() {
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
                            improved += 1;
                            saved += nets[k].vias.len() as i64 - new_vias.len() as i64;
                            let net = &mut nets[k];
                            net.open = open;
                            (net.fp, net.vfp, net.vias, net.paths) = (fp, vfp, new_vias, paths);
                        }
                    }
                    cong.add(grid, &nets[k], 1);
                    lines.add(&nets[k], 1);
                    if !workers.is_empty() && (old[0] != nets[k].fp || old[1] != nets[k].vfp) {
                        let [ofp, ovfp] = old;
                        log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
                    }
                }
            }
            info!(
                pass,
                vias_removed = saved / grid.nl as i64,
                nets_improved = improved,
                "via clean-up"
            );
            if improved == 0 {
                break;
            }
        }
        Ok(())
    }
}
