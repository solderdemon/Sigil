//! What to do when the negotiation ends with conflicts: give up single connections, not
//! whole nets, and then look for another way for them past everything that stays.

use std::collections::{HashMap, HashSet};

use sigil_core::Board;
use tracing::info;

use super::{
    At, Router,
    congestion::Congestion,
    geometry::footprints,
    missing,
    nets::{Found, NetState, install},
    options::RouteResult,
    search::Search,
    shove::{Goal, Move, loose_ends, pieces},
    workers::Worker,
};
use crate::{CellIdx, RouteError, RoutingGrid, Stage, WavefrontSolver};

/// Rounds over the nets that lost connections; stops earlier when a round gains nothing.
const ROUNDS: usize = 4;

/// Tries of [`Router::join_open`]: what the copper of other nets costs, and half the size (in
/// cells) of the square around the loose end that is cleared before (`None` = nothing is).
const TRIES: [(f32, Option<u32>); 6] = [
    (50.0, None),
    (50.0, Some(8)),
    (15.0, None),
    (30.0, Some(16)),
    (15.0, Some(8)),
    (15.0, Some(30)),
];

/// Centre-line and via cells of all nets, counted once per net: to find someone else's
/// line (via) inside our track (via) footprint.
pub(super) struct Lines {
    line: Vec<u16>,
    via: Vec<u16>,
}

impl Lines {
    pub(super) fn new(grid: &RoutingGrid, nets: &[NetState]) -> Self {
        let mut lines = Self {
            line: vec![0; grid.len()],
            via: vec![0; grid.len()],
        };
        for net in nets {
            lines.add(net, 1);
        }
        lines
    }

    pub(super) fn add(&mut self, net: &NetState, delta: i32) {
        let mut cells: Vec<CellIdx> = net.paths.iter().flatten().copied().collect();
        cells.sort_unstable();
        cells.dedup();
        for c in cells {
            let n = &mut self.line[c as usize];
            *n = (*n as i32 + delta) as u16;
        }
        // Deduplicated already.
        for &c in &net.vias {
            let n = &mut self.via[c as usize];
            *n = (*n as i32 + delta) as u16;
        }
    }

    /// Do `paths` with these footprints keep clear of everything in `self` and `cong`?
    pub(super) fn clear<'a>(
        &self,
        cong: &Congestion,
        mut paths: impl Iterator<Item = &'a CellIdx>,
        (fp, vfp, vias): (&[CellIdx], &[CellIdx], &[CellIdx]),
    ) -> bool {
        paths.all(|&c| cong.occ[c as usize] == 0)
            && vias.iter().all(|&c| cong.vocc[c as usize] == 0)
            && fp.iter().all(|&c| self.line[c as usize] == 0)
            && vfp.iter().all(|&c| self.via[c as usize] == 0)
    }
}

/// One path of a net in conflict.
struct Item {
    net: usize,
    path: usize,
    len: usize,
    /// Items of other nets that cannot stay together with this one.
    against: HashSet<usize>,
}

impl<S: WavefrontSolver> Router<S> {
    /// Make the routing conflict-free: take out as few connections as possible, then try
    /// to route their nets again with everybody else's copper as walls.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn salvage(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        conflicted: &[bool],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<(), RouteError> {
        out.conflicts = 0;
        if !conflicted.contains(&true) {
            return Ok(());
        }
        // (net, connections that are missing for another reason than a conflict)
        let mut lost: Vec<(usize, usize)> = Vec::new();
        for (k, drop) in give_up(grid, board, nets, conflicted) {
            let reachable_open = nets[k].open;
            let kept = prune(&nets[k], |i| !drop.contains(&i));
            install(grid, board, cong, &mut nets[k], Some(kept));
            lost.push((k, reachable_open));
        }
        let lacking = |nets: &[NetState], lost: &[(usize, usize)]| -> usize {
            lost.iter().map(|&(k, open)| nets[k].open - open).sum()
        };
        let given_up = lacking(nets, &lost);

        cong.hard = true;
        cong.refresh_all(grid);
        let mut lines = Lines::new(grid, nets);
        let search = Search {
            via_cost: self.options.via_cost,
            margin: None,
            pathfinder: false,
        };
        let at = |pass, done, total| At {
            stage: Stage::Salvage,
            pass,
            done,
            total,
            conflicts: 0,
        };
        for round in 0..ROUNDS {
            let mut gained = false;
            lost.sort_by_key(|&(k, _)| (nets[k].open, k));
            for (i, &(k, open)) in lost.iter().enumerate() {
                if nets[k].open <= open {
                    continue;
                }
                if self.halt(grid, nets, at(round as u32, i, lost.len())) {
                    break;
                }
                let spec = self.search_net(grid, cong, &nets[k], search).await;
                spec.count_in(out);
                let found = spec.found?;
                let old = Found {
                    paths: nets[k].paths.clone(),
                    open: nets[k].open,
                };
                lines.add(&nets[k], -1);
                install(grid, board, cong, &mut nets[k], None);
                // The walls only know which cells are too close for a net of default
                // width: check each path with the room it needs itself.
                let net = &nets[k];
                let candidate = NetState {
                    paths: found.paths,
                    open: found.open,
                    ..net.clone()
                };
                let found = prune(&candidate, |i| {
                    let path = &candidate.paths[i..=i];
                    let (fp, vfp, vias) = footprints(grid, board, net, path);
                    lines.clear(cong, path[0].iter(), (&fp, &vfp, &vias))
                });
                let better = found.open < old.open;
                gained |= better;
                let keep = if better { found } else { old };
                install(grid, board, cong, &mut nets[k], Some(keep));
                lines.add(&nets[k], 1);
            }
            if !gained || self.stopped {
                break;
            }
        }
        cong.hard = false;
        cong.refresh_all(grid);
        let around = lacking(nets, &lost);
        let goal = Goal {
            search_via: self.options.via_cost,
            via_value: self.options.via_cost as f64,
            present: 50.0,
            // More than in the clean-up: there are few of these moves, and they count more.
            max_searches: 100,
            max_nets: 30,
            slack: 0.0,
            max_missing: None,
        };
        for pass in 0..self.options.push_passes {
            let mut moves = Vec::new();
            for &(k, _) in lost.iter().filter(|&&(k, open)| nets[k].open > open) {
                let ends = loose_ends(&nets[k]);
                moves.extend(ends.into_iter().map(|c| Move::Join(k, c)));
            }
            let taken = self
                .push_all(
                    grid,
                    board,
                    nets,
                    cong,
                    workers,
                    moves,
                    goal,
                    (Stage::Salvage, ROUNDS as u32 + pass),
                    out,
                )
                .await?;
            if taken == 0 {
                break;
            }
        }
        let left = lacking(nets, &lost);
        out.conflicts = lost
            .iter()
            .filter(|&&(k, open)| nets[k].open > open)
            .count();
        info!(
            nets = lost.len(),
            connections = given_up,
            rerouted = given_up - around,
            pushed = around - left,
            "conflicts salvaged"
        );
        Ok(())
    }

    /// Try the connections that are still open once more, on the routing as the clean-up left
    /// it: with fewer vias and shorter tracks there is more room than when they were given up.
    /// Returns whether any was joined.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn join_open(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        nets: &mut [NetState],
        cong: &mut Congestion,
        workers: &mut [Worker],
        out: &mut RouteResult,
    ) -> Result<bool, RouteError> {
        let open = |nets: &[NetState]| nets.iter().map(NetState::missing).sum::<usize>();
        let before = open(nets);
        if before == 0 || self.options.push_passes == 0 {
            return Ok(false);
        }
        let planes = nets.iter().any(|n| n.planes > 0);
        // Since the last one that was joined.
        let mut failed = 0;
        for pass in 0.. {
            if failed == TRIES.len() || open(nets) == 0 || self.stopped {
                break;
            }
            let (present, radius) = TRIES[pass % TRIES.len()];
            let goal = Goal {
                search_via: self.options.via_cost,
                via_value: self.options.via_cost as f64,
                present,
                max_searches: 300,
                max_nets: 60,
                slack: 0.0,
                max_missing: planes.then(|| missing(grid, board, nets).connections),
            };
            let mut moves = Vec::new();
            for (k, net) in nets.iter().enumerate().filter(|(_, n)| n.missing() > 0) {
                moves.extend(loose_ends(net).into_iter().map(|c| match radius {
                    Some(r) => Move::Open(k, c, r),
                    None => Move::Join(k, c),
                }));
            }
            let at = (Stage::Pushing, self.options.push_passes + pass as u32);
            let taken = self
                .push_all(grid, board, nets, cong, workers, moves, goal, at, out)
                .await?;
            failed = if taken > 0 { 0 } else { failed + 1 };
        }
        let now = open(nets);
        info!(before, now, "open connections tried again");
        Ok(now < before)
    }
}

/// The paths of `net` that `keep` says, without those that then end in the open (on a path
/// that is gone).
pub(super) fn prune(net: &NetState, keep: impl Fn(usize) -> bool) -> Found {
    let mut copper: HashSet<CellIdx> = net.terminals.iter().flatten().copied().collect();
    let mut found = Found {
        paths: Vec::new(),
        open: net.open,
    };
    for (i, path) in net.paths.iter().enumerate() {
        // A path only ever ends on earlier ones.
        let held = [path.first(), path.last()]
            .into_iter()
            .flatten()
            .all(|c| copper.contains(c));
        if held && keep(i) {
            copper.extend(path);
            found.paths.push(path.clone());
        } else {
            found.open += 1;
        }
    }
    if found.paths.len() < net.paths.len() {
        // Pads can touch each other: between them a path joins what is one piece without it.
        let rest = NetState {
            paths: found.paths.clone(),
            ..net.clone()
        };
        found.open = found.open.min(pieces(&rest).len().saturating_sub(1));
    }
    found
}

/// Paths to take out so that no conflict is left, per net: always the one with the most
/// opponents, of those the shortest (easiest to place again).
fn give_up(
    grid: &RoutingGrid,
    board: &Board,
    nets: &[NetState],
    conflicted: &[bool],
) -> Vec<(usize, HashSet<usize>)> {
    let mut items: Vec<Item> = Vec::new();
    let mut prints = Vec::new();
    // Items whose centre line (0) or via (1) is in a cell.
    let mut at: [HashMap<CellIdx, Vec<usize>>; 2] = Default::default();
    for (k, net) in nets.iter().enumerate().filter(|&(k, _)| conflicted[k]) {
        for (i, path) in net.paths.iter().enumerate() {
            let (fp, vfp, vias) = footprints(grid, board, net, &net.paths[i..=i]);
            for &c in path {
                at[0].entry(c).or_default().push(items.len());
            }
            for &c in &vias {
                at[1].entry(c).or_default().push(items.len());
            }
            prints.push([fp, vfp]);
            items.push(Item {
                net: k,
                path: i,
                len: path.len(),
                against: HashSet::new(),
            });
        }
    }
    for (a, prints) in prints.iter().enumerate() {
        for (cells, at) in prints.iter().zip(&at) {
            for &b in cells.iter().filter_map(|c| at.get(c)).flatten() {
                if items[a].net != items[b].net {
                    items[a].against.insert(b);
                    items[b].against.insert(a);
                }
            }
        }
    }
    let mut drop: HashMap<usize, HashSet<usize>> = HashMap::new();
    while let Some(worst) = (0..items.len())
        .filter(|&i| !items[i].against.is_empty())
        .max_by_key(|&i| (items[i].against.len(), std::cmp::Reverse((items[i].len, i))))
    {
        for b in std::mem::take(&mut items[worst].against) {
            items[b].against.remove(&worst);
        }
        let item = &items[worst];
        drop.entry(item.net).or_default().insert(item.path);
    }
    let mut drop: Vec<_> = drop.into_iter().collect();
    drop.sort_unstable_by_key(|d| d.0);
    drop
}
