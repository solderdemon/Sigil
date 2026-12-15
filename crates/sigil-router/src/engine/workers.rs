//! Parallel workers (ADR-0006): nets of one batch searched at once, each worker on its
//! own copy of the state; committed in batch order.

use std::sync::atomic::{AtomicUsize, Ordering};

use sigil_core::Board;

use super::{
    Router,
    congestion::Congestion,
    nets::{NetState, install},
    options::{RouteOptions, RouteResult},
    search::Search,
};
use crate::{
    CellIdx, RouteError, RoutingGrid, WavefrontSolver,
    parallel::{Fork, SyncSolver, block_ready},
};

/// A parallel PathFinder worker (ADR-0006): its own copy of the grid costs and the
/// congestion state, brought up to date by replaying the iteration's committed changes.
pub(super) struct Worker {
    pub(super) grid: RoutingGrid,
    pub(super) cong: Congestion,
    pub(super) solver: Box<dyn SyncSolver>,
    /// Entries of the iteration's commit log already replayed.
    pub(super) applied: usize,
    /// Results of the current batch: (position in the batch, result).
    pub(super) done: Vec<(usize, Spec)>,
}

/// Result of one net's search on a worker, and its counters.
pub(super) struct Spec {
    pub(super) paths: Result<Option<Vec<Vec<CellIdx>>>, RouteError>,
    pub(super) out: RouteResult,
}

/// Copy the main state into every worker and reset their commit-log position.
pub(super) fn sync_workers(workers: &mut [Worker], grid: &RoutingGrid, cong: &Congestion) {
    for w in workers {
        w.grid.cost.clone_from(&grid.cost);
        w.grid.via_penalty.clone_from(&grid.via_penalty);
        w.cong.history.clone_from(&cong.history);
        w.cong.occ.clone_from(&cong.occ);
        w.cong.vocc.clone_from(&cong.vocc);
        w.cong.present = cong.present;
        w.applied = 0;
    }
}

impl Worker {
    /// Bring the copy up to the main state: apply commits it has not seen.
    fn replay(&mut self, log: &[[Vec<CellIdx>; 4]]) {
        for [ofp, ovfp, nfp, nvfp] in &log[self.applied..] {
            self.cong.add_cells(&mut self.grid, ofp, ovfp, -1);
            self.cong.add_cells(&mut self.grid, nfp, nvfp, 1);
        }
        self.applied = log.len();
    }

    /// Route `net` against the copy minus its own copper; the copy is restored after.
    fn route(&mut self, opts: &RouteOptions, net: &NetState, wide: bool, search: Search) -> Spec {
        self.cong.add(&mut self.grid, net, -1);
        self.cong.begin(&mut self.grid, net.id, wide);
        let mut router = Router {
            solver: Fork {
                inner: &mut *self.solver,
            },
            options: opts.clone(),
            executor: None,
        };
        let mut out = RouteResult::default();
        let paths =
            block_ready(router.route_net(&self.grid, net.id, &net.terminals, search, &mut out));
        self.cong.end(&mut self.grid);
        self.cong.add(&mut self.grid, net, 1);
        Spec { paths, out }
    }
}

impl<S: WavefrontSolver> Router<S> {
    /// One worker per executor thread (none without an executor, without batches or with
    /// a solver that cannot be forked), each with its own copy of `grid` and `cong`.
    pub(super) fn fork_workers(&self, grid: &RoutingGrid, cong: &Congestion) -> Vec<Worker> {
        let threads = self.executor.as_ref().map_or(1, |e| e.threads());
        let mut workers: Vec<Worker> = Vec::new();
        if threads > 1 && self.options.batch > 1 && !self.solver.batched() {
            for _ in 0..threads {
                let Some(solver) = self.solver.fork() else {
                    workers.clear();
                    break;
                };
                workers.push(Worker {
                    grid: grid.clone(),
                    cong: cong.clone(),
                    solver,
                    applied: 0,
                    done: Vec::new(),
                });
            }
        }
        workers
    }

    /// Route one Jacobi batch (`chunk`, every net against the same snapshot minus its own
    /// copper) on `workers` in parallel and commit it in order (ADR-0006). Leaves `grid`,
    /// `cong` and `nets` exactly as the sequential batch loop does.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn route_batch_parallel(
        &self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        chunk: &[usize],
        workers: &mut [Worker],
        log: &mut Vec<[Vec<CellIdx>; 4]>,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let search = Search {
            via_cost: self.options.via_cost,
            margin: None,
            pathfinder: true,
        };
        let results = self.run_workers(board, nets, chunk, workers, log, search, true);
        for (i, spec) in results.into_iter().enumerate() {
            let k = chunk[i];
            out.expansions += spec.out.expansions;
            out.pf_searches += spec.out.pf_searches;
            out.pf_window_cells += spec.out.pf_window_cells;
            out.window_fallbacks += spec.out.window_fallbacks;
            out.parallel_nets += 1;
            let old = [
                std::mem::take(&mut nets[k].fp),
                std::mem::take(&mut nets[k].vfp),
            ];
            cong.add_cells(grid, &old[0], &old[1], -1);
            install(grid, board, cong, &mut nets[k], spec.paths?);
            let [ofp, ovfp] = old;
            log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
        }
        Ok(())
    }

    /// Search every net of `chunk` on `workers` (each against its copy, brought up to
    /// `log`, minus the net's own copper); results in `chunk` order. With `own_margin`
    /// a net uses its PathFinder window margin instead of `search.margin`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_workers(
        &self,
        board: &Board,
        nets: &[NetState],
        chunk: &[usize],
        workers: &mut [Worker],
        log: &[[Vec<CellIdx>; 4]],
        search: Search,
        own_margin: bool,
    ) -> Vec<Spec> {
        let exec = self
            .executor
            .clone()
            .expect("workers exist only with an executor");
        {
            let next = AtomicUsize::new(0);
            let (opts, next) = (&self.options, &next);
            let tasks: Vec<Box<dyn FnOnce() + Send + '_>> = workers
                .iter_mut()
                .take(chunk.len())
                .map(|w| {
                    Box::new(move || {
                        w.replay(log);
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&k) = chunk.get(i) else { break };
                            let net = &nets[k];
                            let wide = board.track_width_of(net.id) > board.rules.track_width;
                            let mut search = search;
                            if own_margin {
                                search.margin = net.margin;
                            }
                            let spec = w.route(opts, net, wide, search);
                            w.done.push((i, spec));
                        }
                    }) as Box<dyn FnOnce() + Send + '_>
                })
                .collect();
            exec.run(tasks);
        }
        let mut results: Vec<(usize, Spec)> =
            workers.iter_mut().flat_map(|w| w.done.drain(..)).collect();
        results.sort_unstable_by_key(|r| r.0);
        results.into_iter().map(|(_, spec)| spec).collect()
    }
}
