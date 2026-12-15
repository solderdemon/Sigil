//! Searches of one net: requests, windows and tree growth.

use sigil_core::{Board, NetId};

use super::{
    Router, SCALE, congestion::Congestion, geometry::backtrace, nets::NetState,
    options::RouteResult,
};
use crate::{
    CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver, WindowProblem,
    solver::INF,
};

/// Inclusive cell box `(x0, y0, x1, y1)`.
pub(super) type Win = crate::solver::CellBox;

/// How [`Router::route_net`] searches.
#[derive(Clone, Copy)]
pub(super) struct Search {
    /// Layer-change cost in free cells.
    pub(super) via_cost: u32,
    /// Search-window margin; `None` = whole grid.
    pub(super) margin: Option<u32>,
    /// Counted in the PathFinder window statistics (not the via clean-up).
    pub(super) pathfinder: bool,
}

/// Result of one net's search, not committed yet, and its counters.
pub(super) struct Spec {
    pub(super) paths: Result<Option<Vec<Vec<CellIdx>>>, RouteError>,
    pub(super) out: RouteResult,
}

impl Spec {
    /// Add the search counters to `out`.
    pub(super) fn count_in(&self, out: &mut RouteResult) {
        out.expansions += self.out.expansions;
        out.pf_searches += self.out.pf_searches;
        out.pf_window_cells += self.out.pf_window_cells;
        out.window_fallbacks += self.out.window_fallbacks;
    }
}

impl<S: WavefrontSolver> Router<S> {
    /// Search `net` on the board as it sees it ([`Congestion::lift`]): everyone else's
    /// copper, not its own. Nothing is committed: `grid` and `cong` are as before on
    /// return. The one way every mode but lockstep routes a net.
    pub(super) async fn search_net(
        &mut self,
        grid: &mut RoutingGrid,
        board: &Board,
        cong: &mut Congestion,
        net: &NetState,
        search: Search,
    ) -> Spec {
        let mut out = RouteResult::default();
        cong.lift(grid, board, net);
        let paths = self
            .route_net(grid, net.id, &net.terminals, search, &mut out)
            .await;
        cong.put_back(grid, net);
        Spec { paths, out }
    }

    async fn route_net(
        &mut self,
        grid: &RoutingGrid,
        net: NetId,
        terminals: &[Vec<CellIdx>],
        search: Search,
        out: &mut RouteResult,
    ) -> Result<Option<Vec<Vec<CellIdx>>>, RouteError> {
        let Search {
            via_cost,
            margin,
            pathfinder,
        } = search;
        if pathfinder && self.options.connections {
            // Every connection against the same snapshot: they are independent searches.
            let mut paths = Vec::new();
            for (a, b) in spanning_tree(grid, terminals) {
                let req = self.connection_request(
                    grid,
                    net,
                    &terminals[a],
                    &terminals[b],
                    via_cost,
                    margin,
                );
                let (req, field) = self.search(grid, req, pathfinder, out).await?;
                let Some(&target) = req
                    .targets
                    .iter()
                    .min_by_key(|&&c| (field.dist[c as usize], c))
                else {
                    self.solver.recycle(field);
                    continue;
                };
                if field.dist[target as usize] == INF {
                    self.solver.recycle(field);
                    return Ok(None);
                }
                paths.push(backtrace(grid, &req, &field, target));
                self.solver.recycle(field);
            }
            return Ok(Some(paths));
        }

        let mut tree: Vec<CellIdx> = terminals[0].clone();
        let mut remaining: Vec<&Vec<CellIdx>> = terminals[1..].iter().collect();
        let mut paths = Vec::new();

        while !remaining.is_empty() {
            let req = self.wave_request(grid, net, &tree, &remaining, via_cost, margin);
            let (req, field) = self.search(grid, req, pathfinder, out).await?;

            // Nearest unconnected terminal; ties by cell index (matches the CPU early exit).
            let best = remaining
                .iter()
                .enumerate()
                .flat_map(|(k, cells)| cells.iter().map(move |&c| (k, c)))
                .min_by_key(|&(_, c)| (field.dist[c as usize], c));
            let Some((k, target)) = best else {
                self.solver.recycle(field);
                break;
            };
            if field.dist[target as usize] == INF {
                self.solver.recycle(field);
                return Ok(None);
            }
            let path = backtrace(grid, &req, &field, target);
            self.solver.recycle(field);
            tree.extend(path.iter().copied());
            tree.extend(remaining[k].iter().copied());
            remaining.swap_remove(k);
            paths.push(path);
        }
        Ok(Some(paths))
    }

    /// One search, repeated on the whole grid if no target is inside the window; counts
    /// it in `out`.
    async fn search(
        &mut self,
        grid: &RoutingGrid,
        mut req: WaveRequest,
        pathfinder: bool,
        out: &mut RouteResult,
    ) -> Result<(WaveRequest, DistanceField), RouteError> {
        let cells = |w: Option<Win>| match w {
            Some((x0, y0, x1, y1)) => (x1 - x0 + 1) as u64 * (y1 - y0 + 1) as u64 * grid.nl as u64,
            None => grid.len() as u64,
        };
        let mut field = self.solve_one(grid, &req).await?;
        out.expansions += 1;
        if pathfinder {
            out.pf_searches += 1;
            out.pf_window_cells += cells(req.window);
        }
        if req.window.is_some() && req.targets.iter().all(|&t| field.dist[t as usize] == INF) {
            req.window = None;
            let windowed = std::mem::replace(&mut field, self.solve_one(grid, &req).await?);
            self.solver.recycle(windowed);
            out.expansions += 1;
            out.window_fallbacks += 1;
            if pathfinder {
                out.pf_searches += 1;
                out.pf_window_cells += cells(None);
            }
        }
        Ok((req, field))
    }

    /// One search; a batching solver gets it as a batch of one (its own path, e.g. GPU
    /// sweeps instead of the per-call Bellman-Ford). Same field either way where the
    /// router reads it.
    async fn solve_one(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        if !self.solver.batched() {
            return self.solver.solve(grid, req).await;
        }
        let p = WindowProblem::extract(grid, req);
        let local = self.solver.solve_batch(std::slice::from_ref(&p)).await?;
        let mut dist = vec![INF; grid.len()];
        for (i, &d) in local[0].iter().enumerate() {
            dist[p.global(i as u32) as usize] = d;
        }
        Ok(DistanceField::new(dist))
    }

    /// The next search of a net: from its tree to every unconnected terminal, in its
    /// window (see [`RouteOptions::window_margin`]).
    pub(super) fn wave_request(
        &self,
        grid: &RoutingGrid,
        net: NetId,
        tree: &[CellIdx],
        remaining: &[&Vec<CellIdx>],
        via_cost: u32,
        margin: Option<u32>,
    ) -> WaveRequest {
        let targets: Vec<CellIdx> = remaining.iter().flat_map(|t| t.iter().copied()).collect();
        WaveRequest {
            net: net.0,
            window: margin.map(|m| {
                if self.options.connection_window {
                    connection_window(grid, tree, remaining, m)
                } else {
                    window(grid, tree.iter().chain(&targets), m)
                }
            }),
            sources: tree.to_vec(),
            via_cost: via_cost * SCALE as u32,
            targets,
            // `Congestion::update`: every passable cost is >= SCALE.
            min_step: SCALE as u32,
        }
    }

    /// Search of one connection (see [`RouteOptions::connections`]): from terminal `from`
    /// to terminal `to`, windowed around both.
    pub(super) fn connection_request(
        &self,
        grid: &RoutingGrid,
        net: NetId,
        from: &[CellIdx],
        to: &[CellIdx],
        via_cost: u32,
        margin: Option<u32>,
    ) -> WaveRequest {
        WaveRequest {
            net: net.0,
            window: margin.map(|m| window(grid, from.iter().chain(to), m)),
            sources: from.to_vec(),
            via_cost: via_cost * SCALE as u32,
            targets: to.to_vec(),
            min_step: SCALE as u32,
        }
    }
}

/// Window of the next connection (see [`RouteOptions::connection_window`]): the box
/// around the remaining terminal nearest to the tree and its nearest tree cell, grown by
/// `margin`. Ties go to the earlier terminal / tree cell.
fn connection_window(
    grid: &RoutingGrid,
    tree: &[CellIdx],
    remaining: &[&Vec<CellIdx>],
    margin: u32,
) -> Win {
    let xy = |c: CellIdx| {
        let (x, y, _) = grid.coords(c);
        (x, y)
    };
    let mut pts: Vec<(u32, u32)> = tree.iter().map(|&c| xy(c)).collect();
    pts.sort_unstable();
    pts.dedup();
    let mut best: Option<(u32, usize, CellIdx)> = None;
    for (k, cells) in remaining.iter().enumerate() {
        for &c in cells.iter() {
            let (x, y) = xy(c);
            for &(tx, ty) in &pts {
                let d = x.abs_diff(tx) + y.abs_diff(ty);
                if best.is_none_or(|(bd, _, _)| d < bd) {
                    best = Some((d, k, grid.idx(tx, ty, 0)));
                }
            }
        }
    }
    match best {
        Some((_, k, t)) => window(grid, remaining[k].iter().chain([&t]), margin),
        None => window(grid, tree.iter(), margin),
    }
}

/// Connections of a net (see [`RouteOptions::connections`]): edges `(from, to)` of a
/// minimum spanning tree over its terminals (Prim from terminal 0; distance = Manhattan
/// between the terminals' first cells, ignoring layers; ties to the lower index).
pub(super) fn spanning_tree(grid: &RoutingGrid, terminals: &[Vec<CellIdx>]) -> Vec<(usize, usize)> {
    let xy: Vec<(u32, u32)> = terminals
        .iter()
        .map(|t| {
            let (x, y, _) = grid.coords(t[0]);
            (x, y)
        })
        .collect();
    let dist = |a: usize, b: usize| xy[a].0.abs_diff(xy[b].0) + xy[a].1.abs_diff(xy[b].1);
    let n = terminals.len();
    let mut in_tree = vec![false; n];
    // Nearest tree terminal of every terminal outside the tree: (distance, tree terminal).
    let mut near: Vec<(u32, usize)> = (0..n).map(|k| (dist(0, k), 0)).collect();
    in_tree[0] = true;
    let mut edges = Vec::with_capacity(n.saturating_sub(1));
    for _ in 1..n {
        let Some(k) = (0..n)
            .filter(|&k| !in_tree[k])
            .min_by_key(|&k| (near[k].0, k))
        else {
            break;
        };
        in_tree[k] = true;
        edges.push((near[k].1, k));
        for o in (0..n).filter(|&o| !in_tree[o]) {
            if dist(k, o) < near[o].0 {
                near[o] = (dist(k, o), k);
            }
        }
    }
    edges
}

/// Bounding box of `cells`, grown by `margin` cells and clamped to the grid.
fn window<'a>(grid: &RoutingGrid, cells: impl Iterator<Item = &'a CellIdx>, margin: u32) -> Win {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for &c in cells {
        let (x, y, _) = grid.coords(c);
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    (
        x0.saturating_sub(margin),
        y0.saturating_sub(margin),
        x1.saturating_add(margin).min(grid.nx - 1),
        y1.saturating_add(margin).min(grid.ny - 1),
    )
}
