//! Parallel workers (ADR-0006): nets of one batch searched at once, each worker on its
//! own copy of the state; committed in batch order.

use std::sync::atomic::{AtomicUsize, Ordering};

use sigil_core::Board;

use super::{
    Router,
    congestion::Congestion,
    nets::{NetState, install},
    options::RouteResult,
    search::{Search, Spec},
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
}

/// Copy the main state into every worker and reset their commit-log position.
pub(super) fn sync_workers(workers: &mut [Worker], grid: &RoutingGrid, cong: &Congestion) {
    for w in workers {
        w.cong.settle(&mut w.grid);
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
                let mut cong = cong.clone();
                cong.keep_bans = true;
                workers.push(Worker {
                    grid: grid.clone(),
                    cong,
                    solver,
                    applied: 0,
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
        let results = self.run_workers(nets, chunk, workers, log, search, true);
        for (i, spec) in results.into_iter().enumerate() {
            let k = chunk[i];
            spec.count_in(out);
            out.parallel_nets += 1;
            let [ofp, ovfp] = [nets[k].fp.clone(), nets[k].vfp.clone()];
            install(grid, board, cong, &mut nets[k], Some(spec.found?));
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
        nets: &[NetState],
        chunk: &[usize],
        workers: &mut [Worker],
        log: &[[Vec<CellIdx>; 4]],
        search: Search,
        own_margin: bool,
    ) -> Vec<Spec> {
        self.on_workers(chunk.len(), workers, log, |router, grid, cong, i| {
            let net = &nets[chunk[i]];
            let mut search = search;
            if own_margin {
                search.margin = net.margin;
            }
            block_ready(router.search_net(grid, cong, net, search))
        })
    }

    /// Run `job` for `0..jobs` on `workers`, each with its copy of the state brought up to
    /// `log`; results in order. `job` must leave the copy as it was.
    pub(super) fn on_workers<T: Send>(
        &self,
        jobs: usize,
        workers: &mut [Worker],
        log: &[[Vec<CellIdx>; 4]],
        job: impl Fn(&mut Router<Fork<'_>>, &mut RoutingGrid, &mut Congestion, usize) -> T + Sync,
    ) -> Vec<T> {
        let exec = self
            .executor
            .clone()
            .expect("workers exist only with an executor");
        let mut done: Vec<Vec<(usize, T)>> = workers.iter().map(|_| Vec::new()).collect();
        {
            let next = AtomicUsize::new(0);
            let (opts, next, job) = (&self.options, &next, &job);
            let tasks: Vec<Box<dyn FnOnce() + Send + '_>> = workers
                .iter_mut()
                .zip(&mut done)
                .take(jobs)
                .map(|(w, done)| {
                    Box::new(move || {
                        w.replay(log);
                        let mut router = Router {
                            solver: Fork {
                                inner: &mut *w.solver,
                            },
                            options: opts.clone(),
                            executor: None,
                            watch: None,
                            stopped: false,
                            finer: Some(1),
                            lanes: Vec::new(),
                        };
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= jobs {
                                break;
                            }
                            done.push((i, job(&mut router, &mut w.grid, &mut w.cong, i)));
                        }
                    }) as Box<dyn FnOnce() + Send + '_>
                })
                .collect();
            exec.run(tasks);
        }
        let mut results: Vec<(usize, T)> = done.into_iter().flatten().collect();
        results.sort_unstable_by_key(|r| r.0);
        results.into_iter().map(|(_, r)| r).collect()
    }
}
