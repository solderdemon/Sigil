//! Via (and length) clean-up after the negotiation has converged.

use sigil_core::Board;
use tracing::info;

use super::{
    Router,
    congestion::Congestion,
    geometry::{footprints, path_length},
    nets::NetState,
    options::RouteResult,
    search::Search,
    workers::{Spec, Worker, sync_workers},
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
        // Centre-line and via cells per net count, to check the other direction of a
        // conflict: someone else's line (via) inside our new track (via) footprint.
        let mut lines = vec![0u16; grid.len()];
        let mut vias = vec![0u16; grid.len()];
        let count = |cnt: &mut [u16], cells: &mut dyn Iterator<Item = CellIdx>, d: i32| {
            let mut cells: Vec<CellIdx> = cells.collect();
            cells.sort_unstable();
            cells.dedup();
            for c in cells {
                cnt[c as usize] = (cnt[c as usize] as i32 + d) as u16;
            }
        };
        for n in nets.iter() {
            count(&mut lines, &mut n.paths.iter().flatten().copied(), 1);
            count(&mut vias, &mut n.vias.iter().copied(), 1);
        }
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
                let mut pre: Vec<Option<Spec>> = if group == 1 {
                    vec![None]
                } else if !workers.is_empty() {
                    self.run_workers(board, nets, chunk, workers, &log, search, false)
                        .into_iter()
                        .map(Some)
                        .collect()
                } else {
                    let mut pre = Vec::with_capacity(chunk.len());
                    for &k in chunk {
                        let id = nets[k].id;
                        let wide = board.track_width_of(id) > board.rules.track_width;
                        cong.add(grid, &nets[k], -1);
                        cong.begin(grid, id, wide);
                        let mut o = RouteResult::default();
                        let paths = self
                            .route_net(grid, id, &nets[k].terminals, search, &mut o)
                            .await;
                        cong.end(grid);
                        cong.add(grid, &nets[k], 1);
                        pre.push(Some(Spec { paths, out: o }));
                    }
                    pre
                };
                for (&k, spec) in chunk.iter().zip(pre.iter_mut()) {
                    let old = [nets[k].fp.clone(), nets[k].vfp.clone()];
                    cong.add(grid, &nets[k], -1);
                    count(&mut lines, &mut nets[k].paths.iter().flatten().copied(), -1);
                    count(&mut vias, &mut nets[k].vias.iter().copied(), -1);
                    let id = nets[k].id;
                    let found = match spec.take() {
                        Some(spec) => {
                            out.expansions += spec.out.expansions;
                            spec.paths
                        }
                        None => {
                            let wide = board.track_width_of(id) > board.rules.track_width;
                            cong.begin(grid, id, wide);
                            let found = self
                                .route_net(grid, id, &nets[k].terminals, search, out)
                                .await;
                            cong.end(grid);
                            found
                        }
                    };
                    if let Some(paths) = found? {
                        let (fp, vfp, new_vias) = footprints(grid, board, id, &paths);
                        let (old_v, new_v) = (nets[k].vias.len(), new_vias.len());
                        let better = new_v < old_v
                            || (self.options.cleanup_length
                                && new_v == old_v
                                && path_length(grid, &paths) + 0.5
                                    < path_length(grid, &nets[k].paths));
                        let clean = better
                            && paths.iter().flatten().all(|&c| cong.occ[c as usize] == 0)
                            && new_vias.iter().all(|&c| cong.vocc[c as usize] == 0)
                            && fp.iter().all(|&c| lines[c as usize] == 0)
                            && vfp.iter().all(|&c| vias[c as usize] == 0);
                        if clean {
                            improved += 1;
                            saved += (nets[k].vias.len() - new_vias.len()) / grid.nl as usize;
                            let net = &mut nets[k];
                            (net.fp, net.vfp, net.vias, net.paths) = (fp, vfp, new_vias, paths);
                        }
                    }
                    cong.add(grid, &nets[k], 1);
                    count(&mut lines, &mut nets[k].paths.iter().flatten().copied(), 1);
                    count(&mut vias, &mut nets[k].vias.iter().copied(), 1);
                    if !workers.is_empty() && (old[0] != nets[k].fp || old[1] != nets[k].vfp) {
                        let [ofp, ovfp] = old;
                        log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
                    }
                }
            }
            info!(
                pass,
                vias_removed = saved,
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
