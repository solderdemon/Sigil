//! Lockstep batches for batching solvers (GPU, ADR-0002):
//! - [`Router::route_lockstep`] batches net searches across a Jacobi PathFinder or
//!   fixed-copper clean-up chunk, uploading each net's sparse [`CellDelta`]s once and
//!   reusing its VRAM slot across multi-pin tree growth.
//! - [`Router::push_lockstep`] drives a group of independent pushing [`Move`]s (`shove`)
//!   concurrently in lockstep on isolated state [`Lane`]s, batching their wavefront
//!   queries into shared [`WavefrontSolver::solve_grid_paths`] dispatches.

use std::{
    cell::RefCell,
    future::{Future, poll_fn},
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

use sigil_core::Board;

use super::{
    Router,
    congestion::Congestion,
    nets::{Found, NetState},
    options::RouteResult,
    search::{Search, Win, spanning_tree},
    shove::{Goal, Move},
};
use crate::{
    CellDelta, CellIdx, DistanceField, GridPath, GridProblem, RouteError, RoutingGrid, WaveRequest,
    WavefrontSolver, next_grid_epoch,
};

/// Isolated `(grid, cong)` state copy for one concurrent lockstep pushing move, kept in
/// sync with the main state by replaying committed footprint diffs (like `Worker`).
pub(super) struct Lane {
    pub(super) grid: RoutingGrid,
    pub(super) cong: Congestion,
    pub(super) applied: usize,
}

impl Lane {
    fn replay(&mut self, log: &[[Vec<CellIdx>; 4]]) {
        for [ofp, ovfp, nfp, nvfp] in &log[self.applied..] {
            self.cong.add_cells(&mut self.grid, ofp, ovfp, -1);
            self.cong.add_cells(&mut self.grid, nfp, nvfp, 1);
        }
        self.applied = log.len();
    }
}

pub(super) fn sync_lanes(
    lanes: &mut Vec<Lane>,
    count: usize,
    grid: &RoutingGrid,
    cong: &Congestion,
) {
    if lanes.len() != count || lanes.first().is_some_and(|l| l.grid.len() != grid.len()) {
        lanes.clear();
        for _ in 0..count {
            lanes.push(Lane {
                grid: grid.clone(),
                cong: cong.clone(),
                applied: 0,
            });
        }
        return;
    }
    for l in lanes {
        l.grid.cost.clone_from(&grid.cost);
        l.grid.via_penalty.clone_from(&grid.via_penalty);
        l.cong.history.clone_from(&cong.history);
        l.cong.occ.clone_from(&cong.occ);
        l.cong.vocc.clone_from(&cong.vocc);
        l.cong.present = cong.present;
        l.cong.hard = cong.hard;
        l.cong.owner_epoch = cong.owner_epoch;
        l.applied = 0;
    }
}

enum SlotIo {
    Idle,
    Ask(GridProblem),
    Ans(GridPath),
}

/// Virtual batching solver handed to one lockstep pushing [`Lane`]: suspends on each
/// [`WavefrontSolver::solve_grid_paths`] call so the outer driver can submit all lanes'
/// pending queries in one GPU dispatch.
struct SlotSolver {
    slot: u32,
    last_lane_epoch: u64,
    io: Rc<RefCell<Vec<SlotIo>>>,
}

impl WavefrontSolver for SlotSolver {
    fn name(&self) -> &str {
        "lockstep-slot"
    }

    fn batched(&self) -> bool {
        true
    }

    async fn solve(
        &mut self,
        _grid: &RoutingGrid,
        _req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        Err(RouteError::Backend(
            "SlotSolver expects batched solve_grid_paths calls".into(),
        ))
    }

    fn solve_grid_paths(
        &mut self,
        _base: &RoutingGrid,
        (_, lane_epoch): (u64, u64),
        problems: &[GridProblem],
    ) -> impl Future<Output = Result<Vec<GridPath>, RouteError>> {
        debug_assert_eq!(problems.len(), 1);
        let mut prob = problems[0].clone();
        prob.slot = self.slot;
        // Only reuse VRAM costs when the lane is continuing the exact same `route_net`
        // epoch (no `cong` mutations in between).
        if lane_epoch != self.last_lane_epoch {
            prob.reuse_cost = false;
            prob.added_from = 0;
            self.last_lane_epoch = lane_epoch;
        }
        let idx = self.slot as usize;
        let io = self.io.clone();
        io.borrow_mut()[idx] = SlotIo::Ask(prob);
        poll_fn(move |_| {
            let mut slots = io.borrow_mut();
            if matches!(slots[idx], SlotIo::Ans(_)) {
                let SlotIo::Ans(ans) = std::mem::replace(&mut slots[idx], SlotIo::Idle) else {
                    unreachable!()
                };
                Poll::Ready(Ok(vec![ans]))
            } else {
                Poll::Pending
            }
        })
    }
}

impl<S: WavefrontSolver> Router<S> {
    /// Route the nets of one batch in lockstep (ADR-0002), used by both PathFinder
    /// negotiation (`own_margin = true`) and fixed-copper clean-up (`own_margin = false`).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn route_lockstep(
        &mut self,
        grid: &mut RoutingGrid,
        nets: &[NetState],
        cong: &mut Congestion,
        chunk: &[usize],
        search: Search,
        own_margin: bool,
        grid_epoch: u64,
        out: &mut RouteResult,
    ) -> Result<Vec<Found>, RouteError> {
        struct Run {
            tree: Vec<CellIdx>,
            remaining: Vec<Vec<CellIdx>>,
            conns: Vec<(usize, usize)>,
            paths: Vec<Vec<CellIdx>>,
            next: usize,
            open: usize,
        }
        let Search {
            via_cost,
            margin: fixed_margin,
            pathfinder,
        } = search;
        let connections = pathfinder && self.options.connections;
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

        let epochs = (cong.owner_epoch, grid_epoch);
        let net_deltas: Vec<Vec<CellDelta>> = chunk
            .iter()
            .map(|&k| {
                cong.begin_delta(grid.len());
                cong.lift(grid, &nets[k]);
                let d = cong.current_deltas(grid);
                cong.end_delta();
                cong.put_back(grid, &nets[k]);
                d
            })
            .collect();

        let count_reqs = |grid: &RoutingGrid, out: &mut RouteResult, reqs: &[WaveRequest]| {
            out.expansions += reqs.len() as u32;
            if pathfinder {
                out.pf_searches += reqs.len() as u32;
                out.pf_window_cells += reqs
                    .iter()
                    .map(|r| match r.window {
                        Some((x0, y0, x1, y1)) => {
                            let w = x1.min(grid.nx - 1) - x0 + 1;
                            let h = y1.min(grid.ny - 1) - y0 + 1;
                            w as u64 * h as u64 * grid.nl as u64
                        }
                        None => grid.len() as u64,
                    })
                    .sum::<u64>();
            }
        };

        // Per-net VRAM slot tracking for tree growth / plane runs (`!connections`).
        let mut slot_win: Vec<Option<Option<Win>>> = vec![None; chunk.len()];

        loop {
            let mut owner: Vec<usize> = Vec::new();
            let mut reqs: Vec<WaveRequest> = Vec::new();
            let mut problems: Vec<GridProblem> = Vec::new();

            for (j, run) in runs.iter().enumerate() {
                let k = chunk[j];
                let margin = if own_margin {
                    nets[k].margin
                } else {
                    fixed_margin
                };
                let (id, t) = (nets[k].id, &nets[k].terminals);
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

                for req in &reqs[first..] {
                    let (slot, reuse_cost) = if connections {
                        (problems.len() as u32, false)
                    } else {
                        let reuse = slot_win[j] == Some(req.window);
                        slot_win[j] = Some(req.window);
                        (j as u32, reuse)
                    };
                    problems.push(GridProblem {
                        slot,
                        reuse_cost,
                        full_field: false,
                        added_from: 0,
                        net: req.net,
                        via_cost: req.via_cost,
                        min_step: req.min_step,
                        window: req.window,
                        deltas: net_deltas[j].clone(),
                        sources: req.sources.clone(),
                        targets: req.targets.clone(),
                    });
                    owner.push(j);
                }
            }
            if reqs.is_empty() {
                break;
            }
            let mut answers = self
                .solver
                .solve_grid_paths(grid, epochs, &problems)
                .await?;
            count_reqs(grid, out, &reqs);

            // Repeat windowed searches that reached no target on the whole grid.
            let retry: Vec<usize> = (0..reqs.len())
                .filter(|&i| {
                    reqs[i].window.is_some() && !reqs[i].targets.is_empty() && answers[i].is_none()
                })
                .collect();
            if !retry.is_empty() {
                let mut again_reqs = Vec::with_capacity(retry.len());
                let mut again_probs = Vec::with_capacity(retry.len());
                for &i in &retry {
                    let j = owner[i];
                    let (run, net) = (&runs[j], &nets[chunk[j]]);
                    let margin = if own_margin { net.margin } else { fixed_margin };
                    if run.next > 0 {
                        reqs[i] = self.plane_request(grid, net, run.next, &run.tree, margin, true);
                    }
                    reqs[i].window = None;
                    let slot = if connections {
                        again_probs.len() as u32
                    } else {
                        slot_win[j] = Some(None);
                        j as u32
                    };
                    let req = &reqs[i];
                    again_reqs.push(req.clone());
                    again_probs.push(GridProblem {
                        slot,
                        reuse_cost: false,
                        full_field: false,
                        added_from: 0,
                        net: req.net,
                        via_cost: req.via_cost,
                        min_step: req.min_step,
                        window: None,
                        deltas: net_deltas[j].clone(),
                        sources: req.sources.clone(),
                        targets: req.targets.clone(),
                    });
                }
                let retry_epochs = if connections {
                    (epochs.0, next_grid_epoch())
                } else {
                    epochs
                };
                let new_ans = self
                    .solver
                    .solve_grid_paths(grid, retry_epochs, &again_probs)
                    .await?;
                count_reqs(grid, out, &again_reqs);
                out.window_fallbacks += retry.len() as u32;
                for (&i, ans) in retry.iter().zip(new_ans) {
                    answers[i] = ans;
                }
            }

            for (i, &j) in owner.iter().enumerate() {
                let run = &mut runs[j];
                if connections || run.next > 0 {
                    if reqs[i].targets.is_empty() {
                        if run.next > 0 {
                            run.next += 1;
                        }
                        continue;
                    }
                    match answers[i].take() {
                        Some((_, path)) => {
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
                if reqs[i].targets.is_empty() {
                    run.remaining.clear();
                    continue;
                }
                let Some((target, path)) = answers[i].take() else {
                    run.tree = run.remaining.swap_remove(0);
                    slot_win[j] = None;
                    run.open += 1;
                    continue;
                };
                let k = run
                    .remaining
                    .iter()
                    .position(|cells| cells.contains(&target))
                    .expect("winning target came from remaining");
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

    /// Run `chunk` pushing [`Move`]s concurrently in lockstep on `self.lanes`, batching
    /// all lanes' pending wavefront queries into shared GPU dispatches against `grid`.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(super) async fn push_lockstep(
        &mut self,
        grid: &RoutingGrid,
        board: &Board,
        nets: &[NetState],
        cong: &Congestion,
        chunk: &[(Move, bool)],
        goal: Goal,
        log: &[[Vec<CellIdx>; 4]],
        grid_epoch: u64,
    ) -> Vec<(Result<Option<Vec<(usize, NetState)>>, RouteError>, u32)> {
        let k = chunk.len();
        let epochs = (cong.owner_epoch, grid_epoch);
        for lane in &mut self.lanes[..k] {
            lane.replay(log);
            lane.cong.begin_delta(lane.grid.len());
        }

        let io: Rc<RefCell<Vec<SlotIo>>> =
            Rc::new(RefCell::new((0..k).map(|_| SlotIo::Idle).collect()));
        let opts = self.options.clone();

        let mut results: Vec<Option<(Result<Option<Vec<(usize, NetState)>>, RouteError>, u32)>> =
            (0..k).map(|_| None).collect();

        let err = {
            let mut futs: Vec<
                Pin<
                    Box<
                        dyn Future<
                                Output = (Result<Option<Vec<(usize, NetState)>>, RouteError>, u32),
                            > + '_,
                    >,
                >,
            > = self.lanes[..k]
                .iter_mut()
                .enumerate()
                .map(|(i, lane)| {
                    let mv = chunk[i].0;
                    let io = io.clone();
                    let opts = opts.clone();
                    Box::pin(async move {
                        let mut router = Router {
                            solver: SlotSolver {
                                slot: i as u32,
                                last_lane_epoch: 0,
                                io,
                            },
                            options: opts,
                            executor: None,
                            watch: None,
                            stopped: false,
                            finer: Some(1),
                            lanes: Vec::new(),
                        };
                        let mut own = RouteResult::default();
                        let r = router
                            .push(
                                &mut lane.grid,
                                board,
                                nets,
                                &mut lane.cong,
                                mv,
                                goal,
                                &mut own,
                            )
                            .await;
                        (r, own.expansions)
                    }) as Pin<Box<dyn Future<Output = _> + '_>>
                })
                .collect();

            let mut cx = Context::from_waker(Waker::noop());
            let mut batch_err: Option<RouteError> = None;
            loop {
                let mut ask_lanes = Vec::new();
                let mut batch_probs = Vec::new();
                let mut pending = 0usize;
                for i in 0..k {
                    if results[i].is_some() {
                        continue;
                    }
                    match futs[i].as_mut().poll(&mut cx) {
                        Poll::Ready(res) => results[i] = Some(res),
                        Poll::Pending => {
                            pending += 1;
                            let mut slots = io.borrow_mut();
                            if matches!(slots[i], SlotIo::Ask(_)) {
                                let SlotIo::Ask(prob) =
                                    std::mem::replace(&mut slots[i], SlotIo::Idle)
                                else {
                                    unreachable!()
                                };
                                ask_lanes.push(i);
                                batch_probs.push(prob);
                            }
                        }
                    }
                }
                if pending == 0 {
                    break;
                }
                debug_assert!(
                    !batch_probs.is_empty(),
                    "pending lanes without GPU requests"
                );
                match self
                    .solver
                    .solve_grid_paths(grid, epochs, &batch_probs)
                    .await
                {
                    Ok(answers) => {
                        let mut slots = io.borrow_mut();
                        for (i, ans) in ask_lanes.into_iter().zip(answers) {
                            slots[i] = SlotIo::Ans(ans);
                        }
                    }
                    Err(e) => {
                        batch_err = Some(e);
                        break;
                    }
                }
            }
            // Drop `futs` before touching `self.lanes` again; if aborted early on a backend
            // error, restore any lane that stopped mid-push from `grid` / `cong`.
            drop(futs);
            batch_err
        };

        for lane in &mut self.lanes[..k] {
            lane.cong.end_delta();
        }
        if let Some(e) = err {
            let n_lanes = self.lanes.len();
            sync_lanes(&mut self.lanes, n_lanes, grid, cong);
            let msg = e.to_string();
            return (0..k)
                .map(|_| (Err(RouteError::Backend(msg.clone())), 0))
                .collect();
        }
        results
            .into_iter()
            .map(|r| r.expect("every lane completed"))
            .collect()
    }
}
