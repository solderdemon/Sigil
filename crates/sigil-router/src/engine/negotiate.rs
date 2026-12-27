//! The PathFinder loop: batches, conflicts, history.

use std::collections::{HashMap, HashSet};

use sigil_core::Board;
use tracing::info;

use super::{
    At, Router,
    congestion::Congestion,
    nets::{Found, NetState, install},
    options::RouteResult,
    search::{Search, Win},
    workers::{Worker, sync_workers},
};
use crate::{CellIdx, RouteError, RoutingGrid, Stage, WavefrontSolver, next_grid_epoch};

/// Margin (cells) around a net's terminals when grouping nets into batches.
pub const BATCH_MARGIN: u32 = 10;

impl<S: WavefrontSolver> Router<S> {
    /// Route, find conflicts, raise their cost and reroute until none is left or the
    /// iteration budget runs out; then take out the connections that are still in the way
    /// ([`Self::salvage`]). There is no conflict on return.
    pub(super) async fn negotiate(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        let mut conflicted: Vec<bool> = vec![true; nets.len()];
        // Pairs `(a, b)`, `a < b`, that conflicted with each other in the last iteration.
        let mut pairs: HashSet<(usize, usize)> = HashSet::new();
        // Fewest conflicts so far, after each iteration.
        let mut lows: Vec<usize> = Vec::new();
        for iter in 0..self.options.max_iterations {
            out.iterations += 1;
            let todo: Vec<usize> = (0..nets.len())
                .filter(|&k| conflicted[k] || !nets[k].routed)
                .collect();
            if todo.is_empty() {
                break;
            }
            // Batches share one snapshot (Jacobi PathFinder): every net of a batch is
            // routed with only its *own* old copper removed, so it sees the others'
            // previous routes but none of their new ones; the batch's new copper replaces
            // the old at the end. With `batch == 1` this is classic PathFinder.
            let apart = self.options.batch_overlap.then_some(&pairs);
            // Workers start the iteration at the main state (history and present changed).
            let mut log: Vec<[Vec<CellIdx>; 4]> = Vec::new();
            sync_workers(workers, grid, cong);
            let mut at = At {
                stage: Stage::Negotiation,
                pass: iter,
                done: 0,
                total: todo.len(),
                conflicts: if iter == 0 {
                    0
                } else {
                    conflicted.iter().filter(|&&c| c).count()
                },
            };
            for chunk in batches(grid, nets, &todo, self.options.batch, apart) {
                if self.halt(grid, nets, at) {
                    break;
                }
                at.done += chunk.len();
                let chunk = &chunk[..];
                out.batches += 1;
                if chunk.len() > 1 && !workers.is_empty() {
                    self.route_batch_parallel(
                        grid, board, nets, cong, chunk, workers, &mut log, out,
                    )?;
                    continue;
                }
                let before: Vec<[Vec<CellIdx>; 2]> = if workers.is_empty() {
                    Vec::new()
                } else {
                    chunk
                        .iter()
                        .map(|&k| [nets[k].fp.clone(), nets[k].vfp.clone()])
                        .collect()
                };
                self.route_batch(grid, board, nets, cong, chunk, out)
                    .await?;
                for ([ofp, ovfp], &k) in before.into_iter().zip(chunk) {
                    log.push([ofp, ovfp, nets[k].fp.clone(), nets[k].vfp.clone()]);
                }
            }

            let found = find_conflicts(nets, cong);
            (conflicted, pairs) = (found.conflicted, found.pairs);
            if let Some(step) = self.options.window_margin {
                for (net, _) in nets.iter_mut().zip(&conflicted).filter(|(_, c)| **c) {
                    let cap = self.options.window_max_margin.unwrap_or(u32::MAX);
                    net.margin = net.margin.map(|m| m.saturating_add(step.max(1)).min(cap));
                }
            }
            let n_conf = conflicted.iter().filter(|&&c| c).count();
            let n_fail = nets.iter().filter(|n| n.open > 0).count();
            info!(
                iter,
                rerouted = todo.len(),
                conflicts = n_conf,
                unroutable = n_fail,
                expansions = out.expansions,
                "PathFinder iteration"
            );
            if self.finer.is_none() && !self.stopped {
                // Every net has just had the board to itself, but for a price.
                let open: usize = nets.iter().map(|n| n.open).sum();
                let failed = nets.iter().filter(|n| n.open > 0).map(|n| n.id);
                let failed: Vec<_> = failed.collect();
                let k = self.choose_pitch(board, open, &failed).await?;
                self.finer = Some(k);
                if k > 1 {
                    return Ok(());
                }
            }
            lows.push(lows.last().map_or(n_conf, |&l: &usize| l.min(n_conf)));
            let stalled = stalled(&lows, self.options.stall_iterations as usize);
            if self.stopped || n_conf == 0 || stalled {
                break;
            }
            for &c in &found.hot {
                cong.history[c as usize] += self.options.history_factor;
            }
            tracing::trace!(hot = found.hot.len(), "hot cells");
            cong.present = (cong.present * self.options.present_growth)
                .min(self.options.present_max.max(cong.present));
            cong.refresh_all(grid);
        }
        // Stopped before their turn came.
        for net in nets.iter_mut().filter(|n| !n.routed) {
            let found = Found {
                paths: Vec::new(),
                open: net.missing(),
            };
            install(grid, board, cong, net, Some(found));
        }
        self.salvage(grid, board, nets, &conflicted, cong, workers, out)
            .await
    }

    /// Route one batch (`chunk`) on this thread: one net at a time, or in lockstep if the
    /// solver takes batches.
    async fn route_batch(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        chunk: &[usize],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        // A batching solver (GPU) gets every net's next search at once; the old
        // copper stays in place meanwhile (see `route_lockstep`).
        let lockstep = self.solver.batched();
        let mut found = Vec::with_capacity(chunk.len());
        if lockstep {
            let search = Search {
                via_cost: self.options.via_cost,
                margin: None,
                pathfinder: true,
            };
            found = self
                .route_lockstep(
                    grid,
                    nets,
                    cong,
                    chunk,
                    search,
                    true,
                    next_grid_epoch(),
                    out,
                )
                .await?;
        }
        for &k in chunk.iter().filter(|_| !lockstep) {
            let search = Search {
                via_cost: self.options.via_cost,
                margin: nets[k].margin,
                pathfinder: true,
            };
            let spec = self.search_net(grid, cong, &nets[k], search).await;
            spec.count_in(out);
            found.push(spec.found?);
        }
        for (&k, found) in chunk.iter().zip(found) {
            install(grid, board, cong, &mut nets[k], Some(found));
        }
        Ok(())
    }
}

/// With at least this many nets in conflict they do not all come apart by chance any more ...
const MANY: usize = 30;
/// ... so after this many iterations ...
const MANY_ITERATIONS: usize = 25;
/// ... there have to be fewer of them by this part.
const MANY_GAIN: f64 = 0.1;

/// Is it no use to go on? `lows`: the fewest nets in conflict so far, after each iteration.
///
/// A few conflicts may vanish at once after a long time, so there any new low counts within `patience`
/// iterations. On a board that is too dense for all its nets the count just wavers, and a new low by
/// chance now and then would keep it going until the time is up, with none left to salvage.
fn stalled(lows: &[usize], patience: usize) -> bool {
    let Some((&low, before)) = lows.split_last() else {
        return false;
    };
    let ago = |n: usize| before.len().checked_sub(n).map(|i| lows[i]);
    ago(patience).is_some_and(|then| low >= then)
        || low >= MANY
            && ago(MANY_ITERATIONS).is_some_and(|then| low as f64 > then as f64 * (1.0 - MANY_GAIN))
}

/// Who is in conflict after an iteration.
struct Conflicts {
    /// Per net: whether it takes part in a conflict (on either side).
    conflicted: Vec<bool>,
    /// Pairs `(a, b)`, `a < b`, that conflict with each other.
    pairs: HashSet<(usize, usize)>,
    /// Cells where a centre line or a via is in a foreign footprint, sorted.
    hot: Vec<CellIdx>,
}

fn find_conflicts(nets: &[NetState], cong: &Congestion) -> Conflicts {
    // Conflicts. Own footprints always cover own centre line / vias, hence `> 1`.
    let mut hot: Vec<CellIdx> = Vec::new();
    let mut conflicted = vec![false; nets.len()];
    for net in nets {
        hot.extend(
            net.paths
                .iter()
                .flatten()
                .filter(|&&c| cong.occ[c as usize] > 1),
        );
        hot.extend(net.vias.iter().filter(|&&c| cong.vocc[c as usize] > 1));
    }
    hot.sort_unstable();
    hot.dedup();
    // Blame both sides of every conflict at a hot cell: a net whose centre line (via)
    // is there, paired with a *different* net whose track (via) footprint covers it.
    let hot_set: HashSet<CellIdx> = hot.iter().copied().collect();
    let mut at: HashMap<CellIdx, [Vec<usize>; 4]> = HashMap::new(); // line, fp, via, vfp
    for (k, net) in nets.iter().enumerate() {
        let lists: [&mut dyn Iterator<Item = &CellIdx>; 4] = [
            &mut net.paths.iter().flatten(),
            &mut net.fp.iter(),
            &mut net.vias.iter(),
            &mut net.vfp.iter(),
        ];
        for (kind, cells) in lists.into_iter().enumerate() {
            for c in cells.filter(|c| hot_set.contains(c)) {
                let slot = &mut at.entry(*c).or_default()[kind];
                if slot.last() != Some(&k) {
                    slot.push(k);
                }
            }
        }
    }
    let mut pairs: HashSet<(usize, usize)> = HashSet::new();
    for [line, fp, via, vfp] in at.values() {
        for (users, covers) in [(line, fp), (via, vfp)] {
            for &a in users {
                for &b in covers.iter().filter(|&&b| b != a) {
                    conflicted[a] = true;
                    conflicted[b] = true;
                    pairs.insert((a.min(b), a.max(b)));
                }
            }
        }
    }
    Conflicts {
        conflicted,
        pairs,
        hot,
    }
}

/// Split `todo` (in order) into batches of at most `max` nets; greedy, first fit. Two nets
/// share a batch if their windows (terminal bounding box + [`BATCH_MARGIN`]) are
/// disjoint, or — with `apart` — if they are not a pair in `apart`.
fn batches(
    grid: &RoutingGrid,
    nets: &[NetState],
    todo: &[usize],
    max: u32,
    apart: Option<&HashSet<(usize, usize)>>,
) -> Vec<Vec<usize>> {
    let max = max.max(1) as usize;
    if max == 1 {
        return todo.iter().map(|&k| vec![k]).collect();
    }
    let win = |k: usize| {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for &c in nets[k].terminals.iter().flatten() {
            let (x, y, _) = grid.coords(c);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let m = BATCH_MARGIN;
        (x0.saturating_sub(m), y0.saturating_sub(m), x1 + m, y1 + m)
    };
    let overlap = |a: Win, b: Win| a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3;
    let compatible = |ks: &[usize], ws: &[Win], k: usize, w| match apart {
        Some(p) => ks.iter().all(|&o| !p.contains(&(o.min(k), o.max(k)))),
        None => ws.iter().all(|&o| !overlap(o, w)),
    };
    let mut out: Vec<(Vec<usize>, Vec<Win>)> = Vec::new();
    for &k in todo {
        let w = win(k);
        match out
            .iter_mut()
            .find(|(ks, ws)| ks.len() < max && compatible(ks, ws, k, w))
        {
            Some((ks, ws)) => {
                ks.push(k);
                ws.push(w);
            }
            None => out.push((vec![k], vec![w])),
        }
    }
    out.into_iter().map(|(ks, _)| ks).collect()
}

#[cfg(test)]
mod tests {
    use super::stalled;

    #[test]
    fn many_conflicts_have_to_become_fewer() {
        // One less now and then.
        let creeping = |from: usize| -> Vec<usize> { (0..60).map(|i| from - i / 10).collect() };
        let ends = |lows: &[usize]| (1..=lows.len()).find(|&n| stalled(&lows[..n], 40));
        assert_eq!(ends(&creeping(220)), Some(26));
        assert_eq!(ends(&creeping(20)), None);
        // A steady way down.
        let falling: Vec<usize> = (0..60).map(|i| 220 - 3 * i).collect();
        assert_eq!(ends(&falling), None);
        // Nothing at all.
        assert_eq!(ends(&[5; 60]), Some(41));
    }
}
