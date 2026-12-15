//! Lockstep batches for batching solvers (GPU, ADR-0002).

use super::{
    Router,
    congestion::Congestion,
    nets::{Found, NetState},
    options::RouteResult,
    search::spanning_tree,
};
use crate::{
    CellIdx, RouteError, RoutingGrid, WaveRequest, WavefrontSolver, WindowProblem, solver::INF,
};

impl<S: WavefrontSolver> Router<S> {
    /// Route the nets of one batch in lockstep (ADR-0002): every round hands the
    /// solver the next search of every unfinished net at once ([`WavefrontSolver::
    /// solve_batch`]) — with [`RouteOptions::connections`] every connection of every net,
    /// in a single round. Each net's problems are a snapshot of the board with only its
    /// *own* old copper removed and its own pad bans lifted — the same state the
    /// sequential batch loop gives it, so the result is identical to routing the batch
    /// one net at a time. The nets' old copper is still in `cong` on return.
    pub(super) async fn route_lockstep(
        &mut self,
        grid: &mut RoutingGrid,
        nets: &[NetState],
        cong: &mut Congestion,
        chunk: &[usize],
        out: &mut RouteResult,
    ) -> Result<Vec<Found>, RouteError> {
        struct Run {
            tree: Vec<CellIdx>,
            /// Tree growth: unconnected terminals. Connections: empty.
            remaining: Vec<Vec<CellIdx>>,
            /// Connections not searched yet (only with `RouteOptions::connections`).
            conns: Vec<(usize, usize)>,
            paths: Vec<Vec<CellIdx>>,
            /// Nets with planes: the next terminal to connect; `tree` is what is
            /// connected beside the first plane terminal. `0` for other nets.
            next: usize,
            open: usize,
        }
        let via_cost = self.options.via_cost;
        let connections = self.options.connections;
        let mut runs: Vec<Run> = chunk
            .iter()
            .map(|&k| {
                let t = &nets[k].terminals;
                if nets[k].planes > 0 {
                    return Run {
                        tree: Vec::new(),
                        remaining: Vec::new(),
                        conns: Vec::new(),
                        paths: Vec::new(),
                        next: 1,
                        open: 0,
                    };
                }
                Run {
                    tree: t[0].clone(),
                    remaining: if connections {
                        Vec::new()
                    } else {
                        t[1..].to_vec()
                    },
                    conns: if connections {
                        spanning_tree(grid, t)
                    } else {
                        Vec::new()
                    },
                    paths: Vec::new(),
                    next: 0,
                    open: 0,
                }
            })
            .collect();
        // Problems of net `k` for `reqs`, on the board as net `k` sees it.
        let snapshot =
            |grid: &mut RoutingGrid, cong: &mut Congestion, k: usize, reqs: &[&WaveRequest]| {
                let net = &nets[k];
                cong.lift(grid, net);
                let ps: Vec<WindowProblem> = reqs
                    .iter()
                    .map(|req| WindowProblem::extract(grid, req))
                    .collect();
                cong.put_back(grid, net);
                ps
            };
        let count = |out: &mut RouteResult, ps: &[WindowProblem]| {
            out.expansions += ps.len() as u32;
            out.pf_searches += ps.len() as u32;
            out.pf_window_cells += ps.iter().map(|p| p.len() as u64).sum::<u64>();
        };
        let dist_of =
            |p: &WindowProblem, f: &[u32], c: CellIdx| p.local(c).map_or(INF, |i| f[i as usize]);
        loop {
            // (run, request) of every search of this round, grouped by run.
            let mut owner: Vec<usize> = Vec::new();
            let mut reqs: Vec<WaveRequest> = Vec::new();
            let mut problems: Vec<WindowProblem> = Vec::new();
            for (j, run) in runs.iter().enumerate() {
                let k = chunk[j];
                let (id, margin, t) = (nets[k].id, nets[k].margin, &nets[k].terminals);
                let first = reqs.len();
                if run.next > 0 {
                    if run.next < t.len() {
                        reqs.push(
                            self.plane_request(grid, &nets[k], run.next, &run.tree, margin, false),
                        );
                    }
                } else if connections {
                    for &(a, b) in &run.conns {
                        reqs.push(
                            self.connection_request(grid, id, &t[a], &t[b], via_cost, margin),
                        );
                    }
                } else if !run.remaining.is_empty() {
                    let rem: Vec<&Vec<CellIdx>> = run.remaining.iter().collect();
                    reqs.push(self.wave_request(grid, id, &run.tree, &rem, via_cost, margin));
                }
                if reqs.len() > first {
                    let mine: Vec<&WaveRequest> = reqs[first..].iter().collect();
                    problems.extend(snapshot(grid, cong, k, &mine));
                    owner.extend(std::iter::repeat_n(j, reqs.len() - first));
                }
            }
            if reqs.is_empty() {
                break;
            }
            let mut fields = self.solver.solve_batch(&problems).await?;
            count(out, &problems);

            // No terminal inside the window: repeat those searches on the whole grid.
            let retry: Vec<usize> = (0..reqs.len())
                .filter(|&i| {
                    reqs[i].window.is_some()
                        && reqs[i]
                            .targets
                            .iter()
                            .all(|&t| dist_of(&problems[i], &fields[i], t) == INF)
                })
                .collect();
            if !retry.is_empty() {
                let mut again = Vec::with_capacity(retry.len());
                for &i in &retry {
                    let (run, net) = (&runs[owner[i]], &nets[chunk[owner[i]]]);
                    if run.next > 0 {
                        reqs[i] =
                            self.plane_request(grid, net, run.next, &run.tree, net.margin, true);
                    }
                    reqs[i].window = None;
                    again.extend(snapshot(grid, cong, chunk[owner[i]], &[&reqs[i]]));
                }
                let new_fields = self.solver.solve_batch(&again).await?;
                count(out, &again);
                out.window_fallbacks += retry.len() as u32;
                for ((&i, p), f) in retry.iter().zip(again).zip(new_fields) {
                    (problems[i], fields[i]) = (p, f);
                }
            }

            for (i, &j) in owner.iter().enumerate() {
                let (p, f) = (&problems[i], &fields[i]);
                let run = &mut runs[j];
                if connections || run.next > 0 {
                    // Nearest cell of the far terminal; ties by cell index, as in `route_net`.
                    let Some(&target) = reqs[i]
                        .targets
                        .iter()
                        .min_by_key(|&&c| (dist_of(p, f, c), c))
                    else {
                        continue;
                    };
                    match p.local(target).filter(|&t| f[t as usize] != INF) {
                        Some(t) => {
                            let path = p.backtrace(f, t);
                            if run.next > 0 {
                                run.tree.extend(&path);
                                run.tree.extend(&nets[chunk[j]].terminals[run.next]);
                            }
                            run.paths.push(path);
                        }
                        None => run.open += 1,
                    }
                    if run.next > 0 {
                        run.next += 1;
                    }
                    continue;
                }
                // Nearest unconnected terminal; ties by cell index, as in `route_net`.
                let best = run
                    .remaining
                    .iter()
                    .enumerate()
                    .flat_map(|(k, cells)| cells.iter().map(move |&c| (k, c)))
                    .min_by_key(|&(_, c)| (dist_of(p, f, c), c));
                let Some((k, target)) = best else {
                    run.remaining.clear();
                    continue;
                };
                let Some(t) = p.local(target).filter(|&t| f[t as usize] != INF) else {
                    run.tree = run.remaining.swap_remove(0);
                    run.open += 1;
                    continue;
                };
                let path = p.backtrace(f, t);
                run.tree.extend(path.iter().copied());
                let done = run.remaining.swap_remove(k);
                run.tree.extend(done);
                run.paths.push(path);
            }
            for run in &mut runs {
                run.conns.clear();
            }
        }
        Ok(runs
            .into_iter()
            .map(|r| Found {
                paths: r.paths,
                open: r.open,
            })
            .collect())
    }
}
