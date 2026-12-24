//! Reference solver: Dijkstra (A* when the request allows) with a radix heap.
//! Single-threaded, exact, easy to trust.

use crate::{
    CellIdx, DistanceField, RouteError, RoutingGrid, WaveRequest, WavefrontSolver,
    parallel::SyncSolver,
    solver::{
        INF, NO_DIR, Step, diag_cost, dir_slot, dir_states, neighbours, neighbours_at, step_cost,
        step_cost_at, step_dir, turn_cost,
    },
};

/// What is left of a search when it stops (see `CpuSolver::expand`).
#[derive(Debug, Clone)]
pub(crate) struct Resume {
    heur: Heuristic,
    /// Per cell the index in `Heuristic::boxes` of the nearest one, [`INF`] = not looked
    /// for yet; empty when the search is cheap.
    nearest: Vec<u32>,
    /// Open cells with g: key f = g + h. The radix heap takes no key below the
    /// last one popped, but new sources start at 0 again: those go to `near`.
    near: RadixHeap<(CellIdx, u32)>,
    far: RadixHeap<(CellIdx, u32)>,
}

/// With more boxes of targets than this the nearest one to a cell is remembered.
const FEW_BOXES: usize = 16;

impl Resume {
    #[inline]
    fn h(&mut self, i: CellIdx, at: (u32, u32, u32)) -> u32 {
        if self.nearest.is_empty() || self.heur.left.len() <= FEW_BOXES {
            return self.heur.h_at(at);
        }
        let near = &mut self.nearest[i as usize];
        if *near == INF || !self.heur.alive[*near as usize] {
            *near = self.heur.nearest(at);
        }
        self.heur.to_box(at, *near as usize)
    }

    #[inline]
    fn push(&mut self, key: u32, i: CellIdx, g: u32) {
        if key >= self.far.last {
            self.far.push(key, (i, g));
        } else {
            self.near.push(key, (i, g));
        }
    }

    /// The open cell with the lowest key, if that is at most `max`.
    #[inline]
    fn pop(&mut self, max: u32) -> Option<(u32, (CellIdx, u32))> {
        let heap = match self.near.min_key() {
            None => &mut self.far,
            Some(n) if self.far.min_key().is_none_or(|f| n < f) => &mut self.near,
            Some(_) => &mut self.far,
        };
        if heap.min_key()? > max {
            return None;
        }
        heap.pop()
    }
}

#[derive(Debug, Default, Clone)]
pub struct CpuSolver {
    /// Distance arrays given back by the router ([`WavefrontSolver::recycle`]), all
    /// [`INF`]: a grid-sized fill per search (8 MB on m68k, ~9 500 searches) cost more
    /// memory bandwidth than the search itself, and parallel attempts fought over it.
    pool: Vec<Vec<u32>>,
    /// Target flags, all `false` between searches.
    is_target: Vec<bool>,
}

/// Admissible, consistent A* heuristic: a lower bound of the cost to the nearest target —
/// exact per target when there are few distinct positions, else to the bounding boxes of those
/// that are close together. Per target or box it is the sum of
///
/// * `min_step` × Manhattan distance (in cells). With 45° steps the octile distance,
///   `unit · (max − min) + diag_cost(unit) · min` of `(dx, dy)`: every diagonal step costs at
///   least `diag_cost(min_step)`;
/// * the layer changes to get to a layer with a target, one for every layer on the way, and
///   the steps against the preferred direction, or the layer changes to avoid them if those
///   are cheaper ([`Detour`]; with 45° steps only the changes).
///
/// On an empty grid this is the cost itself. No step lowers a part by more than its share of
/// what the step costs, so each sum is consistent, and a minimum of such functions is, too. It
/// is zero on every target.
#[derive(Debug, Clone)]
struct Heuristic {
    unit: u32,
    /// Lower bound of a 45° step; `0` = no diagonal steps (Manhattan).
    diag: u32,
    nx: u32,
    plane: u32,
    /// The targets by tiles of `tile` × `tile` cells, sorted by tile.
    tile: u32,
    tiles: Vec<(u32, u32)>,
    boxes: Vec<TargetBox>,
    /// All of `boxes`.
    all: Lanes,
    /// Which of them have targets left ([`Heuristic::narrow`]), and those alone.
    alive: Vec<bool>,
    left: Lanes,
}

/// The ways from one layer to the others that pass layers with the same least extra costs: steps
/// along x are made on the layer where they are cheapest, and steps along y, too.
#[derive(Debug, Clone)]
pub(crate) struct Detour {
    /// Extra cost of a step along x and along y.
    pub(crate) extra: (u32, u32),
    /// What the layer changes cost, by the layer of the target; [`NO_WAY`] = not like this.
    pub(crate) vias: Vec<u32>,
}

impl Detour {
    /// All ways from `layer` that are not worse than another one for every target. `extra`: per
    /// layer, of a step along x and along y; `via`: of a step to the next layer.
    pub(crate) fn all(layer: usize, extra: &[(u32, u32)], via: u32) -> Vec<Self> {
        let n = extra.len();
        let mut out: Vec<Self> = Vec::new();
        // The layers from `a` to `b`, which are all passed.
        for (a, b) in (0..=layer).flat_map(|a| (layer..n).map(move |b| (a, b))) {
            let seen = &extra[a..=b];
            let least = |f: fn(&(u32, u32)) -> u32| seen.iter().map(f).min().unwrap_or(0);
            let extra = (least(|e| e.0), least(|e| e.1));
            let k = out.iter().position(|d| d.extra == extra);
            let k = k.unwrap_or_else(|| {
                let vias = vec![NO_WAY; n];
                out.push(Self { extra, vias });
                out.len() - 1
            });
            for (t, cost) in out[k].vias.iter_mut().enumerate().take(b + 1).skip(a) {
                // First to one end, then to the other one, then back to the target.
                let steps = (b - a) + ((layer - a) + (b - t)).min((b - layer) + (t - a));
                *cost = (*cost).min(steps as u32 * via);
            }
        }
        let worse = |d: &Self, o: &Self| {
            o.extra != d.extra
                && o.extra.0 <= d.extra.0
                && o.extra.1 <= d.extra.1
                && o.vias.iter().zip(&d.vias).all(|(o, d)| o <= d)
        };
        let keep: Vec<bool> = (out.iter())
            .map(|d| !out.iter().any(|o| worse(d, o)))
            .collect();
        let mut keep = keep.into_iter();
        out.retain(|_| keep.next() == Some(true));
        // The way without extra costs last, where `Heuristic::to_left` expects it.
        out.sort_by_key(|d| d.extra == (0, 0));
        out
    }

    /// The layer changes to the nearest of `layers` (one bit each).
    pub(crate) fn vias_to(&self, layers: u32) -> u32 {
        let on = |t: &usize| layers >> t & 1 == 1;
        let vias = (0..self.vias.len()).filter(on).map(|t| self.vias[t]);
        vias.min().unwrap_or(NO_WAY)
    }
}

/// Bounding box of targets on `layers` (one bit each).
#[derive(Debug, Clone, Copy)]
struct TargetBox {
    x: (u32, u32),
    y: (u32, u32),
    layers: u32,
}

/// A [`Detour`] for many boxes: its extra costs, and per box the layer changes.
type Way = ((u32, u32), Vec<u32>);

/// Boxes field by field, so that the distance to all of them is computed with SIMD: most of the
/// time of a search goes there.
#[derive(Debug, Clone, Default)]
struct Lanes {
    /// Index in `Heuristic::boxes`.
    index: Vec<u32>,
    x0: Vec<u32>,
    x1: Vec<u32>,
    y0: Vec<u32>,
    y1: Vec<u32>,
    /// Per layer the ways from there.
    ways: Vec<Vec<Way>>,
}

impl Lanes {
    fn new(boxes: &[TargetBox], detours: &[Vec<Detour>]) -> Self {
        let field = |f: &dyn Fn(TargetBox) -> u32| boxes.iter().map(|&b| f(b)).collect();
        Self {
            x0: field(&|b| b.x.0),
            x1: field(&|b| b.x.1),
            y0: field(&|b| b.y.0),
            y1: field(&|b| b.y.1),
            ways: (detours.iter())
                .map(|ways| {
                    let lane = |d: &Detour| (d.extra, field(&|b| d.vias_to(b.layers)));
                    ways.iter().map(lane).collect()
                })
                .collect(),
            index: (0..boxes.len() as u32).collect(),
        }
    }

    /// The boxes that are `alive`; `self` has all of them.
    fn only(&self, alive: &[bool]) -> Self {
        let pick = |from: &[u32]| -> Vec<u32> {
            let kept = from.iter().zip(alive).filter(|(_, a)| **a);
            kept.map(|(&v, _)| v).collect()
        };
        Self {
            index: pick(&self.index),
            x0: pick(&self.x0),
            x1: pick(&self.x1),
            y0: pick(&self.y0),
            y1: pick(&self.y1),
            ways: (self.ways.iter())
                .map(|ways| ways.iter().map(|(e, vias)| (*e, pick(vias))).collect())
                .collect(),
        }
    }

    fn len(&self) -> usize {
        self.index.len()
    }
}

/// Up to this many boxes the tiles are as small as possible. The tracks of a net are mostly
/// straight, and the box of a straight piece is exact.
const MAX_BOXES: usize = 64;

/// Caps of the layer-change and direction costs in the heuristic: no overflow on any grid.
const MAX_VIA: u32 = 1 << 22;
const MAX_EXTRA: u32 = 1 << 10;
/// The same for a layer closed to tracks: more than the layer changes to another one. Less on
/// grids so large that [`MAX_CLOSED`] for all steps together would be passed.
const CLOSED: u32 = 1 << 15;
const MAX_CLOSED: u32 = 1 << 30;
/// In [`Detour::vias`]: more than any way costs.
const NO_WAY: u32 = 1 << 30;

impl Heuristic {
    fn new(grid: &RoutingGrid, req: &WaveRequest) -> Self {
        let mut cells: Vec<(u32, u32, u32)> = req.targets.iter().map(|&t| grid.coords(t)).collect();
        cells.sort_unstable();
        let positions = cells.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)).count();
        let mut tile = if positions <= FEW_BOXES { 1 } else { 8 };
        let (tiles, boxes) = loop {
            let mut by_tile: Vec<_> = cells
                .iter()
                .map(|&c| ((c.0 / tile, c.1 / tile), c))
                .collect();
            by_tile.sort_unstable();
            let groups = by_tile.chunk_by(|a, b| a.0 == b.0);
            let (tiles, boxes): (Vec<_>, Vec<_>) = groups
                .map(|group| {
                    let (_, (x, y, _)) = group[0];
                    let mut b = TargetBox {
                        x: (x, x),
                        y: (y, y),
                        layers: 0,
                    };
                    for &(_, (x, y, l)) in group {
                        b.x = (b.x.0.min(x), b.x.1.max(x));
                        b.y = (b.y.0.min(y), b.y.1.max(y));
                        b.layers |= 1 << l.min(31);
                    }
                    (group[0].0, b)
                })
                .unzip();
            if boxes.len() <= MAX_BOXES {
                break (tiles, boxes);
            }
            tile *= 2;
        };
        let unit = if req.targets.is_empty() {
            0
        } else {
            req.min_step
        };
        let extra = |k: usize| {
            let cost = grid.dir_extra.get(k).copied().unwrap_or(0);
            // Layers from 31 on share a bit in the boxes.
            if unit == 0 || grid.diagonal || grid.nl > 31 {
                0
            } else if cost == u32::MAX {
                CLOSED.min(MAX_CLOSED / (grid.nx + grid.ny))
            } else {
                cost.min(MAX_EXTRA)
            }
        };
        let via = if unit > 0 {
            req.via_cost.saturating_add(unit).min(MAX_VIA)
        } else {
            0
        };
        let extra: Vec<(u32, u32)> = (0..grid.nl.min(32) as usize)
            .map(|l| (extra(2 * l), extra(2 * l + 1)))
            .collect();
        let detours: Vec<_> = (0..grid.nl as usize)
            .map(|l| Detour::all(l.min(31), &extra, via))
            .collect();
        let alive = vec![true; boxes.len()];
        let all = Lanes::new(&boxes, &detours);
        Self {
            unit,
            diag: if grid.diagonal && unit > 0 {
                diag_cost(unit)
            } else {
                0
            },
            nx: grid.nx,
            plane: grid.nx * grid.ny,
            tile,
            tiles,
            left: all.clone(),
            all,
            alive,
            boxes,
        }
    }

    /// Only the targets of `req` are left. The heuristic can only grow by this.
    fn narrow(&mut self, grid: &RoutingGrid, req: &WaveRequest) {
        self.alive.fill(false);
        for &t in &req.targets {
            let (x, y, _) = grid.coords(t);
            if let Ok(k) = self.tiles.binary_search(&(x / self.tile, y / self.tile)) {
                self.alive[k] = true;
            }
        }
        self.left = self.all.only(&self.alive);
    }

    #[inline]
    fn coords(&self, i: u32) -> (u32, u32, u32) {
        let r = i % self.plane;
        (r % self.nx, r / self.nx, i / self.plane)
    }

    /// Index of a nearest box that is left.
    fn nearest(&self, at: (u32, u32, u32)) -> u32 {
        let mut all = [0; MAX_BOXES];
        let all = &mut all[..self.left.len()];
        self.to_left(at, all);
        let least = all.iter().copied().min().unwrap_or(0);
        let k = all.iter().position(|&h| h == least);
        k.map_or(0, |k| self.left.index[k])
    }

    /// [`Self::to_box`] for every box that is left. Without branches, for SIMD.
    #[inline]
    fn to_left(&self, (x, y, l): (u32, u32, u32), out: &mut [u32]) {
        let n = out.len();
        let b = &self.left;
        let (x0, x1, y0, y1) = (&b.x0[..n], &b.x1[..n], &b.y0[..n], &b.y1[..n]);
        let beside = |v: u32, lo: u32, hi: u32| lo.saturating_sub(v) + v.saturating_sub(hi);
        let at = |k: usize| (beside(x, x0[k], x1[k]), beside(y, y0[k], y1[k]));
        match &b.ways[l as usize][..] {
            // Nearly always: stay here, or change layers against the wrong way.
            [((h, v), vias), ((0, 0), other)] if self.diag == 0 => {
                let (vias, other) = (&vias[..n], &other[..n]);
                for k in 0..n {
                    let (dx, dy) = at(k);
                    let more = (dx * h + dy * v + vias[k]).min(other[k]);
                    out[k] = (dx + dy) * self.unit + more;
                }
            }
            ways => {
                out.fill(u32::MAX);
                for ((h, v), vias) in ways {
                    let vias = &vias[..n];
                    for k in 0..n {
                        let (dx, dy) = at(k);
                        out[k] = out[k].min(self.cost(dx, dy) + dx * h + dy * v + vias[k]);
                    }
                }
            }
        }
    }

    #[inline]
    fn h(&self, i: u32) -> u32 {
        self.h_at(self.coords(i))
    }

    #[inline]
    fn h_at(&self, at: (u32, u32, u32)) -> u32 {
        if self.unit == 0 {
            return 0;
        }
        let mut all = [0; MAX_BOXES];
        let all = &mut all[..self.left.len()];
        self.to_left(at, all);
        all.iter().copied().min().unwrap_or(0)
    }

    /// The distance to `boxes[k]`.
    #[inline]
    fn to_box(&self, (x, y, l): (u32, u32, u32), k: usize) -> u32 {
        let b = self.boxes[k];
        let beside = |v: u32, (lo, hi): (u32, u32)| lo.saturating_sub(v) + v.saturating_sub(hi);
        let (dx, dy) = (beside(x, b.x), beside(y, b.y));
        let ways = self.all.ways[l as usize].iter();
        let more = ways.map(|((h, v), vias)| dx * h + dy * v + vias[k]).min();
        self.cost(dx, dy) + more.unwrap_or(0)
    }

    #[inline]
    fn cost(&self, dx: u32, dy: u32) -> u32 {
        if self.diag == 0 {
            (dx + dy) * self.unit
        } else {
            let (lo, hi) = (dx.min(dy), dx.max(dy));
            (hi - lo) * self.unit + lo * self.diag
        }
    }
}

/// Monotone priority queue for A* with a consistent heuristic (popped keys never
/// decrease): a radix heap (Ahuja, Mehlhorn, Orlin & Tarjan, 1990). Bucket `b` holds keys
/// whose highest bit differing from the last popped key is `b − 1` (bucket 0: equal), so
/// a push is O(1) and each entry moves down at most 32 times. Pop order among equal keys
/// is unspecified — the solvers' results do not depend on it (see the stopping rule).
#[derive(Debug, Clone)]
struct RadixHeap<V> {
    last: u32,
    len: usize,
    buckets: [Vec<(u32, V)>; 33],
}

impl<V: Copy> RadixHeap<V> {
    fn new() -> Self {
        Self {
            last: 0,
            len: 0,
            buckets: std::array::from_fn(|_| Vec::new()),
        }
    }

    #[inline]
    fn bucket(&self, key: u32) -> usize {
        (32 - (key ^ self.last).leading_zeros()) as usize
    }

    #[inline]
    fn push(&mut self, key: u32, val: V) {
        debug_assert!(key >= self.last, "radix heap: key below the last pop");
        let b = self.bucket(key);
        self.buckets[b].push((key, val));
        self.len += 1;
    }

    fn entries(&self) -> impl Iterator<Item = (u32, V)> {
        self.buckets.iter().flatten().copied()
    }

    /// The lowest key; nothing lower may be pushed after this.
    #[inline]
    fn min_key(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        if self.buckets[0].is_empty() {
            // Refill bucket 0 from the first non-empty bucket: its minimum becomes `last`
            // and every entry of it lands in a lower bucket.
            let b = (1..33).find(|&b| !self.buckets[b].is_empty())?;
            let moved = std::mem::take(&mut self.buckets[b]);
            self.last = moved.iter().map(|e| e.0).min()?;
            for e in &moved {
                let nb = self.bucket(e.0);
                self.buckets[nb].push(*e);
            }
            let mut moved = moved;
            moved.clear();
            self.buckets[b] = moved;
        }
        Some(self.last)
    }

    #[inline]
    fn pop(&mut self) -> Option<(u32, V)> {
        self.min_key()?;
        self.len -= 1;
        self.buckets[0].pop()
    }
}

impl CpuSolver {
    /// An all-[`INF`] distance array for `grid`, from the pool if possible.
    fn fresh(&mut self, grid: &RoutingGrid) -> Vec<u32> {
        match self.pool.pop() {
            Some(d) if d.len() == grid.len() => d,
            _ => vec![INF; grid.len()],
        }
    }

    /// Mark `req.targets` in `is_target` (sized to the grid); undo with [`Self::unmark`].
    fn mark(&mut self, grid: &RoutingGrid, req: &WaveRequest) {
        if self.is_target.len() != grid.len() {
            self.is_target = vec![false; grid.len()];
        }
        for &t in &req.targets {
            self.is_target[t as usize] = true;
        }
    }

    fn unmark(&mut self, req: &WaveRequest) {
        for &t in &req.targets {
            self.is_target[t as usize] = false;
        }
    }

    pub fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        if grid.bend_cost > 0 {
            return self.solve_bends(grid, req);
        }
        let heur = Heuristic::new(grid, req);
        let nearest = if heur.unit > 0 && heur.boxes.len() > FEW_BOXES {
            self.fresh(grid)
        } else {
            Vec::new()
        };
        let field = DistanceField {
            dist: self.fresh(grid),
            states: Vec::new(),
            touched: Some(Vec::new()),
            resume: Some(Box::new(Resume {
                heur,
                nearest,
                near: RadixHeap::new(),
                far: RadixHeap::new(),
            })),
        };
        self.expand(grid, req, field, &req.sources)
    }

    /// Continue `field` with `added` as further sources, until the nearest target is final.
    ///
    /// Distances only get shorter by new sources, so what is in `dist` stays an upper bound
    /// and the open cells stay open; the search only has to carry on from the new sources
    /// where they are nearer. With fewer targets the heuristic grows, so the keys of the open
    /// cells are lower bounds: a cell that comes up with an old key is put back with the new one.
    fn expand(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        field: DistanceField,
        added: &[CellIdx],
    ) -> DistanceField {
        let DistanceField {
            mut dist,
            states,
            touched,
            resume,
        } = field;
        let mut touched = touched.expect("a CPU field");
        let continued = !touched.is_empty();
        let mut open = resume.expect("a field that can be continued");
        // Open cells nearer than `far` can take; keys start at 0 again.
        let mut near = RadixHeap::new();
        for (f, cell) in open.near.entries() {
            near.push(f, cell);
        }
        open.near = near;
        open.heur.narrow(grid, req);
        for &s in added {
            if grid.passable(s, req.net) && req.in_window(grid, s) && dist[s as usize] != 0 {
                if dist[s as usize] == INF {
                    touched.push(s);
                }
                dist[s as usize] = 0;
                let h = open.h(s, grid.coords(s));
                open.push(h, s, 0);
            }
        }
        self.mark(grid, req);
        let is_target = &self.is_target;
        // Shortest distance to a target so far. With a consistent heuristic it is the
        // minimum over all targets once every key left is larger; by then every target at
        // that distance and every cell on a shortest path to them is final — exactly the
        // cells the router reads (`(dist, index)` choice of target, then the backtrace).
        let mut goal = (req.targets.iter().map(|&t| dist[t as usize]))
            .min()
            .unwrap_or(INF);
        // Where no track can be, vias only pass.
        let closed: Vec<bool> = (0..grid.nl as usize)
            .map(|l| {
                let track = &grid.dir_extra[2 * l..2 * l + 2];
                let diagonal = grid.diagonal && grid.diag_extra[l] != u32::MAX;
                track == [u32::MAX; 2] && !diagonal
            })
            .collect();
        let plane = grid.nx * grid.ny;
        while let Some((f, (i, d))) = open.pop(goal) {
            if d != dist[i as usize] {
                // The cell was done at a shorter distance.
                continue;
            }
            let (x, y, l) = grid.coords(i);
            // Only in a continued search the heuristic may have grown since the push.
            if continued {
                let now = d.saturating_add(open.h(i, (x, y, l)));
                if now > f {
                    open.push(now, i, d);
                    continue;
                }
            }
            'steps: for (mut n, step) in neighbours_at(grid, i, (x, y, l)) {
                let Some(c) = step_cost_at(grid, req, i, n, step, l) else {
                    continue;
                };
                let mut nd = d.saturating_add(c);
                if nd < dist[n as usize] {
                    if dist[n as usize] == INF {
                        touched.push(n);
                    }
                    dist[n as usize] = nd;
                    let at = match step {
                        Step::Via => {
                            let down = n > i;
                            let mut to = if down { l + 1 } else { l - 1 };
                            // Through closed layers without a turn in the heap: there is
                            // nothing to do there but to go on.
                            while closed[to as usize] {
                                if is_target[n as usize] {
                                    goal = goal.min(nd);
                                }
                                let next = if down { to + 1 } else { to.wrapping_sub(1) };
                                if next >= grid.nl {
                                    continue 'steps;
                                }
                                let m = if down { n + plane } else { n - plane };
                                let Some(c) = step_cost_at(grid, req, n, m, step, to) else {
                                    continue 'steps;
                                };
                                nd = nd.saturating_add(c);
                                if nd >= dist[m as usize] {
                                    continue 'steps;
                                }
                                if dist[m as usize] == INF {
                                    touched.push(m);
                                }
                                dist[m as usize] = nd;
                                (n, to) = (m, next);
                            }
                            (x, y, to)
                        }
                        Step::H => (if n > i { x + 1 } else { x - 1 }, y, l),
                        Step::V => (x, if n > i { y + 1 } else { y - 1 }, l),
                        Step::D => grid.coords(n),
                    };
                    let h = open.h(n, at);
                    if h == 0 && is_target[n as usize] {
                        goal = goal.min(nd);
                    }
                    open.push(nd.saturating_add(h), n, nd);
                }
            }
        }
        self.unmark(req);
        DistanceField {
            dist,
            states,
            touched: Some(touched),
            resume: Some(open),
        }
    }

    /// The same A* on (cell, direction) states (`RoutingGrid::bend_cost > 0`, ADR-0004):
    /// a state is a cell entered moving in one direction, and a step pays
    /// [`turn_cost`] on top of [`step_cost`]. The heuristic depends on the cell only and
    /// turns cost ≥ 0, so it stays consistent, and the stopping rule (finish every state
    /// with `f ≤ g*` of the first target) keeps the chosen target and the state
    /// backtrace exact, as above.
    fn solve_bends(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        let k = dir_states(grid);
        let mut dist = self.fresh(grid);
        let mut touched = Vec::new();
        // Bit-inverted distances (see `DistanceField::states`): zeroed memory is "all
        // unreached" and the OS hands it out lazily, so a search pays only for the
        // states it touches, not for 3–9 words per cell of the grid.
        let mut states = vec![0u32; grid.len() * k as usize];
        let heur = Heuristic::new(grid, req);
        let mut heap = RadixHeap::new();
        let src = dir_slot(grid, NO_DIR);
        for &s in &req.sources {
            if grid.passable(s, req.net) && req.in_window(grid, s) {
                if dist[s as usize] == INF {
                    touched.push(s);
                }
                dist[s as usize] = 0;
                states[(s * k + src) as usize] = !0;
                heap.push(heur.h(s), (s * k + src, 0));
            }
        }
        self.mark(grid, req);
        let is_target = &self.is_target;
        let has_targets = !req.targets.is_empty();
        let mut goal: Option<u32> = None;
        // Entries carry g (saves a heuristic per pop).
        while let Some((f, (st, d))) = heap.pop() {
            if goal.is_some_and(|g| f > g) {
                break;
            }
            if d > !states[st as usize] {
                continue;
            }
            let (i, slot) = (st / k, st % k);
            if goal.is_none() && has_targets && is_target[i as usize] {
                goal = Some(d);
            }
            for (n, step) in neighbours(grid, i) {
                let next = step_dir(grid, i, n);
                let Some(turn) = turn_cost(grid, slot, next) else {
                    continue;
                };
                let Some(c) = step_cost(grid, req, i, n, step) else {
                    continue;
                };
                let nd = d.saturating_add(c).saturating_add(turn);
                // A via keeps the direction: a corner made through a via pays the turn too.
                let ns = n * k
                    + if next == NO_DIR {
                        slot
                    } else {
                        dir_slot(grid, next)
                    };
                if nd < !states[ns as usize] {
                    states[ns as usize] = !nd;
                    if dist[n as usize] == INF {
                        touched.push(n);
                    }
                    dist[n as usize] = dist[n as usize].min(nd);
                    heap.push(nd.saturating_add(heur.h(n)), (ns, nd));
                }
            }
        }
        self.unmark(req);
        DistanceField {
            dist,
            states,
            touched: Some(touched),
            resume: None,
        }
    }
}

impl WavefrontSolver for CpuSolver {
    fn name(&self) -> &str {
        "cpu-astar"
    }

    async fn solve(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
    ) -> Result<DistanceField, RouteError> {
        Ok(self.solve_sync(grid, req))
    }

    async fn solve_more(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        field: DistanceField,
        added: &[CellIdx],
    ) -> Result<DistanceField, RouteError> {
        Ok(SyncSolver::solve_more_sync(self, grid, req, field, added))
    }

    fn fork(&self) -> Option<Box<dyn crate::parallel::SyncSolver>> {
        Some(Box::new(CpuSolver::default()))
    }

    fn recycle(&mut self, field: DistanceField) {
        self.recycle_field(field);
    }
}

impl SyncSolver for CpuSolver {
    fn solve_sync(&mut self, grid: &RoutingGrid, req: &WaveRequest) -> DistanceField {
        CpuSolver::solve_sync(self, grid, req)
    }

    fn solve_more_sync(
        &mut self,
        grid: &RoutingGrid,
        req: &WaveRequest,
        field: DistanceField,
        added: &[CellIdx],
    ) -> DistanceField {
        if field.resume.is_some() {
            return self.expand(grid, req, field, added);
        }
        self.recycle_field(field);
        CpuSolver::solve_sync(self, grid, req)
    }

    fn recycle(&mut self, field: DistanceField) {
        self.recycle_field(field);
    }
}

impl CpuSolver {
    fn recycle_field(&mut self, field: DistanceField) {
        let Some(touched) = field.touched else { return };
        let mut dist = field.dist;
        let mut nearest = field.resume.map(|r| r.nearest).unwrap_or_default();
        for c in touched {
            dist[c as usize] = INF;
            if let Some(n) = nearest.get_mut(c as usize) {
                *n = INF;
            }
        }
        // One or two fields are alive at a time (a window search and its fallback), each
        // with the nearest targets.
        for array in [dist, nearest] {
            if self.pool.len() < 4 && !array.is_empty() {
                self.pool.push(array);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::{NO_DIR, dir_slot, neighbours, step_cost, step_dir, turn_cost};
    use crate::{CellIdx, engine::backtrace};
    use sigil_core::{LayerId, Point, Rect, mm};

    fn cell4(grid: &RoutingGrid, x: f64, y: f64, l: u8) -> CellIdx {
        grid.cell_of(Point::new(mm(x), mm(y)), LayerId(l))
    }

    /// Where nothing is in the way the bound is not only below the cost, it is the cost: layer
    /// changes, steps against a layer's direction, and closed layers included.
    #[test]
    fn the_bound_is_exact_on_an_empty_grid() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(4.0), mm(3.0)));
        const X: u32 = u32::MAX;
        for extra in [
            vec![0, 5],
            vec![0, 5, 5, 0],
            vec![0, 5, 5, 0, 0, 5, 5, 0],
            vec![0, 5, X, X, X, X, 5, 0],
            vec![X, X, 0, 5, 5, 0, 3, 3, X, X],
        ] {
            let nl = extra.len() as u8 / 2;
            let mut grid = RoutingGrid::new(area, mm(0.2), nl as u32).unwrap();
            grid.cost.fill(10);
            grid.dir_extra = extra;
            for via_cost in [0, 30, 300, 2000] {
                for l in 0..nl {
                    // From the target to everywhere: every step costs the same both ways.
                    let target = cell4(&grid, 1.4, 1.2, l);
                    let mut req = WaveRequest {
                        net: 1,
                        sources: vec![target],
                        targets: vec![],
                        via_cost,
                        window: None,
                        min_step: 0,
                    };
                    let field = CpuSolver::default().solve_sync(&grid, &req);
                    req.targets = vec![target];
                    req.min_step = 10;
                    let heur = Heuristic::new(&grid, &req);
                    for i in 0..grid.len() as u32 {
                        let (at, want) = (grid.coords(i), field.dist[i as usize]);
                        assert_eq!(heur.h(i), want, "{via_cost} {at:?} -> layer {l}");
                        assert_eq!(heur.to_box(at, 0), want);
                    }
                }
            }
        }
    }

    /// A* (with `min_step`) must pick the same target and the same backtrace as the full
    /// Dijkstra field — that is what keeps CPU and GPU (full field) output identical.
    #[test]
    fn astar_matches_full_field_where_the_router_looks() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(12.0), mm(9.0)));
        let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
        // Deterministic pseudo-random costs >= 10, walls, via penalties and via bans.
        let mut seed = 0x2545_f491_u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for i in 0..grid.len() {
            grid.cost[i] = 10 + 10 * (rnd() % 4);
            grid.via_penalty[i] = match rnd() % 10 {
                0 => INF,
                1 => 200,
                _ => 0,
            };
        }
        grid.block_rect(
            Rect::new(Point::new(mm(6.0), 0), Point::new(mm(6.2), mm(8.0))),
            LayerId(0),
        );
        let cell = |x: f64, y: f64, l: u8| grid.cell_of(Point::new(mm(x), mm(y)), LayerId(l));
        let cases = [
            (vec![cell(1.0, 1.0, 0)], vec![cell(11.0, 1.0, 0)]),
            (
                vec![cell(1.0, 1.0, 0), cell(2.0, 4.0, 0)],
                vec![cell(11.0, 8.0, 1), cell(9.0, 2.0, 0), cell(3.0, 8.5, 1)],
            ),
            // Two targets at the same distance from the source: tie broken by index.
            (
                vec![cell(6.0, 8.5, 1)],
                vec![cell(4.0, 8.5, 1), cell(8.0, 8.5, 1)],
            ),
        ];
        check(&grid, &cases);
        grid.diagonal = true;
        check(&grid, &cases);
        grid.bend_cost = 7;
        check(&grid, &cases);
        grid.diagonal = false;
        check(&grid, &cases);

        // Four layers, the inner ones closed to tracks, as on a board with planes.
        let mut planes = RoutingGrid::new(area, mm(0.1), 4).unwrap();
        for i in 0..planes.len() {
            planes.cost[i] = 10 + 10 * (rnd() % 3);
            planes.via_penalty[i] = if rnd() % 8 == 0 { INF } else { 0 };
        }
        planes.dir_extra = vec![0, 5, u32::MAX, u32::MAX, u32::MAX, u32::MAX, 5, 0];
        planes.block_rect(
            Rect::new(Point::new(mm(6.0), 0), Point::new(mm(6.2), mm(8.0))),
            LayerId(0),
        );
        check(
            &planes,
            &[
                (
                    vec![cell4(&planes, 1.0, 1.0, 0)],
                    vec![cell4(&planes, 11.0, 1.0, 0)],
                ),
                (
                    vec![cell4(&planes, 1.0, 1.0, 0)],
                    vec![cell4(&planes, 11.0, 8.0, 3), cell4(&planes, 9.0, 2.0, 1)],
                ),
            ],
        );

        // Uniform costs: every cell of the rectangle between source and target has
        // f == g*, so ties decide everything. Targets above-left of the source have
        // smaller indices than the plateau cells that lead to them.
        let mut flat = RoutingGrid::new(area, mm(0.1), 1).unwrap();
        flat.cost.iter_mut().for_each(|c| *c = 10);
        let at = |x: f64, y: f64| flat.cell_of(Point::new(mm(x), mm(y)), LayerId(0));
        check(
            &flat,
            &[
                (vec![at(8.0, 7.0)], vec![at(2.0, 1.0)]),
                (
                    vec![at(8.0, 7.0)],
                    vec![at(2.0, 5.0), at(4.0, 3.0), at(6.0, 1.0)],
                ),
                (vec![at(5.0, 5.0)], vec![at(1.0, 1.0), at(9.0, 1.0)]),
            ],
        );
        // The same plateaus with 45° steps: many more equal-cost paths.
        let mut diag = flat.clone();
        diag.diagonal = true;
        check(
            &diag,
            &[
                (vec![at(8.0, 7.0)], vec![at(2.0, 1.0)]),
                (vec![at(8.0, 2.0)], vec![at(2.0, 5.0), at(4.0, 3.0)]),
                (vec![at(5.0, 5.0)], vec![at(1.0, 1.0), at(9.0, 1.0)]),
            ],
        );
    }

    /// Many small random problems with few distinct costs (lots of ties).
    #[test]
    fn astar_matches_full_field_on_random_ties() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(1.6), mm(1.2)));
        let mut seed = 0x9e37_79b9_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for case in 0..800 {
            let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
            // Half the cases with 45° steps (and sometimes an extra cost on them).
            grid.diagonal = case % 2 == 1;
            grid.diag_extra = vec![[0, 0, 3][case % 3], 0];
            // A third of the cases with preferred directions, one with a closed layer.
            grid.dir_extra = [
                vec![0; 4],
                vec![0, 5, 5, 0],
                vec![0, 40, u32::MAX, u32::MAX],
            ][case / 2 % 3]
                .clone();
            // Every fifth pair of cases with a bend cost (direction states).
            grid.bend_cost = [0, 0, 0, 0, 5, 0, 0, 0, 0, 1][case % 10];
            for i in 0..grid.len() {
                grid.cost[i] = match rnd() % 8 {
                    0 => crate::grid::BLOCKED,
                    1 | 2 => 20,
                    _ => 10,
                };
                grid.via_penalty[i] = if rnd() % 6 == 0 { INF } else { 0 };
            }
            let mut pick = |k: u32| (0..k).map(|_| rnd() % grid.len() as u32).collect();
            let (sources, targets): (Vec<CellIdx>, Vec<CellIdx>) = (pick(2), pick(4));
            check(&grid, &[(sources, targets)]);
        }
    }

    /// Growing a net by continuing the last search must give the same targets, distances and
    /// paths as a new search from the whole tree each time, for any number of targets (the
    /// heuristic works in different ways for few, many and very many).
    #[test]
    fn continued_search_matches_a_new_one() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(3.0), mm(2.4)));
        let mut seed = 0x1234_5678_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        const X: u32 = u32::MAX;
        for case in 0..200 {
            // From 150 on: layers closed to tracks, inside and outside.
            let extra = match (case / 150, case % 2) {
                (0, 0) => vec![0; 4],
                (0, _) => vec![0, 5, 5, 0],
                (_, 0) => vec![0, 5, X, X, X, X, 5, 0],
                _ => vec![X, X, 0, 5, X, X, 5, 0],
            };
            let mut grid = RoutingGrid::new(area, mm(0.1), extra.len() as u32 / 2).unwrap();
            grid.dir_extra = extra;
            grid.diagonal = case % 5 == 4;
            if grid.diagonal {
                let closed = |l: &[u32]| if l == [X; 2] { X } else { 0 };
                grid.diag_extra = grid.dir_extra.chunks(2).map(closed).collect();
            }
            for i in 0..grid.len() {
                grid.cost[i] = match rnd() % 8 {
                    0 => crate::grid::BLOCKED,
                    1 | 2 => 10 + rnd() % 200,
                    _ => 10,
                };
                grid.via_penalty[i] = if rnd() % 6 == 0 { INF } else { 0 };
            }
            let count = [3, 12, 40, 400][case % 4];
            let mut targets: Vec<CellIdx> = (0..count).map(|_| rnd() % grid.len() as u32).collect();
            let mut req = WaveRequest {
                net: 0,
                sources: vec![rnd() % grid.len() as u32],
                via_cost: 60,
                targets: Vec::new(),
                min_step: 10,
                window: None,
            };
            // One solver for all: what it reuses must be clean.
            let mut solver = CpuSolver::default();
            let mut last: Option<(DistanceField, Vec<CellIdx>)> = None;
            while !targets.is_empty() {
                req.targets.clone_from(&targets);
                let new = CpuSolver::default().solve_sync(&grid, &req);
                let field = match last.take() {
                    Some((f, added)) => solver.solve_more_sync(&grid, &req, f, &added),
                    None => CpuSolver::solve_sync(&mut solver, &grid, &req),
                };
                let pick = |f: &DistanceField| {
                    let best = targets.iter().map(|&t| (f.dist[t as usize], t));
                    best.min().unwrap()
                };
                // Without a heuristic: the bounds never hide a nearer target.
                let blind = WaveRequest {
                    min_step: 0,
                    ..req.clone()
                };
                let (dist, t) = pick(&new);
                let plain = pick(&CpuSolver::default().solve_sync(&grid, &blind));
                assert_eq!((dist, t), plain, "case {case}");
                if dist == INF {
                    assert_eq!(pick(&field).0, INF, "case {case}");
                    break;
                }
                assert_eq!(pick(&field), (dist, t), "case {case}");
                let path = backtrace(&grid, &req, &new, t);
                assert_eq!(backtrace(&grid, &req, &field, t), path, "case {case}");
                req.sources.extend(&path);
                targets.retain(|&o| o != t);
                last = Some((field, path));
            }
            if let Some((field, _)) = last {
                solver.recycle_field(field);
            }
            assert!(solver.pool.iter().flatten().all(|&d| d == INF));
        }
    }

    /// The bend-aware field against a plain Dijkstra written independently: states are
    /// (cell, one of 8 compass directions or none), a turn costs `bend_cost` per 45°
    /// (computed from the angle between step vectors), a via keeps the direction, and a
    /// reversal (through a via) is straight on the orthogonal grid, forbidden with 45°. On the
    /// orthogonal grid the solver keeps only axes per cell; the distances must agree.
    #[test]
    fn bend_field_matches_reference_dijkstra() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(1.4), mm(1.1)));
        let mut seed = 0x51ed_270b_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for case in 0..200 {
            let mut grid = RoutingGrid::new(area, mm(0.1), 2).unwrap();
            grid.diagonal = case % 2 == 1;
            grid.bend_cost = 1 + rnd() % 15;
            grid.dir_extra = vec![0, 4, 4, 0];
            for i in 0..grid.len() {
                grid.cost[i] = match rnd() % 7 {
                    0 => crate::grid::BLOCKED,
                    1 => 25,
                    _ => 10,
                };
                grid.via_penalty[i] = if rnd() % 5 == 0 { INF } else { 0 };
            }
            let sources = vec![rnd() % grid.len() as u32, rnd() % grid.len() as u32];
            let req = WaveRequest {
                net: 0,
                sources,
                via_cost: 30,
                targets: vec![],
                min_step: 0,
                window: None,
            };
            let got = CpuSolver::default().solve_sync(&grid, &req);
            assert_eq!(got.dist, reference_bends(&grid, &req), "case {case}");
            // Backtraced paths cost exactly their distance, turns included.
            for _ in 0..4 {
                let t = rnd() % grid.len() as u32;
                if got.dist[t as usize] == INF {
                    continue;
                }
                let path = backtrace(&grid, &req, &got, t);
                assert!(req.sources.contains(&path[0]));
                assert_eq!(
                    path_cost(&grid, &req, &path),
                    got.dist[t as usize],
                    "case {case}"
                );
            }
        }
    }

    /// On noisy costs the plain shortest path zig-zags; with a bend cost the path turns
    /// far less (and pays for it with a little length).
    #[test]
    fn bend_cost_straightens_paths() {
        let area = Rect::new(Point::new(0, 0), Point::new(mm(4.0), mm(4.0)));
        let mut seed = 0x7a11_cafe_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for diagonal in [false, true] {
            let mut grid = RoutingGrid::new(area, mm(0.1), 1).unwrap();
            grid.diagonal = diagonal;
            grid.cost.iter_mut().for_each(|c| *c = 10 + rnd() % 3);
            let at = |x, y| grid.idx(x, y, 0);
            let req = WaveRequest {
                net: 0,
                sources: vec![at(2, 2)],
                via_cost: 100,
                targets: vec![at(37, 30)],
                min_step: 10,
                window: None,
            };
            let turns = |grid: &RoutingGrid| {
                let f = CpuSolver::default().solve_sync(grid, &req);
                let path = backtrace(grid, &req, &f, req.targets[0]);
                let dirs: Vec<u8> = path
                    .windows(2)
                    .map(|w| step_dir(grid, w[0], w[1]))
                    .collect();
                dirs.windows(2).filter(|d| d[0] != d[1]).count()
            };
            let plain = turns(&grid);
            grid.bend_cost = 20;
            let bent = turns(&grid);
            assert!(
                bent <= 3 && bent * 4 < plain,
                "diagonal {diagonal}: {bent} vs {plain}"
            );
        }
    }

    /// Cost of a path under the cost model, turns included (directions from the cells).
    fn path_cost(grid: &RoutingGrid, req: &WaveRequest, path: &[CellIdx]) -> u32 {
        let (mut sum, mut prev) = (0u32, NO_DIR);
        for w in path.windows(2) {
            let step = neighbours(grid, w[0]).find(|&(n, _)| n == w[1]).unwrap().1;
            let dir = step_dir(grid, w[0], w[1]);
            let turn = turn_cost(grid, dir_slot(grid, prev), dir).expect("no U-turn");
            sum += step_cost(grid, req, w[0], w[1], step).unwrap() + turn;
            if dir != NO_DIR {
                prev = dir;
            }
        }
        sum
    }

    fn reference_bends(grid: &RoutingGrid, req: &WaveRequest) -> Vec<u32> {
        use std::{cmp::Reverse, collections::BinaryHeap};
        // Direction index from a unit step vector, counter-clockwise from +x.
        const VECS: [(i64, i64); 8] = [
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
            (0, -1),
            (1, -1),
        ];
        let turn = |a: usize, b: usize| -> Option<u32> {
            if a == 8 || b == 8 {
                return Some(0);
            }
            // 45° units between the two vectors, from their angle.
            let (va, vb) = (VECS[a], VECS[b]);
            let ang = |v: (i64, i64)| (v.1 as f64).atan2(v.0 as f64);
            let mut d = (ang(va) - ang(vb)).abs();
            if d > std::f64::consts::PI {
                d = 2.0 * std::f64::consts::PI - d;
            }
            let units = (d / std::f64::consts::FRAC_PI_4).round() as u32;
            match units {
                // Reversal: only possible through a via (in-plane it revisits a cell).
                // Orthogonal grid: turns are by axis, so it is straight; with 45°
                // steps it is not allowed.
                4 if grid.diagonal => None,
                4 => Some(0),
                _ => Some(units * grid.bend_cost),
            }
        };
        let mut best = vec![[INF; 9]; grid.len()];
        let mut heap = BinaryHeap::new();
        for &s in &req.sources {
            if grid.passable(s, req.net) {
                best[s as usize][8] = 0;
                heap.push(Reverse((0u32, s, 8usize)));
            }
        }
        while let Some(Reverse((d, i, dir))) = heap.pop() {
            if d > best[i as usize][dir] {
                continue;
            }
            for (n, step) in neighbours(grid, i) {
                let (fx, fy, fl) = grid.coords(i);
                let (tx, ty, tl) = grid.coords(n);
                let nd_dir = if fl != tl {
                    dir
                } else {
                    let v = (tx as i64 - fx as i64, ty as i64 - fy as i64);
                    VECS.iter().position(|&u| u == v).unwrap()
                };
                let Some(t) = (if fl != tl { Some(0) } else { turn(dir, nd_dir) }) else {
                    continue;
                };
                let Some(c) = step_cost(grid, req, i, n, step) else {
                    continue;
                };
                let nd = d.saturating_add(c).saturating_add(t);
                if nd < best[n as usize][nd_dir] {
                    best[n as usize][nd_dir] = nd;
                    heap.push(Reverse((nd, n, nd_dir)));
                }
            }
        }
        best.iter().map(|b| *b.iter().min().unwrap()).collect()
    }

    fn check(grid: &RoutingGrid, cases: &[(Vec<CellIdx>, Vec<CellIdx>)]) {
        for (sources, targets) in cases.iter().cloned() {
            let full = WaveRequest {
                net: 0,
                sources,
                via_cost: 100,
                targets: vec![],
                min_step: 0,
                window: None,
            };
            let astar = WaveRequest {
                targets: targets.clone(),
                min_step: 10,
                ..full.clone()
            };
            let (f_full, f_astar) = (
                CpuSolver::default().solve_sync(grid, &full),
                CpuSolver::default().solve_sync(grid, &astar),
            );
            let pick = |f: &DistanceField| {
                *targets
                    .iter()
                    .min_by_key(|&&t| (f.dist[t as usize], t))
                    .unwrap()
            };
            let t = pick(&f_full);
            if f_full.dist[t as usize] == INF {
                assert_eq!(f_astar.dist[pick(&f_astar) as usize], INF);
                continue;
            }
            assert_eq!(pick(&f_astar), t, "chosen target");
            assert_eq!(f_astar.dist[t as usize], f_full.dist[t as usize]);
            assert_eq!(
                backtrace(grid, &astar, &f_astar, t),
                backtrace(grid, &full, &f_full, t)
            );
        }
    }
}
