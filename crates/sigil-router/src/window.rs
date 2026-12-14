//! A search window as a self-contained problem (ADR-0002): the per-cell step costs of one
//! [`WaveRequest`] inside its window, with nothing left that depends on the router's
//! state. This is what a batched solver uploads — one problem per net of a batch, each
//! with its own costs (every net sees the board with only its *own* copper removed) —
//! and what the router backtraces afterwards.
//!
//! Local cell index: `l · w · h + y · w + x`, relative to the window origin.

use crate::{
    CellIdx, RoutingGrid, WaveRequest,
    grid::{BLOCKED, NO_OWNER},
    solver::{INF, diag_cost},
};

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
        p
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

    /// Exact distance field by directional sweeps (the CPU reference of the WGSL kernel;
    /// see [`crate::sweep`]). Returns the field and the number of rounds.
    pub fn solve_sweep(&self) -> (Vec<u32>, u32) {
        let (w, h, nl) = (self.w as usize, self.h as usize, self.nl as usize);
        let plane = w * h;
        let mut d = vec![INF; self.len()];
        for &s in &self.sources {
            d[s as usize] = 0;
        }
        // `d[to] = min(d[to], d[from] + c[to])`, exactly like the CPU solver's relaxation.
        let relax = |d: &mut [u32], from: usize, to: usize, c: &dyn Fn(usize) -> u32| -> bool {
            let df = d[from];
            if df == INF {
                return false;
            }
            let nd = df.saturating_add(c(to));
            if nd < d[to] {
                d[to] = nd;
                true
            } else {
                false
            }
        };
        let (ch, cv, cz) = (|i| self.ch(i), |i| self.cv(i), |i| self.cz(i));
        let mut rounds = 0u32;
        loop {
            rounds += 1;
            let mut changed = false;
            for l in 0..nl {
                for y in 0..h {
                    let row = l * plane + y * w;
                    for x in 1..w {
                        changed |= relax(&mut d, row + x - 1, row + x, &ch);
                    }
                    for x in (0..w - 1).rev() {
                        changed |= relax(&mut d, row + x + 1, row + x, &ch);
                    }
                }
            }
            for l in 0..nl {
                for x in 0..w {
                    let col = l * plane + x;
                    for y in 1..h {
                        changed |= relax(&mut d, col + (y - 1) * w, col + y * w, &cv);
                    }
                    for y in (0..h - 1).rev() {
                        changed |= relax(&mut d, col + (y + 1) * w, col + y * w, &cv);
                    }
                }
            }
            if self.diagonal {
                // Diagonals (+1, +1) and anti-diagonals (+1, -1), both ways, per layer:
                // each line from its start on the top or left (bottom or left) edge.
                for l in 0..nl {
                    for (dy, starts) in [
                        (
                            1i64,
                            (0..w)
                                .map(|x| (x, 0))
                                .chain((1..h).map(|y| (0, y)))
                                .collect::<Vec<_>>(),
                        ),
                        (
                            -1i64,
                            (0..w)
                                .map(|x| (x, h - 1))
                                .chain((0..h - 1).map(|y| (0, y)))
                                .collect(),
                        ),
                    ] {
                        for (x0, y0) in starts {
                            let mut cells = Vec::new();
                            let (mut x, mut y) = (x0 as i64, y0 as i64);
                            while x < w as i64 && (0..h as i64).contains(&y) {
                                cells.push(l * plane + y as usize * w + x as usize);
                                x += 1;
                                y += dy;
                            }
                            for k in 1..cells.len() {
                                changed |= self.relax_d(&mut d, cells[k - 1], cells[k]);
                            }
                            for k in (1..cells.len()).rev() {
                                changed |= self.relax_d(&mut d, cells[k], cells[k - 1]);
                            }
                        }
                    }
                }
            }
            for r in 0..plane {
                for l in 1..nl {
                    changed |= relax(&mut d, (l - 1) * plane + r, l * plane + r, &cz);
                }
                for l in (0..nl - 1).rev() {
                    changed |= relax(&mut d, (l + 1) * plane + r, l * plane + r, &cz);
                }
            }
            if !changed {
                break;
            }
        }
        (d, rounds)
    }

    /// `d[to] = min(d[to], d[from] + cd(from, to))` for diagonal neighbours.
    fn relax_d(&self, d: &mut [u32], from: usize, to: usize) -> bool {
        let df = d[from];
        if df == INF {
            return false;
        }
        let nd = df.saturating_add(self.cd(from, to));
        if nd < d[to] {
            d[to] = nd;
            true
        } else {
            false
        }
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
}
