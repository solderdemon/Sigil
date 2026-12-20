//! A search window as a self-contained problem (ADR-0002): the per-cell step costs of one
//! [`WaveRequest`] inside its window, with nothing left that depends on the router's
//! state. This is what a batched solver uploads — one problem per net of a batch, each
//! with its own costs (every net sees the board with only its *own* copper removed) —
//! and what the router backtraces afterwards.
//!
//! Local cell index: `l · w · h + y · w + x`, relative to the window origin.

use crate::{
    CellIdx, RoutingGrid, WaveRequest,
    cpu::Detour,
    grid::{BLOCKED, NO_OWNER},
    solver::{INF, diag_cost},
};

/// Maximum number of target bounding boxes in [`WindowBound`] (fits in workgroup SRAM on GPU).
pub const MAX_BOUND_BOXES: usize = 16;

/// Caps matching `CpuSolver`'s heuristic so 32-bit arithmetic never overflows.
const MAX_VIA: u32 = 1 << 22;
const MAX_EXTRA: u32 = 1 << 10;
const CLOSED: u32 = 1 << 15;
const MAX_SPAN_COST: u32 = 1 << 28;

/// Admissible, consistent lower bound of the remaining cost to the nearest target of a
/// [`WindowProblem`], shared by [`WindowProblem::solve_sweep`] and `sigil-gpu`'s WGSL
/// sweep kernel so both prune the exact same cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowBound {
    pub unit: u32,
    /// `diag_cost(unit)` when 45° steps are enabled, else `0`.
    pub diag_unit: u32,
    /// Target bounding boxes `[x0, x1, y0, y1]` in local window coordinates (`1..=16`).
    pub boxes: Vec<[u32; 4]>,
    /// Per layer `l in 0..nl`: detour ways `([extra_h, extra_v], vias_per_box)`.
    pub ways: Vec<Vec<([u32; 2], Vec<u32>)>>,
}

impl WindowBound {
    /// Build the goal-directed bound for a window of `(w, h, nl)` with sorted in-window
    /// `targets`, or `None` when `min_step == 0` or `targets` is empty.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        w: u32,
        h: u32,
        nl: u32,
        dir_extra: &[[u32; 2]],
        via_cost: u32,
        diagonal: bool,
        min_step: u32,
        targets: &[u32],
    ) -> Option<Self> {
        if min_step == 0 || targets.is_empty() {
            return None;
        }
        let span = (w + h).max(1);
        let max_per_step = MAX_SPAN_COST / span;
        let unit = min_step.min(max_per_step);
        if unit == 0 {
            return None;
        }
        let plane = w * h;
        let mut cells: Vec<(u32, u32, u32)> = targets
            .iter()
            .map(|&t| {
                let r = t % plane;
                (r % w, r / w, t / plane)
            })
            .collect();
        cells.sort_unstable();
        let positions = cells.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)).count();
        let mut tile = if positions <= MAX_BOUND_BOXES { 1 } else { 8 };
        let boxes: Vec<([u32; 4], u32)> = loop {
            let mut by_tile: Vec<_> = cells
                .iter()
                .map(|&c| ((c.0 / tile, c.1 / tile), c))
                .collect();
            by_tile.sort_unstable();
            let out: Vec<_> = by_tile
                .chunk_by(|a, b| a.0 == b.0)
                .map(|group| {
                    let (_, (x, y, _)) = group[0];
                    let (mut x0, mut x1, mut y0, mut y1, mut layers) = (x, x, y, y, 0u32);
                    for &(_, (x, y, l)) in group {
                        (x0, x1) = (x0.min(x), x1.max(x));
                        (y0, y1) = (y0.min(y), y1.max(y));
                        layers |= 1 << l.min(31);
                    }
                    ([x0, x1, y0, y1], layers)
                })
                .collect();
            if out.len() <= MAX_BOUND_BOXES {
                break out;
            }
            tile = tile.saturating_mul(2).max(1);
        };
        let extra = |cost: u32| {
            if diagonal || nl > 31 {
                0
            } else if cost == u32::MAX {
                CLOSED.min(max_per_step)
            } else {
                cost.min(MAX_EXTRA).min(max_per_step)
            }
        };
        let layer_extra: Vec<(u32, u32)> = (0..nl.min(32) as usize)
            .map(|l| (extra(dir_extra[l][0]), extra(dir_extra[l][1])))
            .collect();
        let step_via = via_cost.saturating_add(unit).min(MAX_VIA);
        let ways: Vec<Vec<([u32; 2], Vec<u32>)>> = (0..nl as usize)
            .map(|l| {
                Detour::all(l.min(31), &layer_extra, step_via)
                    .into_iter()
                    .map(|d| {
                        let vias = boxes.iter().map(|&(_, m)| d.vias_to(m)).collect();
                        ([d.extra.0, d.extra.1], vias)
                    })
                    .collect()
            })
            .collect();
        let boxes = boxes.into_iter().map(|(b, _)| b).collect();
        Some(Self {
            unit,
            diag_unit: if diagonal { diag_cost(unit) } else { 0 },
            boxes,
            ways,
        })
    }

    #[inline]
    pub fn base(&self, dx: u32, dy: u32) -> u32 {
        if self.diag_unit == 0 {
            (dx + dy) * self.unit
        } else {
            let (lo, hi) = (dx.min(dy), dx.max(dy));
            (hi - lo) * self.unit + lo * self.diag_unit
        }
    }

    /// Lower bound from local `(x, y, l)` to the nearest target box.
    #[inline]
    pub fn h(&self, x: u32, y: u32, l: u32) -> u32 {
        let ways = &self.ways[l as usize];
        let mut out = INF;
        for (k, &[x0, x1, y0, y1]) in self.boxes.iter().enumerate() {
            let dx = x0.saturating_sub(x) + x.saturating_sub(x1);
            let dy = y0.saturating_sub(y) + y.saturating_sub(y1);
            let mut more = INF;
            for &([eh, ev], ref vias) in ways {
                more = more.min(dx * eh + dy * ev + vias[k]);
            }
            out = out.min(self.base(dx, dy).saturating_add(more));
        }
        out
    }

    #[inline]
    fn max_ortho(&self, fixed: u32, budget: u32) -> u32 {
        if self.diag_unit == 0 {
            (budget - fixed * self.unit) / self.unit
        } else {
            let diag_fixed = fixed * self.diag_unit;
            if budget >= diag_fixed {
                fixed + (budget - diag_fixed) / self.unit
            } else if self.diag_unit > self.unit {
                (budget - fixed * self.unit) / (self.diag_unit - self.unit)
            } else {
                fixed
            }
        }
    }

    /// Active `x` interval `[lo, hi]` on row `(l, y)` where `h(x, y, l) <= best` can hold.
    #[inline]
    pub fn row_span(&self, y: u32, l: u32, w: u32, best: u32) -> Option<(u32, u32)> {
        if w == 0 {
            return None;
        }
        if best == INF || self.unit == 0 {
            return Some((0, w - 1));
        }
        let ways = &self.ways[l as usize];
        let (mut lo, mut hi, mut any) = (w, 0, false);
        for (k, &[x0, x1, y0, y1]) in self.boxes.iter().enumerate() {
            let dy = y0.saturating_sub(y) + y.saturating_sub(y1);
            let dy_more = ways
                .iter()
                .map(|&([_, ev], ref vias)| dy * ev + vias[k])
                .min()
                .unwrap_or(0);
            if dy * self.unit + dy_more > best {
                continue;
            }
            let max_dx = self.max_ortho(dy, best - dy_more);
            lo = lo.min(x0.saturating_sub(max_dx));
            hi = hi.max(x1.saturating_add(max_dx).min(w - 1));
            any = true;
        }
        any.then_some((lo, hi))
    }

    /// Active `y` interval `[lo, hi]` on column `(l, x)` where `h(x, y, l) <= best` can hold.
    #[inline]
    pub fn col_span(&self, x: u32, l: u32, h: u32, best: u32) -> Option<(u32, u32)> {
        if h == 0 {
            return None;
        }
        if best == INF || self.unit == 0 {
            return Some((0, h - 1));
        }
        let ways = &self.ways[l as usize];
        let (mut lo, mut hi, mut any) = (h, 0, false);
        for (k, &[x0, x1, y0, y1]) in self.boxes.iter().enumerate() {
            let dx = x0.saturating_sub(x) + x.saturating_sub(x1);
            let dx_more = ways
                .iter()
                .map(|&([eh, _], ref vias)| dx * eh + vias[k])
                .min()
                .unwrap_or(0);
            if dx * self.unit + dx_more > best {
                continue;
            }
            let max_dy = self.max_ortho(dx, best - dx_more);
            lo = lo.min(y0.saturating_sub(max_dy));
            hi = hi.max(y1.saturating_add(max_dy).min(h - 1));
            any = true;
        }
        any.then_some((lo, hi))
    }

    /// Whether any layer at `(x, y)` can possibly satisfy `h(x, y, l) <= best`.
    #[inline]
    pub fn xy_ok(&self, x: u32, y: u32, best: u32) -> bool {
        if best == INF || self.unit == 0 {
            return true;
        }
        self.boxes.iter().any(|&[x0, x1, y0, y1]| {
            let dx = x0.saturating_sub(x) + x.saturating_sub(x1);
            let dy = y0.saturating_sub(y) + y.saturating_sub(y1);
            self.base(dx, dy) <= best
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowProblem {
    /// Window origin in grid cells.
    pub x0: u32,
    pub y0: u32,
    pub w: u32,
    pub h: u32,
    pub nl: u32,
    /// Grid size (to map local cells back to grid cells).
    pub nx: u32,
    pub ny: u32,
    /// Cost of entering each cell ([`INF`] = impassable for this request) and its via
    /// penalty. The step costs of `step_cost` follow from these and the constants below
    /// ([`Self::ch`], [`Self::cv`], [`Self::cz`]), so a batched solver uploads two arrays,
    /// not three.
    pub cost: Vec<u32>,
    pub via_penalty: Vec<u32>,
    /// Per layer: extra cost of a horizontal / vertical step (`RoutingGrid::dir_extra`).
    pub dir_extra: Vec<[u32; 2]>,
    /// Cost of a layer change (`WaveRequest::via_cost`).
    pub via_cost: u32,
    /// 45° steps allowed, and their extra cost per layer (`RoutingGrid::diagonal`).
    pub diagonal: bool,
    pub diag_extra: Vec<u32>,
    /// Bend cost (`RoutingGrid::bend_cost`). Window problems have no direction states:
    /// batched solvers refuse a problem with a bend cost (ADR-0004).
    pub bend_cost: u32,
    /// Local start cells (distance 0): the request's passable sources inside the window.
    pub sources: Vec<u32>,
    /// Sorted local goal cells inside the window when goal-directed pruning is allowed
    /// (`!req.targets.is_empty() && req.min_step > 0`); empty for full-field searches.
    pub targets: Vec<u32>,
    /// Lower bound on any passable in-plane step (`WaveRequest::min_step`), or `0` for a
    /// full-field search.
    pub min_step: u32,
    /// True when the request asked for goal-directed search (`min_step > 0` and non-empty
    /// `req.targets`), yet none of `req.targets` lies inside the window.
    pub no_target: bool,
}

impl WindowProblem {
    /// Snapshot of `req` on `grid` (its window, or the whole grid without one).
    pub fn extract(grid: &RoutingGrid, req: &WaveRequest) -> Self {
        let (x0, y0, x1, y1) = req.window.unwrap_or((0, 0, grid.nx - 1, grid.ny - 1));
        let (x1, y1) = (x1.min(grid.nx - 1), y1.min(grid.ny - 1));
        let mut p = Self {
            x0,
            y0,
            w: x1 - x0 + 1,
            h: y1 - y0 + 1,
            nl: grid.nl,
            nx: grid.nx,
            ny: grid.ny,
            cost: Vec::new(),
            via_penalty: Vec::new(),
            dir_extra: (0..grid.nl as usize)
                .map(|l| [grid.dir_extra[2 * l], grid.dir_extra[2 * l + 1]])
                .collect(),
            via_cost: req.via_cost,
            diagonal: grid.diagonal,
            diag_extra: grid.diag_extra.clone(),
            bend_cost: grid.bend_cost,
            sources: Vec::new(),
            targets: Vec::new(),
            min_step: 0,
            no_target: false,
        };
        // Passability of `step_cost` (this runs for every problem of every batch, so it
        // is hot): impassable → INF, else the grid cost.
        let n = p.len();
        let (mut cost, mut vp) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for l in 0..grid.nl {
            for y in y0..=y1 {
                let row = grid.idx(x0, y, l) as usize..grid.idx(x1, y, l) as usize + 1;
                cost.extend(
                    grid.cost[row.clone()]
                        .iter()
                        .zip(&grid.owner[row.clone()])
                        .map(|(&c, &o)| {
                            if c != BLOCKED && (o == NO_OWNER || o == req.net) {
                                c
                            } else {
                                INF
                            }
                        }),
                );
                vp.extend_from_slice(&grid.via_penalty[row]);
            }
        }
        (p.cost, p.via_penalty) = (cost, vp);
        p.sources = req
            .sources
            .iter()
            .filter(|&&s| grid.passable(s, req.net))
            .filter_map(|&s| p.local(s))
            .collect();
        p.sources.sort_unstable();
        p.sources.dedup();
        if req.min_step > 0 && !req.targets.is_empty() {
            p.targets = req.targets.iter().filter_map(|&t| p.local(t)).collect();
            p.targets.sort_unstable();
            p.targets.dedup();
            p.min_step = req.min_step;
            p.no_target = p.targets.is_empty();
        }
        p
    }

    /// Lower-bound structure for goal-directed pruning, or `None` for an unbounded
    /// full-field problem.
    pub fn bound(&self) -> Option<WindowBound> {
        WindowBound::new(
            self.w,
            self.h,
            self.nl,
            &self.dir_extra,
            self.via_cost,
            self.diagonal,
            self.min_step,
            &self.targets,
        )
    }

    /// Cost of entering local cell `i` by a horizontal step (`step_cost`, saturating).
    #[inline]
    pub fn ch(&self, i: usize) -> u32 {
        self.cost[i].saturating_add(self.dir_extra[i / self.plane() as usize][0])
    }

    /// … by a vertical step.
    #[inline]
    pub fn cv(&self, i: usize) -> u32 {
        self.cost[i].saturating_add(self.dir_extra[i / self.plane() as usize][1])
    }

    /// … by a via.
    #[inline]
    pub fn cz(&self, i: usize) -> u32 {
        self.cost[i]
            .saturating_add(self.via_cost)
            .saturating_add(self.via_penalty[i])
    }

    /// … by a 45° step from its diagonal neighbour `from` (`INF` if a cell it cuts past
    /// is impassable).
    #[inline]
    pub fn cd(&self, from: usize, to: usize) -> u32 {
        let (w, plane) = (self.w as usize, self.plane() as usize);
        let (l, rf, rt) = (to / plane, from % plane, to % plane);
        let (fx, fy, tx, ty) = (rf % w, rf / w, rt % w, rt / w);
        let base = l * plane;
        if self.cost[base + ty * w + fx] == INF || self.cost[base + fy * w + tx] == INF {
            return INF;
        }
        diag_cost(self.cost[to]).saturating_add(self.diag_extra[l])
    }

    pub fn len(&self) -> usize {
        (self.w * self.h * self.nl) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn plane(&self) -> u32 {
        self.w * self.h
    }

    /// Grid cell of local cell `i`.
    pub fn global(&self, i: u32) -> CellIdx {
        let (l, r) = (i / self.plane(), i % self.plane());
        let (x, y) = (self.x0 + r % self.w, self.y0 + r / self.w);
        (l * self.ny + y) * self.nx + x
    }

    /// Local cell of grid cell `c`, if it is inside the window.
    pub fn local(&self, c: CellIdx) -> Option<u32> {
        let plane = self.nx * self.ny;
        let (l, r) = (c / plane, c % plane);
        let (x, y) = (r % self.nx, r / self.nx);
        let inside =
            (self.x0..self.x0 + self.w).contains(&x) && (self.y0..self.y0 + self.h).contains(&y);
        inside.then(|| l * self.plane() + (y - self.y0) * self.w + (x - self.x0))
    }

    /// Distance field by directional sweeps (the CPU reference of the WGSL kernel; see
    /// [`crate::sweep`]). With a [`WindowBound`] (`min_step > 0` and non-empty `targets`),
    /// prunes relaxations whose `dist + h` exceeds the best target found at the end of the
    /// previous pass — leaving every optimal target and every shortest path to it exact.
    /// Returns the field and the number of rounds.
    pub fn solve_sweep(&self) -> (Vec<u32>, u32) {
        let (w, h, nl) = (self.w as usize, self.h as usize, self.nl as usize);
        let plane = w * h;
        let mut d = vec![INF; self.len()];
        if self.no_target || self.is_empty() {
            return (d, 1);
        }
        let bound = self.bound();
        let mut is_target = Vec::new();
        if bound.is_some() {
            is_target.resize(self.len(), false);
            for &t in &self.targets {
                is_target[t as usize] = true;
            }
        }
        struct Dirty {
            row: Vec<bool>,
            col: Vec<bool>,
            xy: Vec<bool>,
            diag1: Vec<bool>,
            diag2: Vec<bool>,
            w: usize,
            h: usize,
            n_diag: usize,
            diagonal: bool,
        }
        impl Dirty {
            #[inline]
            fn mark(&mut self, kind: u8, l: usize, y: usize, x: usize) {
                if kind != 0 {
                    self.row[l * self.h + y] = true;
                }
                if kind != 1 {
                    self.col[l * self.w + x] = true;
                }
                if kind != 2 {
                    self.xy[y * self.w + x] = true;
                }
                if self.diagonal {
                    if kind != 3 {
                        self.diag1[l * self.n_diag + x + (self.h - 1 - y)] = true;
                    }
                    if kind != 4 {
                        self.diag2[l * self.n_diag + x + y] = true;
                    }
                }
            }
        }
        let n_diag = if self.diagonal { w + h - 1 } else { 0 };
        let mut dirty = Dirty {
            row: vec![false; nl * h],
            col: vec![false; nl * w],
            xy: vec![false; plane],
            diag1: vec![false; nl * n_diag],
            diag2: vec![false; nl * n_diag],
            w,
            h,
            n_diag,
            diagonal: self.diagonal,
        };

        let mut best_next = INF;
        for &s in &self.sources {
            let su = s as usize;
            d[su] = 0;
            if !is_target.is_empty() && is_target[su] {
                best_next = 0;
            }
            let (l, r) = (su / plane, su % plane);
            dirty.mark(99, l, r / w, r % w);
        }
        let mut best_cur = best_next;

        let accept = |to: usize,
                      (x, y, l): (usize, usize, usize),
                      nd: u32,
                      best: u32,
                      best_next: &mut u32|
         -> bool {
            if let Some(b) = &bound
                && nd.saturating_add(b.h(x as u32, y as u32, l as u32)) > best
            {
                return false;
            }
            if !is_target.is_empty() && is_target[to] {
                *best_next = (*best_next).min(nd);
            }
            true
        };

        let mut rounds = 0u32;
        loop {
            rounds += 1;
            let mut changed = false;

            // Rows.
            let best = best_cur;
            for l in 0..nl {
                for y in 0..h {
                    if !std::mem::replace(&mut dirty.row[l * h + y], false) {
                        continue;
                    }
                    let span = match &bound {
                        Some(b) => b.row_span(y as u32, l as u32, self.w, best),
                        None => (w > 0).then_some((0, self.w - 1)),
                    };
                    let Some((lo, hi)) = span else { continue };
                    let (lo, hi) = (lo as usize, hi as usize);
                    let row = l * plane + y * w;
                    for x in (lo + 1)..=hi {
                        let (from, to) = (row + x - 1, row + x);
                        let df = d[from];
                        if df != INF {
                            let nd = df.saturating_add(self.ch(to));
                            if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next) {
                                d[to] = nd;
                                dirty.mark(0, l, y, x);
                                changed = true;
                            }
                        }
                    }
                    for x in (lo..hi).rev() {
                        let (from, to) = (row + x + 1, row + x);
                        let df = d[from];
                        if df != INF {
                            let nd = df.saturating_add(self.ch(to));
                            if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next) {
                                d[to] = nd;
                                dirty.mark(0, l, y, x);
                                changed = true;
                            }
                        }
                    }
                }
            }
            best_cur = best_next;

            // Columns.
            let best = best_cur;
            for l in 0..nl {
                for x in 0..w {
                    if !std::mem::replace(&mut dirty.col[l * w + x], false) {
                        continue;
                    }
                    let span = match &bound {
                        Some(b) => b.col_span(x as u32, l as u32, self.h, best),
                        None => (h > 0).then_some((0, self.h - 1)),
                    };
                    let Some((lo, hi)) = span else { continue };
                    let (lo, hi) = (lo as usize, hi as usize);
                    let col = l * plane + x;
                    for y in (lo + 1)..=hi {
                        let (from, to) = (col + (y - 1) * w, col + y * w);
                        let df = d[from];
                        if df != INF {
                            let nd = df.saturating_add(self.cv(to));
                            if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next) {
                                d[to] = nd;
                                dirty.mark(1, l, y, x);
                                changed = true;
                            }
                        }
                    }
                    for y in (lo..hi).rev() {
                        let (from, to) = (col + (y + 1) * w, col + y * w);
                        let df = d[from];
                        if df != INF {
                            let nd = df.saturating_add(self.cv(to));
                            if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next) {
                                d[to] = nd;
                                dirty.mark(1, l, y, x);
                                changed = true;
                            }
                        }
                    }
                }
            }
            best_cur = best_next;

            // Diagonals (+1, +1) and anti-diagonals (+1, -1), synced separately like WGSL.
            if self.diagonal {
                for kind in [3u8, 4u8] {
                    let best = best_cur;
                    for l in 0..nl {
                        for diag_i in 0..n_diag {
                            let flag = if kind == 3 {
                                &mut dirty.diag1[l * n_diag + diag_i]
                            } else {
                                &mut dirty.diag2[l * n_diag + diag_i]
                            };
                            if !std::mem::replace(flag, false) {
                                continue;
                            }
                            let (x0, y0, len) = if kind == 3 {
                                if diag_i < h {
                                    (0, h - 1 - diag_i, w.min(diag_i + 1))
                                } else {
                                    let x0 = diag_i - (h - 1);
                                    (x0, 0, (w - x0).min(h))
                                }
                            } else if diag_i < h {
                                (0, diag_i, w.min(diag_i + 1))
                            } else {
                                let x0 = diag_i - (h - 1);
                                (x0, h - 1, (w - x0).min(h))
                            };
                            let coord = |pos: usize| {
                                let x = x0 + pos;
                                let y = if kind == 3 { y0 + pos } else { y0 - pos };
                                (x, y, l * plane + y * w + x)
                            };
                            for pos in 1..len {
                                let (_, _, from) = coord(pos - 1);
                                let (x, y, to) = coord(pos);
                                let df = d[from];
                                if df != INF {
                                    let nd = df.saturating_add(self.cd(from, to));
                                    if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next)
                                    {
                                        d[to] = nd;
                                        dirty.mark(kind, l, y, x);
                                        changed = true;
                                    }
                                }
                            }
                            for pos in (0..len.saturating_sub(1)).rev() {
                                let (_, _, from) = coord(pos + 1);
                                let (x, y, to) = coord(pos);
                                let df = d[from];
                                if df != INF {
                                    let nd = df.saturating_add(self.cd(from, to));
                                    if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next)
                                    {
                                        d[to] = nd;
                                        dirty.mark(kind, l, y, x);
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                    best_cur = best_next;
                }
            }

            // Vias.
            let best = best_cur;
            for r in 0..plane {
                if !std::mem::replace(&mut dirty.xy[r], false) {
                    continue;
                }
                let (x, y) = (r % w, r / w);
                if let Some(b) = &bound
                    && !b.xy_ok(x as u32, y as u32, best)
                {
                    continue;
                }
                for l in 1..nl {
                    let (from, to) = ((l - 1) * plane + r, l * plane + r);
                    let df = d[from];
                    if df != INF {
                        let nd = df.saturating_add(self.cz(to));
                        if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next) {
                            d[to] = nd;
                            dirty.mark(2, l, y, x);
                            changed = true;
                        }
                    }
                }
                for l in (0..nl.saturating_sub(1)).rev() {
                    let (from, to) = ((l + 1) * plane + r, l * plane + r);
                    let df = d[from];
                    if df != INF {
                        let nd = df.saturating_add(self.cz(to));
                        if nd < d[to] && accept(to, (x, y, l), nd, best, &mut best_next) {
                            d[to] = nd;
                            dirty.mark(2, l, y, x);
                            changed = true;
                        }
                    }
                }
            }
            best_cur = best_next;

            if !changed {
                break;
            }
        }
        (d, rounds)
    }

    /// Walk downhill from local `target` to a source and return the path as grid cells,
    /// source first — the same path as [`crate::engine::backtrace`] on the full grid
    /// (same neighbour order, same preference for going straight).
    pub fn backtrace(&self, dist: &[u32], target: u32) -> Vec<CellIdx> {
        let (w, plane) = (self.w, self.plane());
        let mut path = vec![target];
        let mut cur = target;
        let mut last: i64 = 0;
        while dist[cur as usize] != 0 {
            let d_cur = dist[cur as usize];
            let (l, r) = (cur / plane, cur % plane);
            let (x, y) = (r % w, r / w);
            let (west, east, north, south) = (x > 0, x + 1 < w, y > 0, y + 1 < self.h);
            let diag = self.diagonal;
            // Neighbour order of `solver::neighbours`: x-1, x+1, y-1, y+1, the diagonals
            // (-1,-1), (+1,-1), (-1,+1), (+1,+1), then l-1, l+1. Cost of stepping from the
            // neighbour into `cur`.
            let c = cur as usize;
            let cands = [
                west.then(|| (cur - 1, self.ch(c))),
                east.then(|| (cur + 1, self.ch(c))),
                north.then(|| (cur - w, self.cv(c))),
                south.then(|| (cur + w, self.cv(c))),
                (diag && west && north).then(|| (cur - w - 1, self.cd(c - w as usize - 1, c))),
                (diag && east && north).then(|| (cur - w + 1, self.cd(c - w as usize + 1, c))),
                (diag && west && south).then(|| (cur + w - 1, self.cd(c + w as usize - 1, c))),
                (diag && east && south).then(|| (cur + w + 1, self.cd(c + w as usize + 1, c))),
                (l > 0).then(|| (cur - plane, self.cz(c))),
                (l + 1 < self.nl).then(|| (cur + plane, self.cz(c))),
            ];
            // First match, or the one that keeps going straight (same index delta).
            let mut chosen: Option<(u32, i64)> = None;
            for (n, c_into) in cands.into_iter().flatten() {
                let dn = dist[n as usize];
                if dn == INF {
                    continue;
                }
                let delta = n as i64 - cur as i64;
                if dn.checked_add(c_into) == Some(d_cur) && (chosen.is_none() || delta == last) {
                    chosen = Some((n, delta));
                }
            }
            let Some((n, delta)) = chosen else {
                debug_assert!(false, "local backtrace stuck at cell {cur}");
                break;
            };
            last = delta;
            path.push(n);
            cur = n;
        }
        path.reverse();
        path.into_iter().map(|i| self.global(i)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CpuSolver, engine::backtrace, grid::BLOCKED};
    use sigil_core::{Point, Rect, mm};

    /// Local field = CPU field inside the window; local backtrace = grid backtrace.
    #[test]
    fn local_problem_matches_the_grid() {
        let mut seed = 0x5eed_1234_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let area = Rect::new(Point::new(0, 0), Point::new(mm(3.0), mm(2.2)));
        for case in 0..150 {
            let mut grid = RoutingGrid::new(area, mm(0.1), 1 + case % 3).unwrap();
            for c in grid.cost.iter_mut() {
                *c = match rnd() % 9 {
                    0 => BLOCKED,
                    1 | 2 => 20,
                    _ => 10,
                };
            }
            for v in grid.via_penalty.iter_mut() {
                *v = if rnd().is_multiple_of(7) { INF } else { 0 };
            }
            grid.dir_extra.iter_mut().for_each(|e| *e = rnd() % 2 * 5);
            grid.diagonal = case % 2 == 1;
            grid.diag_extra.iter_mut().for_each(|e| *e = rnd() % 2 * 4);
            let window = if case % 4 == 0 {
                None
            } else {
                let (a, b) = (rnd() % grid.nx, rnd() % grid.nx);
                let (c, d) = (rnd() % grid.ny, rnd() % grid.ny);
                Some((a.min(b), c.min(d), a.max(b), c.max(d)))
            };
            let req = WaveRequest {
                net: 0,
                sources: (0..2).map(|_| rnd() % grid.len() as u32).collect(),
                via_cost: 40,
                targets: vec![],
                min_step: 0,
                window,
            };
            let full = CpuSolver::default().solve_sync(&grid, &req);
            let p = WindowProblem::extract(&grid, &req);
            let (local, _) = p.solve_sweep();
            for (i, &d) in local.iter().enumerate() {
                assert_eq!(d, full.dist[p.global(i as u32) as usize], "case {case}");
            }
            for (i, &d) in local.iter().enumerate().filter(|(_, d)| **d != INF) {
                let t = p.global(i as u32);
                assert_eq!(
                    p.backtrace(&local, i as u32),
                    backtrace(&grid, &req, &full, t),
                    "case {case}, target {t}, dist {d}"
                );
            }
        }
    }

    /// Bounded, interval-trimmed, dirty-tracked sweeps must:
    /// 1. produce the exact same `dist` array cell-for-cell as an untrimmed, unskipped
    ///    bounded sweep (proving interval trimming and dirty-line invariants), and
    /// 2. choose the exact same best target `(dist, cell)` and backtrace the exact same
    ///    path as `CpuSolver` across orthogonal, 45° diagonal, closed plane layers,
    ///    windows, unreachable targets, and multi-target ties.
    #[test]
    fn bounded_sweep_matches_untrimmed_and_cpu() {
        let mut seed = 0x9e37_79b9_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let area = Rect::new(Point::new(0, 0), Point::new(mm(3.4), mm(2.6)));
        for case in 0..240 {
            let nl = 1 + case % 4;
            let mut grid = RoutingGrid::new(area, mm(0.1), nl).unwrap();
            for c in grid.cost.iter_mut() {
                *c = match rnd() % 10 {
                    0 => BLOCKED,
                    1 => 1_000_000,
                    2 | 3 => 10 + rnd() % 35,
                    _ => 10,
                };
            }
            for v in grid.via_penalty.iter_mut() {
                *v = match rnd() % 8 {
                    0 => INF,
                    1 => 120,
                    _ => 0,
                };
            }
            for e in grid.dir_extra.iter_mut() {
                *e = [0, 5, 15, u32::MAX][(rnd() % 4) as usize];
            }
            grid.diagonal = case % 3 == 1;
            grid.diag_extra.iter_mut().for_each(|e| {
                *e = [0, 4, 9, u32::MAX][(rnd() % 4) as usize];
            });
            let window = (case % 4 != 0).then(|| {
                let (a, b) = (rnd() % grid.nx, rnd() % grid.nx);
                let (c, d) = (rnd() % grid.ny, rnd() % grid.ny);
                (a.min(b), c.min(d), a.max(b), c.max(d))
            });
            let n_targets = 1 + (rnd() % 28) as usize;
            let req = WaveRequest {
                net: 0,
                sources: (0..1 + rnd() % 4)
                    .map(|_| rnd() % grid.len() as u32)
                    .collect(),
                via_cost: 20 + rnd() % 200,
                targets: (0..n_targets).map(|_| rnd() % grid.len() as u32).collect(),
                min_step: 10,
                window,
            };
            let cpu = CpuSolver::default().solve_sync(&grid, &req);
            let p = WindowProblem::extract(&grid, &req);
            let (got, _) = p.solve_sweep();

            // Cross-check against an untrimmed, unskipped bounded sweep.
            let want_untrimmed = untrimmed_bounded_sweep(&p);
            assert_eq!(got, want_untrimmed, "untrimmed mismatch in case {case}");

            // Chosen target and backtraced path must match CpuSolver bit-for-bit.
            let dist_of = |c: CellIdx| p.local(c).map_or(INF, |i| got[i as usize]);
            let best_cpu = req
                .targets
                .iter()
                .copied()
                .min_by_key(|&c| (cpu.dist[c as usize], c))
                .unwrap();
            let best_sw = req
                .targets
                .iter()
                .copied()
                .min_by_key(|&c| (dist_of(c), c))
                .unwrap();
            assert_eq!(
                (dist_of(best_sw), best_sw),
                (cpu.dist[best_cpu as usize], best_cpu),
                "target mismatch in case {case}"
            );
            if cpu.dist[best_cpu as usize] != INF {
                assert_eq!(
                    p.backtrace(&got, p.local(best_sw).unwrap()),
                    backtrace(&grid, &req, &cpu, best_cpu),
                    "path mismatch in case {case}"
                );
            }
        }
    }

    fn untrimmed_bounded_sweep(p: &WindowProblem) -> Vec<u32> {
        let (w, h, nl) = (p.w as usize, p.h as usize, p.nl as usize);
        let plane = w * h;
        let mut d = vec![INF; p.len()];
        if p.no_target || p.is_empty() {
            return d;
        }
        let bound = p.bound();
        let mut is_target = vec![false; p.len()];
        for &t in &p.targets {
            is_target[t as usize] = true;
        }
        let mut best_next = INF;
        for &s in &p.sources {
            d[s as usize] = 0;
            if bound.is_some() && is_target[s as usize] {
                best_next = 0;
            }
        }
        let mut best_cur = best_next;
        let try_set = |d: &mut [u32],
                       to: usize,
                       (x, y, l): (usize, usize, usize),
                       nd: u32,
                       best: u32,
                       best_next: &mut u32|
         -> bool {
            if nd >= d[to] {
                return false;
            }
            if let Some(b) = &bound
                && nd.saturating_add(b.h(x as u32, y as u32, l as u32)) > best
            {
                return false;
            }
            d[to] = nd;
            if bound.is_some() && is_target[to] {
                *best_next = (*best_next).min(nd);
            }
            true
        };
        loop {
            let mut changed = false;
            let best = best_cur;
            for l in 0..nl {
                for y in 0..h {
                    let row = l * plane + y * w;
                    for x in 1..w {
                        let df = d[row + x - 1];
                        if df != INF {
                            let nd = df.saturating_add(p.ch(row + x));
                            changed |=
                                try_set(&mut d, row + x, (x, y, l), nd, best, &mut best_next);
                        }
                    }
                    for x in (0..w.saturating_sub(1)).rev() {
                        let df = d[row + x + 1];
                        if df != INF {
                            let nd = df.saturating_add(p.ch(row + x));
                            changed |=
                                try_set(&mut d, row + x, (x, y, l), nd, best, &mut best_next);
                        }
                    }
                }
            }
            best_cur = best_next;

            let best = best_cur;
            for l in 0..nl {
                for x in 0..w {
                    let col = l * plane + x;
                    for y in 1..h {
                        let df = d[col + (y - 1) * w];
                        if df != INF {
                            let nd = df.saturating_add(p.cv(col + y * w));
                            changed |=
                                try_set(&mut d, col + y * w, (x, y, l), nd, best, &mut best_next);
                        }
                    }
                    for y in (0..h.saturating_sub(1)).rev() {
                        let df = d[col + (y + 1) * w];
                        if df != INF {
                            let nd = df.saturating_add(p.cv(col + y * w));
                            changed |=
                                try_set(&mut d, col + y * w, (x, y, l), nd, best, &mut best_next);
                        }
                    }
                }
            }
            best_cur = best_next;

            if p.diagonal {
                for dy in [1i64, -1i64] {
                    let best = best_cur;
                    let starts: Vec<(usize, usize)> = if dy == 1 {
                        (0..w)
                            .map(|x| (x, 0))
                            .chain((1..h).map(|y| (0, y)))
                            .collect()
                    } else {
                        (0..w)
                            .map(|x| (x, h - 1))
                            .chain((0..h - 1).map(|y| (0, y)))
                            .collect()
                    };
                    for (x0, y0) in starts {
                        let mut cells = Vec::new();
                        let (mut x, mut y) = (x0 as i64, y0 as i64);
                        while x < w as i64 && (0..h as i64).contains(&y) {
                            cells.push((x as usize, y as usize));
                            x += 1;
                            y += dy;
                        }
                        for l in 0..nl {
                            for k in 1..cells.len() {
                                let (fx, fy) = cells[k - 1];
                                let (tx, ty) = cells[k];
                                let (from, to) = (l * plane + fy * w + fx, l * plane + ty * w + tx);
                                if d[from] != INF {
                                    let nd = d[from].saturating_add(p.cd(from, to));
                                    changed |=
                                        try_set(&mut d, to, (tx, ty, l), nd, best, &mut best_next);
                                }
                            }
                            for k in (1..cells.len()).rev() {
                                let (fx, fy) = cells[k];
                                let (tx, ty) = cells[k - 1];
                                let (from, to) = (l * plane + fy * w + fx, l * plane + ty * w + tx);
                                if d[from] != INF {
                                    let nd = d[from].saturating_add(p.cd(from, to));
                                    changed |=
                                        try_set(&mut d, to, (tx, ty, l), nd, best, &mut best_next);
                                }
                            }
                        }
                    }
                    best_cur = best_next;
                }
            }

            let best = best_cur;
            for r in 0..plane {
                let (x, y) = (r % w, r / w);
                for l in 1..nl {
                    let (from, to) = ((l - 1) * plane + r, l * plane + r);
                    if d[from] != INF {
                        let nd = d[from].saturating_add(p.cz(to));
                        changed |= try_set(&mut d, to, (x, y, l), nd, best, &mut best_next);
                    }
                }
                for l in (0..nl.saturating_sub(1)).rev() {
                    let (from, to) = ((l + 1) * plane + r, l * plane + r);
                    if d[from] != INF {
                        let nd = d[from].saturating_add(p.cz(to));
                        changed |= try_set(&mut d, to, (x, y, l), nd, best, &mut best_next);
                    }
                }
            }
            best_cur = best_next;

            if !changed {
                break;
            }
        }
        d
    }
}
