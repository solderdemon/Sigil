//! Moves that push other nets aside (ADR-0013).
//!
//! The clean-up and the salvage route a net around copper that stays where it is. A move
//! here may cross the copper of other nets at a price; the nets that are in the way then
//! have to find a new way themselves, and may push others in turn. A move is taken only if
//! everybody ends up without a conflict and the nets together are better off; otherwise
//! nothing changes.

use std::collections::{BTreeMap, HashSet, VecDeque};

use sigil_core::Board;

use super::{
    At, Router, SCALE,
    congestion::Congestion,
    geometry::{backtrace, footprints, path_length},
    lockstep::sync_lanes,
    missing,
    nets::{Found, NetState},
    options::RouteResult,
    salvage::{Lines, prune},
    search::Search,
    workers::{Worker, sync_workers},
};
use crate::{
    CellIdx, RouteError, RoutingGrid, Stage, WaveRequest, WavefrontSolver, next_grid_epoch,
    solver::INF,
};

/// Moves tried against one state (in parallel when there are workers).
const GROUP: usize = 8;
/// How much more the copper placed in this move counts than copper that was there before:
/// the nets pushed aside should go around it, not push it back. Doubled whenever a net has
/// to move again.
const PLACED: i32 = 8;

/// What to try.
#[derive(Clone, Copy, Debug)]
pub(super) enum Move {
    /// Route a net again from scratch.
    Net(usize),
    /// Join the piece of an incomplete net that has this cell to the rest of the net.
    Join(usize, CellIdx),
    /// Take out the paths of a net that use this via, and join what falls apart.
    Via(usize, CellIdx),
    /// Take out the paths of all nets within some cells of this via of a net, and join what
    /// falls apart, this net first.
    Around(usize, CellIdx, u32),
    /// As `Join`, but first take out the paths of all nets within some cells of this cell: they
    /// are laid again around the new connection.
    Open(usize, CellIdx, u32),
}

/// What a move is for. Better is: fewer missing connections, then a lower sum of vias and
/// length.
#[derive(Clone, Copy)]
pub(super) struct Goal {
    /// Layer-change cost in the searches, in free cells.
    pub(super) search_via: u32,
    /// What a via is worth, in cells of length.
    pub(super) via_value: f64,
    /// Weight of someone else's footprint (see `RouteOptions::present_factor`): too low
    /// and a net crosses everybody, too high and it never pushes anyone.
    pub(super) present: f32,
    /// A move is given up when it needs more searches or moves more nets than this.
    pub(super) max_searches: usize,
    pub(super) max_nets: usize,
    /// How much worse (in cells) a move may make things.
    pub(super) slack: f64,
    /// No move may leave more connections missing than this, as far as the planes go: vias
    /// make holes in them. What a move connects must stay connected, too. `None` = do not look (it takes a check of the whole board per move).
    pub(super) max_missing: Option<usize>,
}

/// A net as it is in the move, and how often it counts in `occ` / `vocc`.
struct Placed {
    net: NetState,
    weight: i32,
}

/// The nets a move has changed so far, over the state it started from.
struct Draft<'a> {
    nets: &'a [NetState],
    changed: BTreeMap<usize, Placed>,
}

impl Draft<'_> {
    fn get(&self, k: usize) -> &NetState {
        self.changed.get(&k).map_or(&self.nets[k], |p| &p.net)
    }

    /// Nets in conflict with `k`, whose copper is in `cong`.
    fn opponents(&self, grid: &RoutingGrid, cong: &Congestion, k: usize) -> Vec<usize> {
        let Placed { net, weight } = &self.changed[&k];
        let own = *weight as u16;
        // Our lines and vias in their footprints …
        let hot = |cells: &mut dyn Iterator<Item = &CellIdx>, occ: &[u16]| -> Vec<CellIdx> {
            cells.copied().filter(|&c| occ[c as usize] > own).collect()
        };
        let line = hot(&mut net.paths.iter().flatten(), &cong.occ);
        let via = hot(&mut net.vias.iter(), &cong.vocc);
        // … and theirs in ours.
        let mut ours = vec![false; grid.len()];
        for &c in &net.fp {
            ours[c as usize] = true;
        }
        let has = |sorted: &[CellIdx], c: &CellIdx| sorted.binary_search(c).is_ok();
        (0..self.nets.len())
            .filter(|&o| o != k)
            .filter(|&o| {
                let o = self.get(o);
                line.iter().any(|c| has(&o.fp, c))
                    || via.iter().any(|c| has(&o.vfp, c))
                    || o.vias.iter().any(|c| has(&net.vfp, c))
                    || o.paths.iter().flatten().any(|&c| ours[c as usize])
            })
            .collect()
    }

    /// Change of (missing connections, cost) by the nets moved so far, without those in
    /// `pending`.
    fn change(&self, grid: &RoutingGrid, goal: Goal, pending: &VecDeque<usize>) -> (i64, f64) {
        let cost = |n: &NetState| {
            let vias = n.vias.len() as f64 / grid.nl as f64;
            vias * goal.via_value + path_length(grid, &n.paths)
        };
        let settled = self.changed.iter().filter(|(k, _)| !pending.contains(k));
        settled.fold((0, 0.0), |(open, sum), (&k, new)| {
            let (old, new) = (&self.nets[k], &new.net);
            (
                open + new.open as i64 - old.open as i64,
                sum + cost(new) - cost(old),
            )
        })
    }
}

fn better((open, cost): (i64, f64), slack: f64) -> bool {
    open < 0 || (open == 0 && cost < slack - 0.5)
}

/// The pieces that `net` is in, biggest first; plane terminals are not listed cell by
/// cell but by their index.
pub(super) struct Piece {
    cells: Vec<CellIdx>,
    planes: Vec<usize>,
}

pub(super) fn pieces(net: &NetState) -> Vec<Piece> {
    let groups: Vec<&Vec<CellIdx>> = net.terminals.iter().chain(&net.paths).collect();
    let mut root: Vec<usize> = (0..groups.len()).collect();
    fn find(root: &mut [usize], mut a: usize) -> usize {
        while root[a] != a {
            root[a] = root[root[a]];
            a = root[a];
        }
        a
    }
    let mut join = |a: usize, b: usize| {
        let (a, b) = (find(&mut root, a), find(&mut root, b));
        root[a.max(b)] = a.min(b);
    };
    // Who is in a cell, sorted by cell: groups in the same one follow each other.
    let mut at: Vec<(CellIdx, usize)> = Vec::new();
    for (g, cells) in groups.iter().enumerate().skip(net.planes) {
        for &c in cells.iter() {
            (0..net.planes)
                .filter(|&p| net.terminals[p].binary_search(&c).is_ok())
                .for_each(|p| join(g, p));
            at.push((c, g));
        }
    }
    at.sort_unstable();
    for w in at.windows(2).filter(|w| w[0].0 == w[1].0) {
        join(w[0].1, w[1].1);
    }
    let mut out: BTreeMap<usize, Piece> = BTreeMap::new();
    for (g, cells) in groups.iter().enumerate() {
        let piece = out.entry(find(&mut root, g)).or_insert(Piece {
            cells: Vec::new(),
            planes: Vec::new(),
        });
        if g < net.planes {
            piece.planes.push(g);
        } else {
            piece.cells.extend(cells.iter());
        }
    }
    let mut out: Vec<Piece> = out.into_values().collect();
    for p in &mut out {
        p.cells.sort_unstable();
        p.cells.dedup();
    }
    out.sort_by_key(|p| std::cmp::Reverse((p.planes.len(), p.cells.len())));
    out
}

/// For every piece of `net` but the biggest, a cell of it, smallest piece first.
pub(super) fn loose_ends(net: &NetState) -> Vec<CellIdx> {
    let pieces = pieces(net);
    let loose = pieces.iter().skip(1).filter(|p| p.planes.is_empty());
    loose
        .rev()
        .filter_map(|p| p.cells.first().copied())
        .collect()
}

impl<S: WavefrontSolver> Router<S> {
    /// Add to `net` the cheapest path from its piece with the cell `from` to another one.
    async fn join(
        &mut self,
        grid: &mut RoutingGrid,
        cong: &mut Congestion,
        net: &mut NetState,
        from: CellIdx,
        via_cost: u32,
        out: &mut RouteResult,
    ) -> Result<bool, RouteError> {
        let pieces = pieces(net);
        let is_source = |p: &&Piece| p.cells.binary_search(&from).is_ok();
        let Some(source) = pieces.iter().find(is_source) else {
            return Ok(false);
        };
        let mut targets: Vec<CellIdx> = Vec::new();
        for p in pieces.iter().filter(|p| !is_source(p)) {
            targets.extend(&p.cells);
            targets.extend(p.planes.iter().flat_map(|&t| &net.terminals[t]));
        }
        if targets.is_empty() || !source.planes.is_empty() {
            return Ok(false);
        }
        let via_cost = if net.planes > 0 {
            self.options.plane_via_cost
        } else {
            via_cost
        };
        let req = WaveRequest {
            net: net.id.0,
            window: None,
            sources: source.cells.clone(),
            via_cost: via_cost * SCALE as u32,
            targets,
            min_step: SCALE as u32,
        };
        cong.lift(grid, net);
        let path = if self.solver.batched() {
            let epoch = next_grid_epoch();
            let deltas = if cong.is_recording_delta() {
                cong.current_deltas(grid)
            } else {
                Vec::new()
            };
            self.solve_grid_one(grid, cong, epoch, &deltas, false, &req, false, out)
                .await
                .map(|ans| ans.map(|(_, path)| path))
        } else {
            let found = self.search(grid, req, false, out).await;
            found.map(|(req, field)| {
                let best = req.targets.iter().copied();
                let best = best.min_by_key(|&c| (field.dist[c as usize], c));
                let path = best
                    .filter(|&c| field.dist[c as usize] != INF)
                    .map(|c| backtrace(grid, &req, &field, c));
                self.solver.recycle(field);
                path
            })
        };
        cong.put_back(grid, net);
        let Some(path) = path? else {
            return Ok(false);
        };
        net.paths.push(path);
        net.open = net.open.saturating_sub(1);
        Ok(true)
    }

    /// Try `what` against `nets`; `grid` and `cong` are as before on return. The result is
    /// the nets to replace, or `None` if the move does not pay.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn push(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &[NetState],
        cong: &mut Congestion,
        what: Move,
        goal: Goal,
        out: &mut RouteResult,
    ) -> Result<Option<Vec<(usize, NetState)>>, RouteError> {
        let mut draft = Draft {
            nets,
            changed: BTreeMap::new(),
        };
        let pays = self
            .push_draft(grid, board, cong, &mut draft, what, goal, out)
            .await;
        for (&k, p) in &draft.changed {
            cong.add(grid, &p.net, -p.weight);
            cong.add(grid, &nets[k], 1);
        }
        // With slack, a net that came back on its old way would count as a move.
        let new = |(&k, p): (&usize, &Placed)| p.net.paths != nets[k].paths;
        Ok((pays? && draft.changed.iter().any(new)).then(|| {
            let changed = draft.changed.into_iter();
            changed.map(|(k, p)| (k, p.net)).collect()
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn push_draft(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        cong: &mut Congestion,
        draft: &mut Draft<'_>,
        what: Move,
        goal: Goal,
        out: &mut RouteResult,
    ) -> Result<bool, RouteError> {
        let (Move::Net(first)
        | Move::Join(first, _)
        | Move::Via(first, _)
        | Move::Around(first, ..)
        | Move::Open(first, ..)) = what;
        let search = Search {
            via_cost: goal.search_via,
            margin: None,
            pathfinder: false,
        };
        let budget = out.expansions as usize + goal.max_searches;
        let mut queue = VecDeque::from([first]);
        let mut start = true;
        let mut together = 0;
        // The connection that this is for. It counts while its net waits to move again, too: pushed
        // back by a net that it pushed, it has to find another way, not to be given up.
        let gain = matches!(what, Move::Join(..) | Move::Open(..)) as usize;
        if let Move::Around(_, at, radius) | Move::Open(_, at, radius) = what {
            let open = matches!(what, Move::Open(..));
            if !open && !draft.nets[first].vias.contains(&at) {
                return Ok(false);
            }
            for (k, net) in clear_around(grid, board, draft.nets, first, at, radius) {
                cong.add(grid, &draft.nets[k], -1);
                cong.add(grid, &net, PLACED);
                draft.changed.insert(
                    k,
                    Placed {
                        net,
                        weight: PLACED,
                    },
                );
                if k != first {
                    queue.push_back(k);
                }
            }
            together = queue.len();
            start = open;
        }
        while let Some(k) = queue.pop_front() {
            // Take the net out. The entry in `changed` always says what is in `cong`.
            let old = draft.get(k).clone();
            let weight = match draft.changed.get(&k) {
                Some(p) => {
                    cong.add(grid, &p.net, -p.weight);
                    (2 * p.weight).min(64 * PLACED)
                }
                None => {
                    cong.add(grid, &old, -1);
                    PLACED
                }
            };
            let mut net = NetState {
                fp: Vec::new(),
                vfp: Vec::new(),
                vias: Vec::new(),
                ..old
            };
            let mut may_miss = draft.nets[k].open;
            if k == first && !start {
                may_miss = may_miss.saturating_sub(gain);
            }
            draft.changed.insert(
                k,
                Placed {
                    net: net.clone(),
                    weight,
                },
            );

            match what {
                Move::Join(_, from) if start => {
                    let via = goal.search_via;
                    if !self.join(grid, cong, &mut net, from, via, out).await? {
                        return Ok(false);
                    }
                }
                Move::Open(_, from, _) if start => {
                    // This one first: it had no way when its turn came last.
                    let via = goal.search_via;
                    if !self.join(grid, cong, &mut net, from, via, out).await? {
                        return Ok(false);
                    }
                    let fewer = may_miss.saturating_sub(1);
                    self.join_all(grid, cong, &mut net, fewer, goal, out)
                        .await?;
                }
                Move::Via(_, via) if start => {
                    if !net.paths.iter().any(|p| p.contains(&via)) {
                        return Ok(false);
                    }
                    let kept = prune(&net, |i| !net.paths[i].contains(&via));
                    (net.paths, net.open) = (kept.paths, kept.open);
                    self.join_all(grid, cong, &mut net, may_miss, goal, out)
                        .await?;
                }
                _ if start => {
                    let spec = self.search_net(grid, cong, &net, search).await;
                    spec.count_in(out);
                    let Found { paths, open } = spec.found?;
                    (net.paths, net.open) = (paths, open);
                }
                _ => {
                    self.repair(grid, board, cong, draft, k, &mut net, may_miss, goal, out)
                        .await?;
                }
            }
            start = false;
            if net.open > may_miss {
                return Ok(false);
            }
            (net.fp, net.vfp, net.vias) = footprints(grid, board, &net, &net.paths);
            cong.add(grid, &net, weight);
            draft.changed.insert(k, Placed { net, weight });

            for o in draft.opponents(grid, cong, k) {
                if !queue.contains(&o) {
                    queue.push_back(o);
                }
            }
            let new = queue.iter().filter(|k| !draft.changed.contains_key(k));
            let moved = draft.changed.len() + new.count();
            // The nets that still have to move will hardly gain by it.
            together = together.saturating_sub(1);
            let (mut open, cost) = draft.change(grid, goal, &queue);
            if queue.contains(&first) {
                open -= gain as i64;
            }
            if moved > goal.max_nets
                || (together == 0 && !better((open, cost), goal.slack))
                || (!queue.is_empty() && out.expansions as usize >= budget)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Reroute only those paths of `net` (`k`) that are in the way of the nets moved so far.
    #[allow(clippy::too_many_arguments)]
    async fn repair(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        cong: &mut Congestion,
        draft: &Draft<'_>,
        k: usize,
        net: &mut NetState,
        may_miss: usize,
        goal: Goal,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let others = || draft.changed.iter().filter(|&(&o, _)| o != k);
        let lines: HashSet<CellIdx> = others()
            .flat_map(|(_, p)| p.net.paths.iter().flatten().copied())
            .collect();
        let vias: HashSet<CellIdx> = others()
            .flat_map(|(_, p)| p.net.vias.iter().copied())
            .collect();
        let kept = prune(net, |i| {
            // The cheap test first.
            if net.paths[i].iter().any(|&c| cong.occ[c as usize] > 0) {
                return false;
            }
            let (fp, vfp, own) = footprints(grid, board, net, &net.paths[i..=i]);
            own.iter().all(|&c| cong.vocc[c as usize] == 0)
                && !fp.iter().any(|c| lines.contains(c))
                && !vfp.iter().any(|c| vias.contains(c))
        });
        (net.paths, net.open) = (kept.paths, kept.open);
        self.join_all(grid, cong, net, may_miss, goal, out).await
    }

    /// Join the loose pieces of `net` until no more than `may_miss` are left.
    async fn join_all(
        &mut self,
        grid: &mut RoutingGrid,
        cong: &mut Congestion,
        net: &mut NetState,
        may_miss: usize,
        goal: Goal,
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let mut closed: HashSet<CellIdx> = HashSet::new();
        while net.open > may_miss {
            let ends = loose_ends(net);
            let Some(&from) = ends.iter().find(|c| !closed.contains(c)) else {
                break;
            };
            let via = goal.search_via;
            if !self.join(grid, cong, net, from, via, out).await? {
                closed.insert(from);
            }
        }
        Ok(())
    }

    /// Try `moves` in order and commit those that pay; returns how many. The routing must be
    /// without conflicts and stays so. Moves are tried in groups against one state and
    /// committed one by one if that still works with the ones before, so the result does
    /// not depend on the number of threads (as in the clean-up, ADR-0006).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn push_all(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        moves: Vec<Move>,
        goal: Goal,
        (stage, pass): (Stage, u32),
        out: &mut RouteResult,
    ) -> Result<usize, RouteError> {
        if moves.is_empty() {
            return Ok(0);
        }
        let present = std::mem::replace(&mut cong.present, goal.present);
        cong.refresh_all(grid);
        sync_workers(workers, grid, cong);
        let mut lines = Lines::new(grid, nets);
        let mut max_missing = goal.max_missing;
        let mut log: Vec<[Vec<CellIdx>; 4]> = Vec::new();
        let mut base_epoch = next_grid_epoch();
        let group = if self.options.batch > 1 { GROUP } else { 1 };
        let use_lanes = self.solver.batched() && group > 1 && workers.is_empty();
        if use_lanes {
            sync_lanes(&mut self.lanes, group, grid, cong);
        }
        // With: is it the second try?
        let mut todo: VecDeque<(Move, bool)> = moves.into_iter().map(|m| (m, false)).collect();
        let mut taken = 0;
        let total = todo.len();
        while !todo.is_empty() {
            let at = At {
                stage,
                pass,
                done: total.saturating_sub(todo.len()),
                total,
                conflicts: 0,
            };
            if self.halt(grid, nets, at) {
                break;
            }
            let chunk: Vec<(Move, bool)> = todo.drain(..group.min(todo.len())).collect();
            let results = if use_lanes && chunk.len() > 1 {
                self.push_lockstep(grid, board, nets, cong, &chunk, goal, &log, base_epoch)
                    .await
            } else if workers.is_empty() {
                let mut results = Vec::with_capacity(chunk.len());
                for &(m, _) in &chunk {
                    let mut own = RouteResult::default();
                    let r = self.push(grid, board, nets, cong, m, goal, &mut own).await;
                    results.push((r, own.expansions));
                }
                results
            } else {
                let nets = &*nets;
                self.on_workers(chunk.len(), workers, &log, |router, grid, cong, i| {
                    let mut own = RouteResult::default();
                    let push = router.push(grid, board, nets, cong, chunk[i].0, goal, &mut own);
                    let r = crate::parallel::block_ready(push);
                    (r, own.expansions)
                })
            };
            let mut touched: HashSet<usize> = HashSet::new();
            let mut again = Vec::new();
            for (&(what, second), (changed, expansions)) in chunk.iter().zip(results) {
                out.expansions += expansions;
                let Some(changed) = changed? else { continue };
                let fresh = !changed.iter().any(|(k, _)| touched.contains(k));
                if fresh && commit(grid, nets, cong, &mut lines, &changed) {
                    let swap = |nets: &mut [NetState], changed: &mut [(usize, NetState)]| {
                        for (k, net) in changed {
                            std::mem::swap(&mut nets[*k], net);
                        }
                    };
                    // From here on `changed` is what was there before.
                    let mut changed = changed;
                    swap(nets, &mut changed);
                    let left = max_missing.map(|m| (m, missing(grid, board, nets).connections));
                    if left.is_some_and(|(max, now)| now > max) {
                        for (k, old) in &changed {
                            cong.add(grid, &nets[*k], -1);
                            lines.add(&nets[*k], -1);
                            cong.add(grid, old, 1);
                            lines.add(old, 1);
                        }
                        swap(nets, &mut changed);
                        continue;
                    }
                    max_missing = left.map(|(_, now)| now);
                    taken += 1;
                    base_epoch = next_grid_epoch();
                    for (k, old) in changed {
                        touched.insert(k);
                        if !workers.is_empty() || use_lanes {
                            let net = &nets[k];
                            log.push([old.fp, old.vfp, net.fp.clone(), net.vfp.clone()]);
                        }
                    }
                } else if !second {
                    again.push((what, true));
                }
            }
            again.into_iter().rev().for_each(|m| todo.push_front(m));
        }
        cong.present = present;
        cong.refresh_all(grid);
        Ok(taken)
    }
}

/// Put the `changed` nets into `cong` and `lines` in place of what `nets` says, if nobody
/// is in their way.
fn commit(
    grid: &mut RoutingGrid,
    nets: &[NetState],
    cong: &mut Congestion,
    lines: &mut Lines,
    changed: &[(usize, NetState)],
) -> bool {
    for (k, _) in changed {
        cong.add(grid, &nets[*k], -1);
        lines.add(&nets[*k], -1);
    }
    let mut placed = 0;
    for (_, net) in changed {
        let prints = (&net.fp[..], &net.vfp[..], &net.vias[..]);
        if !lines.clear(cong, net.paths.iter().flatten(), prints) {
            break;
        }
        cong.add(grid, net, 1);
        lines.add(net, 1);
        placed += 1;
    }
    if placed == changed.len() {
        return true;
    }
    for (_, net) in &changed[..placed] {
        cong.add(grid, net, -1);
        lines.add(net, -1);
    }
    for (k, _) in changed {
        cong.add(grid, &nets[*k], 1);
        lines.add(&nets[*k], 1);
    }
    false
}

/// The nets with paths within `radius` cells of `at` (on any layer), without those paths:
/// `first`, then the others, those with the least to lay again first. Nets with planes stay.
fn clear_around(
    grid: &RoutingGrid,
    board: &Board,
    nets: &[NetState],
    first: usize,
    at: CellIdx,
    radius: u32,
) -> Vec<(usize, NetState)> {
    let (nx, plane) = (grid.nx, grid.nx * grid.ny);
    let xy = |c: CellIdx| ((c % plane) % nx, (c % plane) / nx);
    let (x, y) = xy(at);
    let near = |&c: &CellIdx| {
        let (a, b) = xy(c);
        a.abs_diff(x) <= radius && b.abs_diff(y) <= radius
    };
    let mut found: Vec<(usize, usize, NetState)> = Vec::new();
    for (k, net) in nets.iter().enumerate() {
        if k != first && net.planes > 0 {
            continue;
        }
        let hit: Vec<bool> = net.paths.iter().map(|p| p.iter().any(near)).collect();
        if !hit.contains(&true) {
            continue;
        }
        let kept = prune(net, |i| !hit[i]);
        let len = |paths: &[Vec<CellIdx>]| paths.iter().map(Vec::len).sum::<usize>();
        let gone = len(&net.paths) - len(&kept.paths);
        let mut net = net.clone();
        (net.paths, net.open) = (kept.paths, kept.open);
        (net.fp, net.vfp, net.vias) = footprints(grid, board, &net, &net.paths);
        found.push((if k == first { 0 } else { gone }, k, net));
    }
    found.sort_by_key(|&(gone, k, _)| (gone, k));
    found.into_iter().map(|(_, k, net)| (k, net)).collect()
}
