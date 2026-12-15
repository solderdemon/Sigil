//! Via (and length) clean-up after the negotiation has converged.

use sigil_core::Board;
use tracing::info;

use super::{
    Router,
    congestion::Congestion,
    geometry::{footprints, path_length},
    nets::{Found, NetState},
    options::RouteResult,
    salvage::Lines,
    search::Search,
    workers::{Worker, sync_workers},
};
use crate::{CellIdx, RouteError, RoutingGrid, WavefrontSolver};

/// Via clean-up with batches: nets whose candidates are searched against one state.
const CLEANUP_GROUP: usize = 8;

impl<S: WavefrontSolver> Router<S> {
    /// Via clean-up on a converged, conflict-free routing (see
    /// [`RouteOptions::cleanup_passes`]). Every other net's copper is effectively fixed:
    /// `present` is raised so that entering a foreign footprint costs the cell cap.
    ///
    /// With batches (`batch > 1`, ADR-0006) the candidates of [`CLEANUP_GROUP`] nets are
    /// searched against the same state — on the workers in parallel, if any — and
    /// accepted one by one with the same checks against the state as it is then, so the
    /// result stays conflict-free and does not depend on the thread count.
    pub(super) async fn cleanup_vias(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        if self.options.cleanup_passes == 0 {
            return Ok(());
        }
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
        for pass in 0..self.options.cleanup_passes {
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
