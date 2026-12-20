//! Searches of one net: requests, windows and tree growth.

use sigil_core::NetId;

use super::{
    Router, SCALE,
    congestion::Congestion,
    geometry::backtrace,
    nets::{Found, NetState},
    options::RouteResult,
};
use crate::{
    CellDelta, CellIdx, DistanceField, GridProblem, RouteError, RoutingGrid, WaveRequest,
    WavefrontSolver, WindowProblem, next_grid_epoch, solver::INF,
};

/// Inclusive cell box `(x0, y0, x1, y1)`.
pub(super) type Win = crate::solver::CellBox;

/// Margin (cells) of the window in which a pad looks for its plane.
const PLANE_MARGIN: u32 = 40;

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
    pub(super) found: Result<Found, RouteError>,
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
        cong: &mut Congestion,
        net: &NetState,
        search: Search,
    ) -> Spec {
        let mut out = RouteResult::default();
        cong.lift(grid, net);
        let found = self.route_net(grid, cong, net, search, &mut out).await;
        cong.put_back(grid, net);
        Spec { found, out }
    }

    /// Connect what can be connected: terminals without a way to the others are left out
    /// and counted in [`Found::open`].
    async fn route_net(
        &mut self,
        grid: &RoutingGrid,
        cong: &Congestion,
        net: &NetState,
        search: Search,
        out: &mut RouteResult,
    ) -> Result<Found, RouteError> {
        if net.planes > 0 {
            return self.route_to_planes(grid, cong, net, search, out).await;
        }
        let (net, terminals) = (net.id, &net.terminals[..]);
        let Search {
            via_cost,
            margin,
            pathfinder,
        } = search;
        if self.solver.batched() {
            return self
                .route_net_batched(grid, cong, net, terminals, search, out)
                .await;
        }
        if pathfinder && self.options.connections {
            // Every connection against the same snapshot: they are independent searches.
            let (mut paths, mut open) = (Vec::new(), 0);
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
                    open += 1;
                } else {
                    paths.push(backtrace(grid, &req, &field, target));
                }
                self.solver.recycle(field);
            }
            return Ok(Found { paths, open });
        }

        let mut tree: Vec<CellIdx> = terminals[0].clone();
        let mut remaining: Vec<&Vec<CellIdx>> = terminals[1..].iter().collect();
        let (mut paths, mut open) = (Vec::new(), 0);
        // The last search and what was added to the tree since, to go on from there.
        let mut last: Option<(DistanceField, Vec<CellIdx>)> = None;

        while !remaining.is_empty() {
            let req = self.wave_request(grid, net, &tree, &remaining, via_cost, margin);
            let (req, field) = match last.take() {
                Some((field, added)) => {
                    let field = self.solver.solve_more(grid, &req, field, &added).await?;
                    count(grid, &req, pathfinder, out);
                    (req, field)
                }
                None => self.search(grid, req, pathfinder, out).await?,
            };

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
                // This piece of the net is complete; go on with another one.
                self.solver.recycle(field);
                tree.clone_from(remaining.swap_remove(0));
                open += 1;
                continue;
            }
            let path = backtrace(grid, &req, &field, target);
            let old = tree.len();
            tree.extend(path.iter().copied());
            tree.extend(remaining[k].iter().copied());
            // A window moves with the tree, and a batching solver has its own searches.
            if margin.is_none() && !self.solver.batched() {
                last = Some((field, tree[old..].to_vec()));
            } else {
                self.solver.recycle(field);
            }
            remaining.swap_remove(k);
            paths.push(path);
        }
        if let Some((field, _)) = last {
            self.solver.recycle(field);
        }
        Ok(Found { paths, open })
    }

    /// Single-net search path for a batching solver (`solve_grid_paths`), reusing the
    /// slot's materialized `(cost, via_penalty)` across consecutive tree-growth steps.
    async fn route_net_batched(
        &mut self,
        grid: &RoutingGrid,
        cong: &Congestion,
        net: NetId,
        terminals: &[Vec<CellIdx>],
        search: Search,
        out: &mut RouteResult,
    ) -> Result<Found, RouteError> {
        let Search {
            via_cost,
            margin,
            pathfinder,
        } = search;
        let epoch = next_grid_epoch();
        let deltas = if cong.is_recording_delta() {
            cong.current_deltas(grid)
        } else {
            Vec::new()
        };
        let mut prev_win: Option<Option<Win>> = None;

        if pathfinder && self.options.connections {
            let (mut paths, mut open) = (Vec::new(), 0);
            for (a, b) in spanning_tree(grid, terminals) {
                let mut req = self.connection_request(
                    grid,
                    net,
                    &terminals[a],
                    &terminals[b],
                    via_cost,
                    margin,
                );
                if req.targets.is_empty() {
                    continue;
                }
                let reuse = prev_win == Some(req.window);
                let mut ans = self
                    .solve_grid_one(grid, cong, epoch, &deltas, reuse, &req, pathfinder, out)
                    .await?;
                prev_win = Some(req.window);
                if req.window.is_some() && ans.is_none() {
                    req.window = None;
                    let reuse = prev_win == Some(None);
                    ans = self
                        .solve_grid_one(grid, cong, epoch, &deltas, reuse, &req, pathfinder, out)
                        .await?;
                    prev_win = Some(None);
                    out.window_fallbacks += 1;
                }
                match ans {
                    Some((_, path)) => paths.push(path),
                    None => open += 1,
                }
            }
            return Ok(Found { paths, open });
        }

        let mut tree: Vec<CellIdx> = terminals[0].clone();
        let mut remaining: Vec<&Vec<CellIdx>> = terminals[1..].iter().collect();
        let (mut paths, mut open) = (Vec::new(), 0);

        while !remaining.is_empty() {
            let mut req = self.wave_request(grid, net, &tree, &remaining, via_cost, margin);
            if req.targets.is_empty() {
                count(grid, &req, pathfinder, out);
                break;
            }
            let reuse = prev_win == Some(req.window);
            let mut ans = self
                .solve_grid_one(grid, cong, epoch, &deltas, reuse, &req, pathfinder, out)
                .await?;
            prev_win = Some(req.window);
            if req.window.is_some() && ans.is_none() {
                req.window = None;
                let reuse = prev_win == Some(None);
                ans = self
                    .solve_grid_one(grid, cong, epoch, &deltas, reuse, &req, pathfinder, out)
                    .await?;
                prev_win = Some(None);
                out.window_fallbacks += 1;
            }
            let Some((target, path)) = ans else {
                tree.clone_from(remaining.swap_remove(0));
                prev_win = None;
                open += 1;
                continue;
            };
            let k = remaining
                .iter()
                .position(|cells| cells.contains(&target))
                .expect("winning target came from remaining");
            tree.extend(path.iter().copied());
            tree.extend(remaining[k].iter().copied());
            remaining.swap_remove(k);
            paths.push(path);
        }
        Ok(Found { paths, open })
    }

    /// Connect every terminal of a net with planes to the first one, or to what already is
    /// connected to it. Short local searches: the plane is nearly everywhere.
    async fn route_to_planes(
        &mut self,
        grid: &RoutingGrid,
        cong: &Congestion,
        net: &NetState,
        search: Search,
        out: &mut RouteResult,
    ) -> Result<Found, RouteError> {
        let mut copper: Vec<CellIdx> = Vec::new();
        let (mut paths, mut open) = (Vec::new(), 0);
        if self.solver.batched() {
            let epoch = next_grid_epoch();
            let deltas = if cong.is_recording_delta() {
                cong.current_deltas(grid)
            } else {
                Vec::new()
            };
            let mut prev_win: Option<Option<Win>> = None;
            for k in 1..net.terminals.len() {
                let mut req = self.plane_request(grid, net, k, &copper, search.margin, false);
                let path = loop {
                    let reuse = prev_win == Some(req.window);
                    let ans = self
                        .solve_grid_one(
                            grid,
                            cong,
                            epoch,
                            &deltas,
                            reuse,
                            &req,
                            search.pathfinder,
                            out,
                        )
                        .await?;
                    prev_win = Some(req.window);
                    if let Some((_, path)) = ans {
                        break Some(path);
                    }
                    if req.window.is_none() {
                        break None;
                    }
                    req = self.plane_request(grid, net, k, &copper, search.margin, true);
                    out.window_fallbacks += 1;
                };
                let Some(path) = path else {
                    open += 1;
                    continue;
                };
                copper.extend(path.iter().chain(&net.terminals[k]));
                paths.push(path);
            }
            return Ok(Found { paths, open });
        }
        for k in 1..net.terminals.len() {
            let mut req = self.plane_request(grid, net, k, &copper, search.margin, false);
            let path = loop {
                let field = self.search_once(grid, &req, search.pathfinder, out).await?;
                let best = req
                    .targets
                    .iter()
                    .copied()
                    .min_by_key(|&c| (field.dist[c as usize], c))
                    .filter(|&c| field.dist[c as usize] != INF);
                let path = best.map(|target| backtrace(grid, &req, &field, target));
                self.solver.recycle(field);
                if path.is_some() || req.window.is_none() {
                    break path;
                }
                req = self.plane_request(grid, net, k, &copper, search.margin, true);
                out.window_fallbacks += 1;
            };
            let Some(path) = path else {
                open += 1;
                continue;
            };
            copper.extend(path.iter().chain(&net.terminals[k]));
            paths.push(path);
        }
        Ok(Found { paths, open })
    }

    /// Search from terminal `k` of a net with planes to the nearest point of the first
    /// plane terminal or of `copper` (what is connected to it so far), in a window around
    /// the terminal; `everywhere` = on the whole grid, for when that found nothing.
    pub(super) fn plane_request(
        &self,
        grid: &RoutingGrid,
        net: &NetState,
        k: usize,
        copper: &[CellIdx],
        margin: Option<u32>,
        everywhere: bool,
    ) -> WaveRequest {
        let sources = net.terminals[k].clone();
        let margin = margin.unwrap_or(PLANE_MARGIN);
        let mut req = WaveRequest {
            net: net.id.0,
            window: (!everywhere).then(|| window(grid, sources.iter(), margin)),
            sources,
            via_cost: self.options.plane_via_cost * SCALE as u32,
            targets: Vec::new(),
            min_step: SCALE as u32,
        };
        let plane = &net.terminals[0];
        if let Some((x0, y0, x1, y1)) = req.window {
            // Row by row: a plane has as many cells as the board.
            for l in 0..grid.nl {
                for y in y0..=y1 {
                    let (a, b) = (grid.idx(x0, y, l), grid.idx(x1, y, l));
                    let from = plane.partition_point(|&c| c < a);
                    let row = plane[from..].iter().take_while(|&&c| c <= b);
                    req.targets.extend(row);
                }
            }
            let near = copper.iter().filter(|&&c| req.in_window(grid, c));
            let near: Vec<CellIdx> = near.copied().collect();
            req.targets.extend(near);
            if !req.targets.is_empty() {
                return req;
            }
            req.window = None;
        }
        req.targets.extend(plane);
        req.targets.extend(copper);
        req
    }

    /// One goal-directed path search through [`WavefrontSolver::solve_grid_paths`] (used
    /// when `self.solver.batched()` is true, including inside lockstep pushing lanes).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn solve_grid_one(
        &mut self,
        grid: &RoutingGrid,
        cong: &Congestion,
        epoch: u64,
        deltas: &[CellDelta],
        reuse_cost: bool,
        req: &WaveRequest,
        pathfinder: bool,
        out: &mut RouteResult,
    ) -> Result<Option<(CellIdx, Vec<CellIdx>)>, RouteError> {
        let prob = GridProblem {
            slot: 0,
            reuse_cost,
            full_field: false,
            added_from: 0,
            net: req.net,
            via_cost: req.via_cost,
            min_step: req.min_step,
            window: req.window,
            deltas: deltas.to_vec(),
            sources: req.sources.clone(),
            targets: req.targets.clone(),
        };
        let mut res = self
            .solver
            .solve_grid_paths(grid, (cong.owner_epoch, epoch), std::slice::from_ref(&prob))
            .await?;
        count(grid, req, pathfinder, out);
        Ok(res.pop().flatten())
    }

    /// One search and its counters.
    async fn search_once(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        pathfinder: bool,
        out: &mut RouteResult,
    ) -> Result<DistanceField, RouteError> {
        let field = self.solve_one(grid, req).await?;
        count(grid, req, pathfinder, out);
        Ok(field)
    }

    /// One search, repeated on the whole grid if no target is inside the window; counts
    /// it in `out`.
    pub(super) async fn search(
        &mut self,
        grid: &RoutingGrid,
        mut req: WaveRequest,
        pathfinder: bool,
        out: &mut RouteResult,
    ) -> Result<(WaveRequest, DistanceField), RouteError> {
        let mut field = self.search_once(grid, &req, pathfinder, out).await?;
        if req.window.is_some() && req.targets.iter().all(|&t| field.dist[t as usize] == INF) {
            req.window = None;
            let whole = self.search_once(grid, &req, pathfinder, out).await?;
            self.solver.recycle(std::mem::replace(&mut field, whole));
            out.window_fallbacks += 1;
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

/// Count one search in `out`.
fn count(grid: &RoutingGrid, req: &WaveRequest, pathfinder: bool, out: &mut RouteResult) {
    out.expansions += 1;
    if pathfinder {
        out.pf_searches += 1;
        out.pf_window_cells += match req.window {
            Some((x0, y0, x1, y1)) => (x1 - x0 + 1) as u64 * (y1 - y0 + 1) as u64 * grid.nl as u64,
            None => grid.len() as u64,
        };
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
